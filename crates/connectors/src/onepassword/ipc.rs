use super::MAX_TOKEN_LENGTH;
use crate::Connectors;
use crate::error::ConnError;
use crate::ipc::{on, on_routed, string_payload};
use codebot_bridge::server::Registry;
use serde_json::Value;
use std::sync::Arc;

const IDENTIFIER_LIMIT: usize = 128;
pub const CAPABILITY: &str = "onepassword-connector-v1";
/// The main-only method for a person on another computer: the state, after the vaults were asked for new logins.
pub const STATUS_FOR_ANOTHER_COMPUTER: &str = "onepassword-connector:app.status";
pub const STATUS_ROUTE: &str = "/v1/admin/connectors/onepassword/status";
pub const CONNECT_ROUTE: &str = "/v1/admin/connectors/onepassword/connect";
pub const DISCONNECT_ROUTE: &str = "/v1/admin/connectors/onepassword/disconnect";

/// `decodeHostOnePasswordConnectorStatus(value)`: only the state, the vaults, the login count and the error of the
/// server's connection; the rest is `DISCONNECTED_ONEPASSWORD_CONNECTOR`.
pub fn decode_host_status(value: &Value) -> Result<Value, String> {
    let invalid = || "Invalid 1Password connector response.".to_owned();
    let status = value.as_object().ok_or_else(invalid)?;
    let state = status.get("state").and_then(Value::as_str).ok_or_else(invalid)?;
    let names = status.get("vaultNames").and_then(Value::as_array).filter(|names| names.iter().all(Value::is_string)).ok_or_else(invalid)?;
    let count = status.get("loginCount").filter(|count| count.is_null() || count.is_number()).ok_or_else(invalid)?;
    if !crate::remote::is_nullable_string(status.get("error")) {
        return Err(invalid());
    }
    let state = if state == "connecting" || state == "connected" { state } else { "disconnected" };
    let connected = state == "connected";
    Ok(serde_json::json!({
        "state": state,
        "setup": { "cli": "checking", "cliVersion": null, "canInstall": false, "appIntegration": null },
        "accounts": [],
        "vaultNames": if connected { Value::Array(names.clone()) } else { serde_json::json!([]) },
        "loginCount": if connected { count.clone() } else { Value::Null },
        "error": status["error"],
    }))
}

async fn remote_post(connectors: &Connectors, server: &str, path: &'static str, body: Value) -> Result<Value, ConnError> {
    crate::remote::post(connectors, server, CAPABILITY, path, body, decode_host_status).await
}

pub fn decode_connect_input(value: &Value) -> Result<Option<String>, ConnError> {
    let Some(input) = value.as_object() else {
        return Err(ConnError::new("Invalid 1Password connect input."));
    };
    match input.get("accountId") {
        Some(Value::Null) => Ok(None),
        other => string_payload(other.unwrap_or(&Value::Null), "accountId", IDENTIFIER_LIMIT).map(Some),
    }
}

pub fn decode_host_connect_input(value: &Value) -> Result<String, ConnError> {
    let Some(input) = value.as_object() else {
        return Err(ConnError::new("Invalid 1Password connect input."));
    };
    let token = string_payload(input.get("token").unwrap_or(&Value::Null), "token", MAX_TOKEN_LENGTH)?;
    crate::redact::register_secret(codebot_catalog::skills::js_trim(&token));
    Ok(token)
}

async fn open_app(connectors: Arc<Connectors>) -> Result<Value, ConnError> {
    let effects = connectors.effects();
    let open = move |url: String| effects.open_link(url);
    connectors.onepassword().open_app(&open).await?;
    Ok(Value::Null)
}

pub fn register(registry: &mut Registry, connectors: &Arc<Connectors>) {
    on(registry, connectors, "onepassword-connector:status", |connectors, _| async move { Ok(connectors.onepassword().status()) });
    on(registry, connectors, "onepassword-connector:check-setup", |connectors, _| async move { Ok(connectors.onepassword().check_setup().await) });
    on(registry, connectors, "onepassword-connector:install-cli", |connectors, _| async move { Ok(connectors.onepassword().install_cli().await) });
    on(registry, connectors, "onepassword-connector:open-app", |connectors, _| open_app(connectors));
    on(registry, connectors, "onepassword-connector:connect", |connectors, payload| async move {
        let account = decode_connect_input(&payload)?;
        Ok(connectors.onepassword().connect(account).await)
    });
    on(registry, connectors, "onepassword-connector:connect-with-token", |connectors, payload| async move {
        let token = string_payload(&payload, "token", MAX_TOKEN_LENGTH)?;
        Ok(connectors.onepassword().connect_with_token(&token).await)
    });
    on(registry, connectors, "onepassword-connector:cancel", |connectors, _| async move { Ok(connectors.onepassword().cancel()) });
    on(registry, connectors, "onepassword-connector:disconnect", |connectors, _| async move { connectors.onepassword().disconnect().await });
    on(registry, connectors, STATUS_FOR_ANOTHER_COMPUTER, |connectors, _| async move { Ok(connectors.onepassword().refresh_logins().await) });
    on_routed(
        registry,
        connectors,
        "onepassword-connector:host-status",
        |connectors, _| async move { Ok(connectors.onepassword().status()) },
        |connectors, server, _| async move { remote_post(&connectors, &server, STATUS_ROUTE, serde_json::json!({})).await },
    );
    on_routed(
        registry,
        connectors,
        "onepassword-connector:host-connect-with-token",
        |connectors, payload| async move {
            let token = decode_host_connect_input(&payload)?;
            Ok(connectors.onepassword().connect_with_token(&token).await)
        },
        |connectors, server, payload| async move {
            let token = decode_host_connect_input(&payload)?;
            let body = serde_json::json!({ "token": codebot_catalog::skills::js_trim(&token) });
            remote_post(&connectors, &server, CONNECT_ROUTE, body).await
        },
    );
    on_routed(
        registry,
        connectors,
        "onepassword-connector:host-disconnect",
        |connectors, _| async move { connectors.onepassword().disconnect().await },
        |connectors, server, _| async move { remote_post(&connectors, &server, DISCONNECT_ROUTE, serde_json::json!({})).await },
    );
}
