//! The `auth:*` app channels (`ipc/account-handlers.ts`) and the events `auth:event` and
//! `auth:owner-transfers-changed`.
use std::future::Future;
use std::sync::Arc;

use codebot_bridge::protocol::RpcError;
use codebot_bridge::server::{Call, Registry};
use serde_json::Value;

use crate::Account;
use crate::errors::AuthError;
use crate::inputs::{self, IDENTIFIER_LIMIT, require_string};
use crate::mobile_connect;
use crate::service_check;
use crate::texts;

pub const AUTH_EVENT: &str = "auth:event";
pub const OWNER_TRANSFERS_CHANGED_EVENT: &str = "auth:owner-transfers-changed";
const LOCAL_SERVER_ID: &str = "local";

/// The renderer channels this crate answers, with Electron's payloads, results and error texts.
pub const RENDERER_METHODS: &[&str] = &[
    "auth:get-state",
    "auth:retry",
    "auth:sign-in",
    "auth:cancel-sign-in",
    "auth:password-sign-in",
    "auth:get-service-settings",
    "auth:set-service-url",
    "auth:check-service-url",
    "auth:update-name",
    "auth:update-avatar",
    "auth:update-chat-color",
    "auth:create-mobile-connect",
    "auth:cancel-mobile-connect",
    "auth:get-mobile-connect-link",
    "auth:create-mobile-connect-link",
    "auth:revoke-mobile-connect-link",
    "auth:list-mobile-connected-devices",
    "auth:list-account-sessions",
    "auth:revoke-account-session",
    "auth:revoke-mobile-connected-device",
    "auth:logout",
    "auth:company-sign-in:get",
    "auth:company-sign-in:test",
    "auth:company-sign-in:cancel-test",
    "auth:company-sign-in:set-enabled",
    "auth:company-sign-in:remove",
    "auth:company-sign-in:create-scim-token",
    "auth:company-sign-in:revoke-scim-token",
    "auth:list-owner-transfers",
    "auth:accept-owner-transfer",
    "auth:decline-owner-transfer",
    "auth:create-server-claim",
    "auth:refresh-servers",
];

/// The app events of this crate.
pub const RENDERER_EVENTS: &[&str] = &[AUTH_EVENT, OWNER_TRANSFERS_CHANGED_EVENT];

type Answer = Result<Value, AuthError>;

fn unit(result: Result<(), AuthError>) -> Answer {
    result.map(|()| Value::Null)
}

/// `hostId(serverId)`: `local` is this computer's host.
async fn host_id(account: &Account, server_id: &str) -> Result<String, AuthError> {
    if server_id != LOCAL_SERVER_ID {
        return Ok(server_id.to_owned());
    }
    account.host().server_id().await.ok_or_else(|| AuthError::message(texts::COMPANY_SIGN_IN_NO_SERVER))
}

