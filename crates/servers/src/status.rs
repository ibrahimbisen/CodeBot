//! `remote-server-connection-status.ts`: the compatibility of a host, the connection issue a failure gives, and the
//! state the server shows.
use crate::error::{Failure, HostSupport, ProtocolCode, reference_from};
use crate::texts::{format_text, text};
use serde_json::{Value, json};
use std::sync::Arc;

/// `LOCAL_TEAM_PROTOCOL`: protocols 1 to 10.
pub const LOCAL_PROTOCOL: (i64, i64) = (1, 10);

/// `ServerCompatibility`.
#[derive(Debug, Clone, PartialEq)]
pub struct Compatibility {
    pub local_app_version: String,
    pub host_app_version: Option<String>,
    pub local_protocol: (i64, i64),
    pub host_protocol: Option<(i64, i64)>,
    pub negotiated_protocol: Option<i64>,
    pub capabilities: Vec<String>,
}

fn range(range: (i64, i64)) -> Value {
    json!({ "minimum": range.0, "maximum": range.1 })
}

impl Compatibility {
    pub fn to_value(&self) -> Value {
        json!({
            "localAppVersion": self.local_app_version,
            "hostAppVersion": self.host_app_version,
            "localProtocol": range(self.local_protocol),
            "hostProtocol": self.host_protocol.map(range),
            "negotiatedProtocol": self.negotiated_protocol,
            "capabilities": self.capabilities,
        })
    }

    /// The host support kept with a `RemoteProtocolError` (`hostAppVersion && hostProtocol`).
    pub fn host_support(&self) -> Option<HostSupport> {
        let app_version = self.host_app_version.clone().filter(|version| !version.is_empty())?;
        let (minimum, maximum) = self.host_protocol?;
        Some(HostSupport { app_version, minimum, maximum, capabilities: self.capabilities.clone() })
    }
}

/// `checkingCompatibility(localAppVersion)`.
pub fn checking(local_app_version: Option<&str>) -> Compatibility {
    Compatibility {
        local_app_version: local_app_version.unwrap_or("0.0.0").to_string(),
        host_app_version: None,
        local_protocol: LOCAL_PROTOCOL,
        host_protocol: None,
        negotiated_protocol: None,
        capabilities: Vec::new(),
    }
}

/// `assumedCompatibility(localAppVersion)`.
pub fn assumed(local_app_version: Option<&str>) -> Compatibility {
    Compatibility {
        host_app_version: Some("0.0.0".to_string()),
        host_protocol: Some(LOCAL_PROTOCOL),
        negotiated_protocol: Some(1),
        capabilities: codebot_team::capabilities::registry().version_constant(3).map(<[String]>::to_vec).unwrap_or_default(),
        ..checking(local_app_version)
    }
}

/// `negotiatedCompatibility(localAppVersion, host, negotiatedProtocol)`.
pub fn negotiated(local_app_version: Option<&str>, host: &HostSupport, negotiated_protocol: Option<i64>) -> Compatibility {
    Compatibility {
        local_app_version: local_app_version.unwrap_or("0.0.0").to_string(),
        host_app_version: Some(host.app_version.clone()),
        local_protocol: LOCAL_PROTOCOL,
        host_protocol: Some((host.minimum, host.maximum)),
        negotiated_protocol,
        capabilities: host.capabilities.clone(),
    }
}

/// `webRtcCompatibility(localAppVersion, host)`.
pub fn webrtc(local_app_version: Option<&str>, host: &HostSupport) -> Compatibility {
    Compatibility {
        local_app_version: local_app_version.unwrap_or("0.0.0").to_string(),
        host_app_version: Some(host.app_version.clone()),
        local_protocol: LOCAL_PROTOCOL,
        host_protocol: Some((2, 2)),
        negotiated_protocol: Some(2),
        capabilities: host.capabilities.clone(),
    }
}

