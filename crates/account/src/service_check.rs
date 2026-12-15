use std::time::Duration;

use serde_json::{Value, json};
use url::Url;

use crate::errors::AuthError;
use crate::http::{Request, Transport};
use crate::js;
use crate::settings::normalize_url;
use crate::texts;

const CHECK_TIMEOUT: Duration = Duration::from_secs(10);
const PROVIDER_NAME_LIMIT: usize = 60;

pub fn address_url(input: &str) -> Result<String, AuthError> {
    let trimmed = js::trim(input);
    if trimmed.contains("://") {
        return normalize_url(trimmed).map_err(AuthError::Message);
    }
    if trimmed.is_empty() {
        return Err(AuthError::message(texts::ACCOUNT_SERVICE_ADDRESS_INVALID));
    }
    normalize_url(&format!("https://{trimmed}"))
        .map_err(|_| AuthError::message(texts::ACCOUNT_SERVICE_ADDRESS_INVALID))
}

async fn read_json(transport: &dyn Transport, origin: &str, path: &str) -> Option<Value> {
    let url = Url::parse(origin).ok()?.join(path).ok()?;
    let mut request = Request::new("GET", url, CHECK_TIMEOUT);
    request.redirect_error = true;
    let response = transport.fetch(request).await.ok()?;
    if !response.ok() {
        return None;
    }
    serde_json::from_slice(&response.body).ok()
}

fn provider_name(body: &Value) -> Option<String> {
    let name = js::trim(body.get("login")?.get("providerName")?.as_str()?);
    (!name.is_empty() && js::utf16_len(name) <= PROVIDER_NAME_LIMIT).then(|| name.to_owned())
}

/// A server that keeps its own accounts lets new users create an account (`login.signUp`).
fn can_create_account(body: &Value) -> bool {
    body.get("login").and_then(|login| login.get("signUp")).and_then(Value::as_bool) == Some(true)
}

fn can_sign_in_in_app(body: &Value) -> bool {
    let Some(login) = body.get("login") else { return false };
    login.get("kind").and_then(Value::as_str) == Some("password")
        && login.pointer("/inApp/signIn").and_then(Value::as_str) == Some("/v1/auth/password/sign-in")
}

pub async fn check(transport: &dyn Transport, input: &str) -> Result<Value, AuthError> {
    let url = address_url(input)?;
    let config = read_json(transport, &url, "/v1/auth/config").await;
    let name = config.as_ref().and_then(provider_name);
    let create = config.as_ref().is_some_and(can_create_account);
    let in_app = name.is_none() && config.as_ref().is_some_and(can_sign_in_in_app);
    if name.is_some() || create || in_app {
        return Ok(json!({ "url": url, "providerName": name, "canCreateAccount": create, "passwordSignIn": in_app }));
    }
    let live = read_json(transport, &url, "/health/live").await;
    if live
        .as_ref()
        .and_then(|body| body.get("status"))
        .and_then(Value::as_str)
        == Some("ok")
    {
        return Ok(json!({ "url": url, "providerName": null, "canCreateAccount": false, "passwordSignIn": false }));
    }
    Err(AuthError::message(texts::ACCOUNT_SERVICE_NOT_FOUND))
}
