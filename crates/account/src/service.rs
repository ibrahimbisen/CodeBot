//! The account as the other channel groups call it: [`codebot_app_services::CentralAuth`] on [`CentralAuth`]
//! (installed with `AppServices::install_account`).
use std::time::Duration;

use async_trait::async_trait;
use codebot_app_services::account::{AuthRequest, HostSiteCredential, encode_form_data};
use codebot_app_services::{CentralAuth as AccountService, ServiceError};
use serde_json::Value;

use crate::central_auth::{CentralAuth, Init};
use crate::errors::AuthError;

/// The error of a shared service call: the text and the reference that the renderer shows.
pub fn service_error(error: AuthError) -> ServiceError {
    ServiceError { message: error.text(), reference: error.error_reference() }
}

/// The request method as fetch sends it (`DELETE`, `GET`, `HEAD`, `OPTIONS`, `POST` and `PUT` in upper case).
fn fetch_method(method: &str) -> Result<&'static str, ServiceError> {
    const METHODS: [&str; 7] = ["DELETE", "GET", "HEAD", "OPTIONS", "POST", "PUT", "PATCH"];
    if method.is_empty() {
        return Ok("GET");
    }
    METHODS
        .into_iter()
        .find(|known| known.eq_ignore_ascii_case(method))
        .ok_or_else(|| ServiceError::new(format!("'{method}' is not a valid HTTP method.")))
}

/// The fetch `init` of a shared request: a text body is `text/plain;charset=UTF-8` unless a type is given; a form is
/// sent as undici sends a `FormData`.
fn init_of(request: AuthRequest) -> Result<Init, ServiceError> {
    let mut init = Init::method(fetch_method(&request.method)?);
    for (name, value) in request.headers {
        init = init.with_header(&name, &value);
    }
    let has_type = |init: &Init| init.headers.iter().any(|(name, _)| name.eq_ignore_ascii_case("content-type"));
    if let Some(fields) = request.form {
        let (content_type, body) = encode_form_data(&fields, rand::random_range(0..100_000_000_000));
        if !has_type(&init) {
            init = init.with_header("content-type", &content_type);
        }
        init.body = Some(body);
    } else if let Some(text) = request.body {
        if !has_type(&init) {
            init = init.with_header("content-type", "text/plain;charset=UTF-8");
        }
        init.body = Some(text.into_bytes());
    }
    Ok(init)
}

fn millis(timeout_ms: Option<u64>) -> Option<Duration> {
    timeout_ms.map(Duration::from_millis)
}

#[async_trait]
impl AccountService for CentralAuth {
    async fn get_state(&self) -> Result<Value, ServiceError> {
        Ok(CentralAuth::get_state(self))
    }

    async fn has_session(&self) -> bool {
        CentralAuth::has_session(self)
    }

    async fn get_signed_in_user(&self) -> Result<Value, ServiceError> {
        CentralAuth::get_signed_in_user(self).map_err(service_error)
    }

    async fn host_site_credential(&self, host_id: &str) -> Option<HostSiteCredential> {
        let credential = CentralAuth::host_site_credential(self, host_id)?;
        Some(HostSiteCredential {
            host_id: credential["hostId"].as_str()?.to_owned(),
            machine_token: credential["machineToken"].as_str()?.to_owned(),
        })
    }

    async fn forget_host_credential(&self, host_id: &str) {
        if let Err(error) = CentralAuth::forget_host_credential(self, host_id).await {
            tracing::warn!("account: the computer's credential was not removed from the stored sign-in: {}", error.text());
        }
    }

    async fn use_host_credential(&self, host_id: &str, machine_token: Option<String>) {
        CentralAuth::use_host_credential(self, host_id, machine_token.as_deref());
    }

    async fn resolve_api_url(&self, path: &str) -> Result<String, ServiceError> {
        CentralAuth::resolve_api_url(self, path).map_err(service_error)
    }

    async fn request_authorized(&self, path: &str, init: AuthRequest, timeout_ms: Option<u64>) -> Result<Value, ServiceError> {
        let init = init_of(init)?;
        CentralAuth::request_authorized(self, path, init, millis(timeout_ms)).await.map_err(service_error)
    }

    async fn download_authorized(&self, path: &str, timeout_ms: Option<u64>) -> Result<Vec<u8>, ServiceError> {
        CentralAuth::download_authorized(self, path, millis(timeout_ms)).await.map_err(service_error)
    }

    async fn list_remote_signal_homes(&self, host_id: &str) -> Result<Vec<Value>, ServiceError> {
        CentralAuth::list_remote_signal_homes(self, host_id).await.map_err(service_error)
    }

    async fn register_remote_host(&self, input: Value) -> Result<Value, ServiceError> {
        CentralAuth::register_remote_host(self, &input).await.map_err(service_error)
    }

    async fn hand_over_remote_host_key(&self, host_id: &str, handover: Value) -> Result<String, ServiceError> {
        CentralAuth::hand_over_remote_host_key(self, host_id, &handover).await.map(str::to_owned).map_err(service_error)
    }