/// `ServerConnectionIssue`. The manager keeps it in an `Arc`: `clearStaleIssue` compares the object itself.
#[derive(Debug, Clone, PartialEq)]
pub struct Issue {
    pub code: String,
    pub message: String,
    pub retryable: bool,
    pub reference: Option<String>,
}

impl Issue {
    pub fn to_value(&self) -> Value {
        let mut value = json!({ "code": self.code, "message": self.message, "retryable": self.retryable });
        if let Some(reference) = &self.reference {
            value["reference"] = json!(reference);
        }
        value
    }

    fn with_reference(mut self, reference: Option<String>) -> Self {
        if reference.is_some() {
            self.reference = reference;
        }
        self
    }
}

/// `ServerConnectionState`.
pub type State = &'static str;

/// `RemoteConnectionOutcome`.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Outcome {
    pub issue: Option<Arc<Issue>>,
    pub state: Option<State>,
    pub suspend_reconnect: bool,
    pub host_support: Option<HostSupport>,
}

/// `hostUnreachable(reference, message)`.
pub fn host_unreachable(reference: Option<&str>, message: Option<String>) -> Outcome {
    Outcome {
        issue: Some(Arc::new(Issue {
            code: "network_unavailable".into(),
            message: message.unwrap_or_else(|| text("error.remote.hostUnreachable")),
            retryable: true,
            reference: Some(reference.unwrap_or("network/fetch").to_string()),
        })),
        state: Some("offline"),
        suspend_reconnect: false,
        host_support: None,
    }
}

fn issue(code: &str, message: String, reference: Option<String>) -> Arc<Issue> {
    Arc::new(Issue { code: code.into(), message, retryable: true, reference: None }.with_reference(reference))
}

/// `classifyRemoteConnectionError(error)`.
pub fn classify_error(error: &Failure) -> Outcome {
    match error {
        Failure::Protocol { code, message, support } => Outcome {
            issue: Some(issue(code.as_str(), message.clone(), reference_from(&["protocol", code.as_str()]))),
            state: Some(if *code == ProtocolCode::ProtocolError { "error" } else { "incompatible" }),
            suspend_reconnect: true,
            host_support: support.clone(),
        },
        Failure::Request { status, code, reference, .. } => {
            let reference = reference.clone().or_else(|| {
                let status = status.to_string();
                match code.as_deref() {
                    Some(code) => reference_from(&["http", &status, code]),
                    None => reference_from(&["http", &status]),
                }
            });
            let blocked = |code: &str, message: String, state: State| Outcome {
                issue: Some(issue(code, message, reference.clone())),
                state: Some(state),
                suspend_reconnect: true,
                host_support: None,
            };
            match code.as_deref() {
                Some("client_update_required") => {
                    blocked("client_update_required", text("error.remote.appUpdateRequired"), "incompatible")
                }
                Some("host_update_required") => {
                    blocked("host_update_required", text("error.team.hostUpdateRequired"), "incompatible")
                }
                Some("server_safe_mode") => blocked("server_safe_mode", text("error.team.serverSafeMode"), "incompatible"),
                Some("protocol_error") => blocked(
                    "protocol_error",
                    if *status >= 500 {
                        text("error.remote.invalidData")
                    } else {
                        format_text("error.remote.hostRefused", &[("status", &status.to_string())])
                    },
                    "error",
                ),
                _ if *status == 401 => blocked("authentication_required", text("error.remote.signInToHostAgain"), "error"),
                _ => Outcome::default(),
            }
        }
        Failure::Syntax(_) => Outcome {
            issue: Some(Arc::new(Issue {
                code: "protocol_error".into(),
                message: text("error.remote.invalidData"),
                retryable: true,
                reference: Some("protocol/invalid_json".into()),
            })),
            state: Some("error"),
            suspend_reconnect: true,
            host_support: None,
        },
        Failure::Type(_) => host_unreachable(None, None),
        _ => Outcome::default(),
    }
}

