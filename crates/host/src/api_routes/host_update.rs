//! The update and restart routes of the Team API host (`route-host-update.ts` and `route-host-restart.ts`): an owner or
//! an admin of the server asks this computer's app to download the newest release and restart into it, or to
//! restart. Each member can ask for the update when no work runs (`host-member-update-v1`); the setting "Allow updates
//! from server members" of this computer refuses both. The app installs the port ([`TeamHostUpdate`], the shell's
//! updater); without it the routes answer `hostUpdateUnsupported` / `hostRestartUnsupported` and the capabilities are
//! not advertised.
//!
//! Wire shapes: `packages/contracts/src/team-protocol/host-update-v1.ts`, `host-member-update-v1.ts`,
//! `host-release-v1.ts`, `host-restart-v1.ts`.
use std::sync::Arc;

use codebot_team::error::HttpError;
use serde_json::{Value, json};

use super::agent_view::require_admin;
use super::{RouteAnswer, RouteRequest};
use crate::ports::BoxFuture;
use crate::texts::text;

pub const UPDATE_CAPABILITY: &str = "host-update-v1";
pub const RELEASE_CAPABILITY: &str = "host-release-v1";
pub const RESTART_CAPABILITY: &str = "host-restart-v1";
/// The capability of the member update routes: a client with it hears the `host-restart` events too.
pub const MEMBER_UPDATE_CAPABILITY: &str = "host-member-update-v1";

pub const UPDATE_STATUS: &str = "/v1/admin/host/update/status";
pub const UPDATE_CHECK: &str = "/v1/admin/host/update/check";
pub const UPDATE_START: &str = "/v1/admin/host/update/start";
pub const UPDATE_CANCEL: &str = "/v1/admin/host/update/cancel";
pub const UPDATE_SETTINGS: &str = "/v1/admin/host/update/settings";
pub const MEMBER_UPDATE_STATUS: &str = "/v1/host/update/status";
pub const MEMBER_UPDATE_CHECK: &str = "/v1/host/update/check";
pub const MEMBER_UPDATE_START: &str = "/v1/host/update/start";
pub const RELEASE_STATUS: &str = "/v1/host/release/status";
pub const RELEASE_CHECK: &str = "/v1/host/release/check";
pub const RESTART: &str = "/v1/admin/host/restart";

/// `HOST_UPDATE_REQUESTED_BY_LIMIT`.
const REQUESTED_BY_LIMIT: usize = 128;
/// `HOST_UPDATE_WAITING_FOR_LIMIT`.
const WAITING_FOR_LIMIT: usize = 16;
pub const WAIT_REASONS: &[&str] = &[
    "agent-turn",
    "queued-delivery",
    "drain-task",
    "routine-run",
    "channel-work",
    "provider-process",
    "remote-desktop",
    "browser-view",
    "file-transfer",
    "browser-control",
    "update-operation",
    "initialization",
    "other",
];

/// A refusal of the updater: the HTTP status (403 when remote updates are off, 409 for the current state) and its
/// text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UpdateRefusal {
    pub status: u16,
    pub message: String,
}

impl UpdateRefusal {
    pub fn new(status: u16, message: impl Into<String>) -> Self {
        Self { status, message: message.into() }
    }
}

/// The member who asks (`RequestedUpdateMember`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Requester {
    pub id: String,
    pub name: String,
}

/// `UpdateRestartMode`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RestartMode {
    WhenIdle,
    Now,
}

/// The app's updater for the peers (`options.admin.update`, `options.admin.release`, `options.admin.restart`). Each
/// answer is the JSON of the contract (`HostUpdateStatus`, `HostReleaseStatus`).
pub trait TeamHostUpdate: Send + Sync {
    fn status(&self) -> BoxFuture<'_, Result<Value, UpdateRefusal>>;
    fn check(&self) -> BoxFuture<'_, Result<Value, UpdateRefusal>>;
    fn start(&self, member: Requester, mode: RestartMode) -> BoxFuture<'_, Result<Value, UpdateRefusal>>;
    fn cancel(&self) -> BoxFuture<'_, Result<Value, UpdateRefusal>>;
    /// `{ autoDownload?, autoInstall? }`.
    fn settings(&self, auto_download: Option<bool>, auto_install: Option<bool>) -> BoxFuture<'_, Result<Value, UpdateRefusal>>;
    fn release_status(&self) -> BoxFuture<'_, Value>;
    fn release_check(&self) -> BoxFuture<'_, Value>;
    /// The app can restart itself (`options.admin.restart`): `host-restart-v1` is advertised.
    fn can_restart(&self) -> bool;
    /// Restarts the app soon (after the answer went out).
    fn restart(&self, member: Requester) -> BoxFuture<'_, Result<(), UpdateRefusal>>;
}

/// The capabilities of an installed port.
pub fn capabilities(port: &dyn TeamHostUpdate) -> Vec<&'static str> {
    let mut served = vec![UPDATE_CAPABILITY, MEMBER_UPDATE_CAPABILITY, RELEASE_CAPABILITY];
    if port.can_restart() {
        served.push(RESTART_CAPABILITY);
    }
    served
}

fn refused(refusal: UpdateRefusal) -> HttpError {
    HttpError::new(refusal.status, refusal.message)
}

fn requester(request: &RouteRequest<'_>) -> Requester {
    let member = request.member;
    let name = member.name.clone().filter(|name| !name.trim().is_empty()).unwrap_or_else(|| member.username.clone());
    Requester { id: member.id.clone(), name }
}