    async fn issue_remote_host_ticket(&self, host_id: &str, home: Option<Value>) -> Result<Value, ServiceError> {
        CentralAuth::issue_remote_host_ticket(self, host_id, home.as_ref()).await.map_err(service_error)
    }

    async fn verify_remote_session_ticket(&self, ticket: &str) -> Result<Value, ServiceError> {
        CentralAuth::verify_remote_session_ticket(self, ticket).await.map_err(service_error)
    }

    async fn register_webhook_route(&self, host_id: &str, route_id: &str) -> Result<(), ServiceError> {
        CentralAuth::register_webhook_route(self, host_id, route_id).await.map_err(service_error)
    }

    async fn revoke_webhook_route(&self, host_id: &str, route_id: &str) -> Result<(), ServiceError> {
        CentralAuth::revoke_webhook_route(self, host_id, route_id).await.map_err(service_error)
    }

    async fn send_push_notification(&self, host_id: &str, request: Value) -> Result<String, ServiceError> {
        CentralAuth::send_push_notification(self, host_id, &request).await.map(str::to_string).map_err(service_error)
    }

    async fn send_live_activity_push(&self, host_id: &str, push: Value) -> Result<String, ServiceError> {
        CentralAuth::send_live_activity_push(self, host_id, &push).await.map(str::to_string).map_err(service_error)
    }

    async fn issue_webhook_route(&self, host_id: &str) -> Result<String, ServiceError> {
        CentralAuth::issue_webhook_route(self, host_id).await.map_err(service_error)
    }

    async fn issue_github_route(&self, host_id: &str, github_token: &str, repositories: &[String]) -> Result<Value, ServiceError> {
        CentralAuth::issue_github_route(self, host_id, github_token, repositories).await.map_err(service_error)
    }

    async fn issue_slack_route(&self, host_id: &str) -> Result<Value, ServiceError> {
        CentralAuth::issue_slack_route(self, host_id).await.map_err(service_error)
    }

    async fn unlink_slack_workspace(&self, host_id: &str, team_id: &str) -> Result<(), ServiceError> {
        CentralAuth::unlink_slack_workspace(self, host_id, team_id).await.map_err(service_error)
    }

    async fn issue_discord_route(&self, host_id: &str) -> Result<String, ServiceError> {
        CentralAuth::issue_discord_route(self, host_id).await.map_err(service_error)
    }

    async fn unlink_discord_guild(&self, host_id: &str, guild_id: &str) -> Result<(), ServiceError> {
        CentralAuth::unlink_discord_guild(self, host_id, guild_id).await.map_err(service_error)
    }

    async fn issue_telegram_route(&self, host_id: &str) -> Result<Value, ServiceError> {
        CentralAuth::issue_telegram_route(self, host_id).await.map_err(service_error)
    }

    async fn create_telegram_link(&self, host_id: &str) -> Result<Value, ServiceError> {
        CentralAuth::create_telegram_link(self, host_id).await.map_err(service_error)
    }

    async fn unlink_telegram_chat(&self, host_id: &str, chat_id: &str) -> Result<(), ServiceError> {
        CentralAuth::unlink_telegram_chat(self, host_id, chat_id).await.map_err(service_error)
    }

    async fn list_remote_members(&self, host_id: &str) -> Result<Vec<Value>, ServiceError> {
        CentralAuth::list_remote_members(self, host_id).await.map_err(service_error)
    }

    async fn list_remote_hosts(&self) -> Result<Vec<Value>, ServiceError> {
        CentralAuth::list_remote_hosts(self).await.map_err(service_error)
    }

    async fn remove_owned_remote_host(&self, host_id: &str) -> Result<(), ServiceError> {
        CentralAuth::remove_owned_remote_host(self, host_id).await.map_err(service_error)
    }

    async fn update_remote_member(&self, host_id: &str, membership_id: &str, role: &str, reactivate: bool) -> Result<(), ServiceError> {
        CentralAuth::update_remote_member(self, host_id, membership_id, role, reactivate).await.map_err(service_error)
    }

    async fn remove_remote_member(&self, host_id: &str, membership_id: &str) -> Result<(), ServiceError> {
        CentralAuth::remove_remote_member(self, host_id, membership_id).await.map_err(service_error)
    }

    async fn create_remote_invite(&self, host_id: &str, input: Value) -> Result<Value, ServiceError> {
        CentralAuth::create_remote_invite(self, host_id, &input).await.map_err(service_error)
    }

    async fn list_remote_invites(&self, host_id: &str) -> Result<Vec<Value>, ServiceError> {
        CentralAuth::list_remote_invites(self, host_id).await.map_err(service_error)
    }

    async fn revoke_remote_invite(&self, invite_id: &str) -> Result<(), ServiceError> {
        CentralAuth::revoke_remote_invite(self, invite_id).await.map_err(service_error)
    }

