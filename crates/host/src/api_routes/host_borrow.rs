//! The sharing rule of this computer over the Team API: `routeHostBorrow` (`route-host-borrow.ts`, `host-borrow-v1`)
//! and `routeMachineLoad` (`route-machine-load.ts`, `machine-load-v1`).
//!
//! A member reads the rule and the state, sets the pool of their own accounts, signs in an own account (through the
//! sign-in relay, [`super::sign_in_relay`]) and removes it. An owner or admin reads the overview, changes the rule and
//! stops the turns of the members' agents. The machine load answers an owner or admin, and a member while the rule
//! lends this computer to them.
use std::sync::Arc;

use codebot_team::auth::can_administer_server;
use codebot_team::error::HttpError;
use serde_json::{Value, json};

use super::agent_view::require_admin;
use super::provider_accounts::TeamProviderAccounts;
use super::sign_in_relay::{PROVIDER_ACCOUNT_RELAY_V2_PROVIDERS, SignInRelayHost};
use super::{RouteAnswer, RouteRequest, ServiceFailure};
use crate::ports::BoxFuture;
use crate::texts::text;

/// `HOST_BORROW_CAPABILITY`.
pub const HOST_BORROW_CAPABILITY: &str = "host-borrow-v1";
/// `MACHINE_LOAD_CAPABILITY`.
pub const MACHINE_LOAD_CAPABILITY: &str = "machine-load-v1";

const STATUS: &str = "/v1/host/borrow/status";
const POOL: &str = "/v1/host/borrow/pool/update";
const SIGN_IN: &str = "/v1/host/borrow/accounts/sign-in";
const REMOVE: &str = "/v1/host/borrow/accounts/remove";
const OVERVIEW: &str = "/v1/admin/host/borrow";
const UPDATE: &str = "/v1/admin/host/borrow/update";
const STOP_ALL: &str = "/v1/admin/host/borrow/stop-all";
const LOAD: &str = "/v1/host/machine/load";

/// The member of a request as the sharing rule reads it (`{ id, role }`).
pub struct BorrowMember<'a> {
    pub id: &'a str,
    pub role: &'a str,
}