/// The routes of `routeHostUpdate` and `routeHostRestart`.
pub async fn route_host_update(
    request: &RouteRequest<'_>,
    port: Option<&Arc<dyn TeamHostUpdate>>,
) -> Result<Option<RouteAnswer>, HttpError> {
    if request.method != "POST" {
        return Ok(None);
    }
    let path = request.path;
    if path == RELEASE_STATUS || path == RELEASE_CHECK {
        let Some(port) = port.filter(|_| request.has(RELEASE_CAPABILITY)) else {
            return Err(HttpError::new(400, text("error.team.hostUpdateUnsupported")));
        };
        request.body()?;
        let value = if path == RELEASE_STATUS { port.release_status().await } else { port.release_check().await };
        return Ok(Some(RouteAnswer::Json(200, value)));
    }
    if path == RESTART {
        let Some(port) = port.filter(|port| port.can_restart() && request.has(RESTART_CAPABILITY)) else {
            return Err(HttpError::new(400, text("error.team.hostRestartUnsupported")));
        };
        require_admin(request)?;
        request.body()?;
        port.restart(requester(request)).await.map_err(refused)?;
        return Ok(Some(RouteAnswer::Json(200, json!({}))));
    }
    let by_member = [MEMBER_UPDATE_STATUS, MEMBER_UPDATE_CHECK, MEMBER_UPDATE_START].contains(&path);
    if !by_member && ![UPDATE_STATUS, UPDATE_CHECK, UPDATE_START, UPDATE_CANCEL, UPDATE_SETTINGS].contains(&path) {
        return Ok(None);
    }
    let capability = if by_member { MEMBER_UPDATE_CAPABILITY } else { UPDATE_CAPABILITY };
    let Some(port) = port.filter(|_| request.has(capability)) else {
        return Err(HttpError::new(400, text("error.team.hostUpdateUnsupported")));
    };
    if !by_member {
        require_admin(request)?;
    }
    let body = request.body()?;
    let invalid = || HttpError::new(400, "A valid JSON object is required.");
    let answer = match path {
        UPDATE_STATUS | MEMBER_UPDATE_STATUS => port.status().await,
        UPDATE_CHECK | MEMBER_UPDATE_CHECK => port.check().await,
        MEMBER_UPDATE_START => {
            // A restart that a person asked for stays as it is (`requestWhenIdle`).
            let now = port.status().await.map_err(refused)?;
            if now.pointer("/restart/requestedBy").is_some_and(Value::is_string) {
                Ok(now)
            } else {
                port.start(requester(request), RestartMode::WhenIdle).await
            }
        }
        UPDATE_START => {
            let mode = match body.get("restart").and_then(Value::as_str) {
                Some("when-idle") => RestartMode::WhenIdle,
                Some("now") => RestartMode::Now,
                _ => return Err(invalid()),
            };
            port.start(requester(request), mode).await
        }
        UPDATE_CANCEL => port.cancel().await,
        _ => {
            let flag = |name: &str| match body.get(name) {
                None => Ok(None),
                Some(Value::Bool(value)) => Ok(Some(*value)),
                Some(_) => Err(invalid()),
            };
            port.settings(flag("autoDownload")?, flag("autoInstall")?).await
        }
    };
    Ok(Some(RouteAnswer::Json(200, wire_snapshot(answer.map_err(refused)?))))
}

/// `wireSnapshot`: `requestedBy` at most 128 characters, at most 16 wait reasons, an unknown reason is `other`.
pub fn wire_snapshot(mut snapshot: Value) -> Value {
    if let Some(restart) = snapshot.get_mut("restart").and_then(Value::as_object_mut) {
        if let Some(Value::String(name)) = restart.get_mut("requestedBy") {
            if name.chars().count() > REQUESTED_BY_LIMIT {
                *name = name.chars().take(REQUESTED_BY_LIMIT).collect();
            }
        }
        if let Some(Value::Array(reasons)) = restart.get_mut("waitingFor") {
            let mut seen = Vec::new();
            for reason in reasons.iter() {
                let reason = reason.as_str().filter(|reason| WAIT_REASONS.contains(reason)).unwrap_or("other");
                if !seen.contains(&reason) {
                    seen.push(reason);
                }
            }
            seen.truncate(WAITING_FOR_LIMIT);
            *reasons = seen.into_iter().map(|reason| Value::String(reason.into())).collect();
        }
    }
    snapshot
}

/// The `host-restart` event (`hostRestartEvent`): `state` is `none`, `waiting` or `restarting`; `version` is the
/// version the app restarts into (1 to 64 characters) or `null`.
pub fn host_restart_event(state: &str, version: Option<&str>) -> Value {
    let state = if ["none", "waiting", "restarting"].contains(&state) { state } else { "none" };
    let version = version.filter(|version| !version.is_empty() && version.chars().count() <= 64);
    json!({ "type": "host-restart", "state": state, "version": version })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_snapshot_keeps_the_wire_limits() {
        let long = "x".repeat(200);
        let snapshot = json!({
            "phase": "ready",
            "restart": { "requestedBy": long, "mode": "now", "waitingFor": ["agent-turn", "unknown", "other", "agent-turn"] }
        });
        let wire = wire_snapshot(snapshot);
        assert_eq!(wire["restart"]["requestedBy"].as_str().unwrap().len(), 128);
        assert_eq!(wire["restart"]["waitingFor"], json!(["agent-turn", "other"]));
        assert_eq!(wire_snapshot(json!({ "restart": null })), json!({ "restart": null }));
    }

    #[test]
    fn the_restart_event_is_valid() {
        assert_eq!(
            host_restart_event("restarting", Some("0.80.250")),
            json!({ "type": "host-restart", "state": "restarting", "version": "0.80.250" })
        );
        assert_eq!(host_restart_event("bad", Some("")), json!({ "type": "host-restart", "state": "none", "version": null }));
    }
}