    async fn send_team_invite_email(&self, input: Value) -> Result<(), ServiceError> {
        CentralAuth::send_team_invite_email(self, &input).await.map_err(service_error)
    }

    async fn update_remote_host_logo(
        &self,
        host_id: &str,
        image: Option<(String, Vec<u8>)>,
        version: Option<String>,
    ) -> Result<Option<String>, ServiceError> {
        CentralAuth::update_remote_host_logo(self, host_id, image, version.as_deref()).await.map_err(service_error)
    }

    async fn download_remote_host_logo(&self, host_id: &str, version: &str) -> Result<(Vec<u8>, String), ServiceError> {
        CentralAuth::download_remote_host_logo(self, host_id, version).await.map_err(service_error)
    }

    async fn update_remote_host_appearance(&self, host_id: &str, appearance: Value) -> Result<(), ServiceError> {
        CentralAuth::update_remote_host_appearance(self, host_id, &appearance).await.map_err(service_error)
    }

    async fn end_remote_session(&self, session_id: &str) -> Result<(), ServiceError> {
        CentralAuth::end_remote_session(self, session_id).await.map_err(service_error)
    }

    async fn start_remote_session(&self, host_id: &str) -> Result<Value, ServiceError> {
        CentralAuth::start_remote_session(self, host_id).await.map_err(service_error)
    }

    async fn issue_remote_session_ticket(&self, session_id: &str, client_public_key: &str) -> Result<Value, ServiceError> {
        CentralAuth::issue_remote_session_ticket(self, session_id, client_public_key).await.map_err(service_error)
    }

    async fn preview_remote_invite(&self, token: &str) -> Result<Value, ServiceError> {
        CentralAuth::preview_remote_invite(self, token).await.map_err(service_error)
    }

    async fn accept_remote_invite(&self, token: &str) -> Result<Value, ServiceError> {
        CentralAuth::accept_remote_invite(self, token).await.map_err(service_error)
    }

    async fn set_remote_host_hidden(&self, host_id: &str, hidden: bool) -> Result<(), ServiceError> {
        CentralAuth::set_remote_host_hidden(self, host_id, hidden).await.map_err(service_error)
    }

    async fn create_team_auth_ticket(&self, server_id: &str) -> Result<String, ServiceError> {
        CentralAuth::create_team_auth_ticket(self, server_id).await.map_err(service_error)
    }

    async fn redeem_team_auth_ticket(&self, ticket: &str, server_id: &str) -> Result<Option<Value>, ServiceError> {
        CentralAuth::redeem_team_auth_ticket(self, ticket, server_id).await.map_err(service_error)
    }

    async fn pending_owner_transfer(&self, host_id: &str) -> Result<Value, ServiceError> {
        CentralAuth::pending_owner_transfer(self, host_id).await.map_err(service_error)
    }

    async fn start_owner_transfer(&self, host_id: &str, email: &str) -> Result<Value, ServiceError> {
        CentralAuth::start_owner_transfer(self, host_id, email).await.map_err(service_error)
    }

    async fn cancel_owner_transfer(&self, host_id: &str) -> Result<(), ServiceError> {
        CentralAuth::cancel_owner_transfer(self, host_id).await.map_err(service_error)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use codebot_app_services::account::FormField;
    use serde_json::json;

    #[test]
    fn requests_are_sent_as_fetch_sends_them() {
        let init = init_of(AuthRequest { method: "post".into(), body: Some("hi".into()), ..AuthRequest::default() }).unwrap();
        assert_eq!(init.method, "POST");
        assert_eq!(init.headers, vec![("content-type".to_owned(), "text/plain;charset=UTF-8".to_owned())]);
        assert_eq!(init.body.as_deref(), Some(b"hi".as_slice()));
        let json = init_of(AuthRequest::json("PATCH", &json!({ "a": 1 }))).unwrap();
        assert_eq!((json.method, json.headers.len(), json.body.as_deref()), ("PATCH", 1, Some(br#"{"a":1}"#.as_slice())));
        let form = init_of(AuthRequest::form("PUT", vec![FormField::text("a", "b")])).unwrap();
        let content_type = &form.headers[0].1;
        assert!(content_type.starts_with("multipart/form-data; boundary=----formdata-undici-0"), "{content_type}");
        assert_eq!(content_type.len(), "multipart/form-data; boundary=----formdata-undici-0".len() + 11);
        assert_eq!(init_of(AuthRequest::get()).unwrap().method, "GET");
        assert_eq!(init_of(AuthRequest { method: "BREW".into(), ..AuthRequest::default() }).unwrap_err().message, "'BREW' is not a valid HTTP method.");
    }

    #[test]
    fn errors_keep_their_text_and_reference() {
        let error = service_error(crate::errors::ApiError::sign_in_required().into());
        assert_eq!(error, ServiceError::with_reference(crate::texts::SIGN_IN_REQUIRED, "http/401/unauthorized"));
        assert_eq!(service_error(AuthError::Timeout).reference.as_deref(), Some("error/TimeoutError"));
    }
}