/// `TeamApiHostBorrow` (`HostBorrowService`). A refused input is `ServiceFailure::Input` (400
/// `error.host.borrowInvalid`); any other failure is `ServiceFailure::Conflict` with its redacted text (409).
pub trait TeamHostBorrow: Send + Sync {
    fn status(&self, member: &BorrowMember<'_>) -> BoxFuture<'static, Result<Value, ServiceFailure>>;
    fn set_pool(&self, member: &BorrowMember<'_>, body: Value) -> BoxFuture<'static, Result<Value, ServiceFailure>>;
    fn begin_sign_in(&self, member_id: &str, provider: &str);
    fn end_sign_in(&self, member_id: &str);
    fn remove_account(&self, member: &BorrowMember<'_>, body: Value) -> BoxFuture<'static, Result<Value, ServiceFailure>>;
    fn overview(&self) -> BoxFuture<'static, Result<Value, ServiceFailure>>;
    fn set_settings(&self, body: Value) -> BoxFuture<'static, Result<Value, ServiceFailure>>;
    fn stop_all(&self) -> BoxFuture<'static, Result<Value, ServiceFailure>>;
    fn is_borrowable_for(&self, member_id: &str) -> BoxFuture<'static, bool>;
    /// `machineLoadReading(await machine.metrics())`: `{ cpuPercent, cpuMillicores, memoryAvailableBytes,
    /// memoryTotalBytes, gpuPercent }`.
    fn machine_load(&self) -> BoxFuture<'static, Value>;
}

fn role_name(request: &RouteRequest<'_>) -> &'static str {
    match request.member.role {
        codebot_team::auth::TeamRole::Owner => "owner",
        codebot_team::auth::TeamRole::Admin => "admin",
        _ => "member",
    }
}

fn failed(failure: ServiceFailure) -> HttpError {
    match failure {
        ServiceFailure::Input(_) => HttpError::new(400, text("error.host.borrowInvalid")),
        ServiceFailure::Conflict(message) | ServiceFailure::Failed(message) => HttpError::new(409, message),
    }
}

/// The relay and the accounts that the member sign-in route needs.
pub struct BorrowSignIn<'a> {
    pub relay: Option<&'a Arc<SignInRelayHost>>,
    pub accounts: Option<&'a Arc<dyn TeamProviderAccounts>>,
}

/// `routeHostBorrow`.
pub async fn route_host_borrow(
    request: &RouteRequest<'_>,
    borrow: Option<&Arc<dyn TeamHostBorrow>>,
    sign_in: BorrowSignIn<'_>,
) -> Result<Option<RouteAnswer>, HttpError> {
    let path = request.path;
    if request.method != "POST" || !matches!(path, STATUS | POOL | SIGN_IN | REMOVE | OVERVIEW | UPDATE | STOP_ALL) {
        return Ok(None);
    }
    let Some(borrow) = borrow.filter(|_| request.has(HOST_BORROW_CAPABILITY)) else {
        return Err(HttpError::new(400, text("error.host.borrowUnsupported")));
    };
    let body = Value::Object(request.body()?);
    let member = BorrowMember { id: &request.member.id, role: role_name(request) };
    let answer = |value: Value| Ok(Some(RouteAnswer::Json(200, value)));
    match path {
        STATUS => answer(borrow.status(&member).await.map_err(failed)?),
        POOL => answer(borrow.set_pool(&member, body).await.map_err(failed)?),
        SIGN_IN => {
            if can_administer_server(Some(request.member.role)) {
                return Err(HttpError::new(403, text("error.host.borrowAdminUsesProviders")));
            }
            let provider = body.get("provider").and_then(Value::as_str);
            let provider = PROVIDER_ACCOUNT_RELAY_V2_PROVIDERS.iter().find(|id| Some(**id) == provider);
            let (Some(relay), Some(accounts), Some(provider)) = (sign_in.relay, sign_in.accounts, provider) else {
                return Err(HttpError::new(400, text("error.team.signInRelayUnsupported")));
            };
            borrow.begin_sign_in(member.id, provider);
            match relay.start_account(member.id, provider, None, accounts) {
                Ok(flow) => answer(flow),
                Err(error) => {
                    borrow.end_sign_in(member.id);
                    Err(error)
                }
            }
        }
        REMOVE => answer(borrow.remove_account(&member, body).await.map_err(failed)?),
        OVERVIEW => {
            require_admin(request)?;
            answer(borrow.overview().await.map_err(failed)?)
        }
        UPDATE => {
            require_admin(request)?;
            answer(borrow.set_settings(body).await.map_err(failed)?)
        }
        _ => {
            require_admin(request)?;
            answer(borrow.stop_all().await.map_err(failed)?)
        }
    }
}

/// `routeMachineLoad`.
pub async fn route_machine_load(
    request: &RouteRequest<'_>,
    borrow: Option<&Arc<dyn TeamHostBorrow>>,
) -> Result<Option<RouteAnswer>, HttpError> {
    if request.method != "POST" || request.path != LOAD {
        return Ok(None);
    }
    let Some(borrow) = borrow.filter(|_| request.has(MACHINE_LOAD_CAPABILITY)) else {
        return Err(HttpError::new(400, text("error.team.machineResourcesUnsupported")));
    };
    let admin = can_administer_server(Some(request.member.role));
    if !admin && !borrow.is_borrowable_for(&request.member.id).await {
        return Err(HttpError::new(403, text("error.host.borrowLoadNotShared")));
    }
    request.body()?;
    Ok(Some(RouteAnswer::Json(200, load_for(borrow.machine_load().await, admin))))
}

/// The list of GPUs and drives (with the drive names) is for the owners and admins (My computers page); a member who
/// borrows the computer gets the five load numbers only.
fn load_for(mut load: Value, admin: bool) -> Value {
    let Some(fields) = load.as_object_mut() else { return json!({}) };
    if !admin {
        fields.remove("gpus");
        fields.remove("disks");
    }
    load
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_admins_get_the_gpu_and_drive_lists() {
        let load = json!({ "cpuPercent": 1, "cpuMillicores": 1000, "gpus": [{ "name": "Card", "percent": 1 }], "disks": [] });
        assert_eq!(load_for(load.clone(), true), load);
        assert_eq!(load_for(load, false), json!({ "cpuPercent": 1, "cpuMillicores": 1000 }));
        assert_eq!(load_for(Value::Null, false), json!({}));
    }
}