/// `classifyTransportError(code, message)`.
pub fn classify_transport_error(code: &str, message: &str) -> Outcome {
    let authentication_ended = code == "session_revoked";
    let suspend = code == "protocol_error" || authentication_ended;
    let (message, reference) = transport_failure(code, message);
    Outcome {
        issue: Some(Arc::new(
            Issue {
                code: if code == "protocol_error" {
                    "protocol_error"
                } else if authentication_ended {
                    "authentication_required"
                } else {
                    "network_unavailable"
                }
                .into(),
                message,
                retryable: !suspend,
                reference: None,
            }
            .with_reference(reference),
        )),
        state: Some(match code {
            "protocol_error" => "incompatible",
            // Signal answered that the host is not online: that is "offline", not a fault of the connection.
            "host_unavailable" => "offline",
            _ => "error",
        }),
        suspend_reconnect: suspend,
        host_support: None,
    }
}

/// `transportFailure(code, message)`.
pub fn transport_failure(code: &str, message: &str) -> (String, Option<String>) {
    let signal = match code {
        "host_unavailable" => Some(text("error.remote.hostOffline")),
        "host_busy" => Some(text("error.remote.hostBusy")),
        "permission_denied" => Some(text("error.remote.signalPermissionDenied")),
        "rate_limited" => Some(format_text("error.remote.signalRateLimited", &[("seconds", "60")])),
        "invalid_message" => Some(text("error.remote.signalInvalidMessage")),
        "authentication_required" => Some(text("error.remote.ticketInvalidOrExpired")),
        _ => None,
    };
    if let Some(signal) = signal {
        return (signal, reference_from(&["signal", code]));
    }
    if code == "session_revoked" {
        return (message.to_string(), Some("signal/session_revoked".into()));
    }
    (message.to_string(), reference_from(&["transport", code]))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_401_asks_to_sign_in_again() {
        let outcome = classify_error(&Failure::request(401, "Unauthorized.", Some("unauthorized".into())));
        let issue = outcome.issue.unwrap();
        assert_eq!(issue.to_value(), json!({"code": "authentication_required", "message": "Sign in to this host again.",
            "retryable": true, "reference": "http/401/unauthorized"}));
        assert_eq!(outcome.state, Some("error"));
        assert!(outcome.suspend_reconnect);
    }

    #[test]
    fn a_host_that_is_not_online_is_offline_and_not_an_error() {
        let outcome = classify_transport_error("host_unavailable", "The host is offline.");
        assert_eq!(outcome.state, Some("offline"));
        assert!(!outcome.suspend_reconnect);
        assert_eq!(outcome.issue.unwrap().reference.as_deref(), Some("signal/host_unavailable"));
        assert_eq!(classify_transport_error("connection_reset", "x").state, Some("error"));
        assert_eq!(classify_transport_error("protocol_error", "x").state, Some("incompatible"));
    }

    #[test]
    fn a_type_error_is_unreachable_and_a_timeout_changes_nothing() {
        let outcome = classify_error(&Failure::Type("fetch failed".into()));
        assert_eq!(outcome.state, Some("offline"));
        assert_eq!(outcome.issue.unwrap().reference.as_deref(), Some("network/fetch"));
        assert_eq!(classify_error(&Failure::Timeout), Outcome::default());
        assert_eq!(classify_error(&Failure::request(500, "x", None)), Outcome::default());
    }

    #[test]
    fn protocol_errors_block_the_server() {
        let outcome = classify_error(&Failure::protocol(ProtocolCode::HostUpdateRequired, "Update CodeBot on the host before connecting."));
        assert_eq!(outcome.state, Some("incompatible"));
        assert_eq!(outcome.issue.unwrap().reference.as_deref(), Some("protocol/host_update_required"));
        let refused = classify_error(&Failure::request(403, "No.", Some("protocol_error".into())));
        assert_eq!(refused.issue.unwrap().message, "The host refused the request (403).");
    }
}