fn on<F, Fut>(registry: &mut Registry, account: &Arc<Account>, method: &'static str, handler: F)
where
    F: Fn(Arc<Account>, Value) -> Fut + Send + Sync + 'static,
    Fut: Future<Output = Answer> + Send + 'static,
{
    let account = Arc::clone(account);
    let handler = Arc::new(handler);
    registry.register(method, move |call: Call| {
        account.remember(&call);
        let account = Arc::clone(&account);
        let handler = Arc::clone(&handler);
        async move { handler(account, call.params).await.map_err(|error| error.to_rpc()) }
    });
}

fn server_payload(params: &Value) -> Result<String, AuthError> {
    require_string(params, "serverId", IDENTIFIER_LIMIT)
}

pub fn register(registry: &mut Registry, account: &Arc<Account>) {
    on(registry, account, "auth:get-state", |account, _| async move { Ok(account.central_auth().get_state()) });
    on(registry, account, "auth:retry", |account, _| async move { Ok(account.central_auth().retry().await) });
    on(registry, account, "auth:sign-in", |account, params| async move {
        let create_account = params.get("createAccount").and_then(Value::as_bool).unwrap_or(false);
        Ok(account.central_auth().sign_in_with(create_account))
    });
    on(registry, account, "auth:cancel-sign-in", |account, _| async move { Ok(account.central_auth().cancel_sign_in()) });
    on(registry, account, "auth:password-sign-in", |account, params| async move {
        let input = inputs::parse_password_sign_in(&params)?;
        Ok(account.central_auth().password_sign_in(input).await)
    });
    on(registry, account, "auth:get-service-settings", |account, _| async move {
        account.settings().read().map_err(AuthError::Message)
    });
    on(registry, account, "auth:set-service-url", |account, params| async move {
        let url = match &params {
            Value::Null => None,
            value => Some(require_string(value, "url", inputs::BROWSER_URL_LIMIT)?),
        };
        let store = account.settings().clone();
        let settings = tokio::task::spawn_blocking(move || store.write(url.as_deref()))
            .await
            .map_err(|error| AuthError::Message(error.to_string()))?
            .map_err(AuthError::Message)?;
        account.central_auth().set_api_url(settings.get("url").and_then(Value::as_str)).await?;
        Ok(settings)
    });
    on(registry, account, "auth:check-service-url", |account, params| async move {
        let input = require_string(&params, "url", inputs::BROWSER_URL_LIMIT)?;
        service_check::check(account.transport().as_ref(), &input).await
    });
    on(registry, account, "auth:update-name", |account, params| async move {
        let name = inputs::parse_profile_name(&params)?;
        account.central_auth().update_name(&name).await
    });
    on(registry, account, "auth:update-avatar", |account, params| async move {
        let image = inputs::parse_avatar_image(&params)?;
        account.central_auth().update_avatar(image).await
    });
    on(registry, account, "auth:update-chat-color", |account, params| async move {
        let color = inputs::parse_chat_color(&params)?;
        account.central_auth().update_chat_color(color.as_deref()).await
    });
    on(registry, account, "auth:create-mobile-connect", |account, _| async move {
        let auth = account.central_auth().clone();
        mobile_connect::with_registered_host(account.host().as_ref(), |binding| {
            let auth = auth.clone();
            async move { auth.create_mobile_connect(&binding).await }
        })
        .await
    });
    on(registry, account, "auth:cancel-mobile-connect", |account, _| async move {
        let binding = account.host().mobile_connect_host().await;
        unit(account.central_auth().cancel_mobile_connect(binding.as_ref()).await)
    });
    on(registry, account, "auth:get-mobile-connect-link", |account, _| async move {
        let binding = account.host().mobile_connect_host().await;
        account.central_auth().get_mobile_connect_link(binding.as_ref())
    });
    on(registry, account, "auth:create-mobile-connect-link", |account, _| async move {
        let auth = account.central_auth().clone();
        mobile_connect::with_registered_host(account.host().as_ref(), |binding| {
            let auth = auth.clone();
            async move { auth.create_mobile_connect_link(&binding).await }
        })
        .await
    });
    on(registry, account, "auth:revoke-mobile-connect-link", |account, _| async move {
        let binding = account.host().mobile_connect_host().await;
        unit(account.central_auth().revoke_mobile_connect_link(binding.as_ref()).await)
    });
    on(registry, account, "auth:list-mobile-connected-devices", |account, _| async move {
        let binding = account.host().mobile_connect_host().await;
        account.central_auth().list_mobile_connected_devices(binding.as_ref()).await
    });
    on(registry, account, "auth:list-account-sessions", |account, _| async move {
        account.central_auth().list_account_sessions().await
    });
    on(registry, account, "auth:revoke-account-session", |account, params| async move {
        let session_id = require_string(&params, "sessionId", IDENTIFIER_LIMIT)?;
        unit(account.central_auth().revoke_account_session(&session_id).await)
    });
    on(registry, account, "auth:revoke-mobile-connected-device", |account, params| async move {
        let session_id = require_string(&params, "sessionId", IDENTIFIER_LIMIT)?;
        unit(account.central_auth().revoke_mobile_connected_device(&session_id).await)
    });
    on(registry, account, "auth:logout", |account, _| async move { account.central_auth().logout().await });
    on(registry, account, "auth:company-sign-in:get", |account, params| async move {
        let server_id = server_payload(&params)?;
        account.central_auth().company_sign_in_settings(&host_id(&account, &server_id).await?).await
    });
    on(registry, account, "auth:company-sign-in:test", |account, params| async move {
        let (server_id, input) = inputs::parse_test_company_sign_in(&params)?;
        account.central_auth().test_company_sign_in(&host_id(&account, &server_id).await?, &input).await
    });
    on(registry, account, "auth:company-sign-in:cancel-test", |account, _| async move {
        account.central_auth().cancel_company_sign_in_test();
        Ok(Value::Null)
    });
    on(registry, account, "auth:company-sign-in:set-enabled", |account, params| async move {
        let (server_id, enabled) = inputs::parse_set_company_sign_in_enabled(&params)?;
        account.central_auth().set_company_sign_in_enabled(&host_id(&account, &server_id).await?, enabled).await
    });
    on(registry, account, "auth:company-sign-in:remove", |account, params| async move {
        let server_id = server_payload(&params)?;
        account.central_auth().remove_company_sign_in(&host_id(&account, &server_id).await?).await
    });
    on(registry, account, "auth:company-sign-in:create-scim-token", |account, params| async move {
        let server_id = server_payload(&params)?;
        account.central_auth().create_company_sign_in_scim_token(&host_id(&account, &server_id).await?).await
    });
    on(registry, account, "auth:company-sign-in:revoke-scim-token", |account, params| async move {
        let server_id = server_payload(&params)?;
        account.central_auth().revoke_company_sign_in_scim_token(&host_id(&account, &server_id).await?).await
    });
    on(registry, account, "auth:list-owner-transfers", |account, _| async move {
        account.central_auth().incoming_owner_transfers().await
    });
    on(registry, account, "auth:accept-owner-transfer", |account, params| async move {
        let transfer_id = require_string(&params, "transferId", IDENTIFIER_LIMIT)?;
        let accepted = account.central_auth().accept_owner_transfer(&transfer_id).await?;
        account.refresh_servers();
        Ok(accepted)
    });
    on(registry, account, "auth:create-server-claim", |account, _| async move {
        account.central_auth().create_server_claim().await
    });
    on(registry, account, "auth:refresh-servers", |account, _| async move {
        account.refresh_servers();
        Ok(Value::Null)
    });
    on(registry, account, "auth:decline-owner-transfer", |account, params| async move {
        let transfer_id = require_string(&params, "transferId", IDENTIFIER_LIMIT)?;
        unit(account.central_auth().decline_owner_transfer(&transfer_id).await)
    });
}

/// The error of a channel as the renderer gets it (for callers outside this crate).
pub fn rpc_error(error: &AuthError) -> RpcError {
    error.to_rpc()
}
