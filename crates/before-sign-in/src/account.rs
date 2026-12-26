//! The account service with the host credential only: no account session exists in this program.
use std::path::PathBuf;
use std::sync::Arc;

use codebot_account::cipher::SessionCipher;
use codebot_account::errors::AuthError;
use codebot_account::http::HttpTransport;
use codebot_account::settings::DEFAULT_URL;
use codebot_account::{CentralAuth, Options};
use codebot_lock_screen::before_sign_in::Record;
use codebot_team_webrtc::error::{ErrorKind, RtcError, RtcResult};
use codebot_team_webrtc::hooks::{HostHooks, SignalBootstrap, VerifiedTicket};
use futures::BoxFuture;
use serde_json::{Value, json};

mod futures {
    pub type BoxFuture<T> = std::pin::Pin<Box<dyn std::future::Future<Output = T> + Send>>;
}

/// Nothing is written to disk.
struct NoCipher;

impl SessionCipher for NoCipher {
    fn can_persist(&self) -> bool {
        false
    }
    fn encrypt(&self, _plain: &str) -> Result<Vec<u8>, AuthError> {
        Err(AuthError::message("This program keeps no sign-in."))
    }
    fn decrypt(&self, _sealed: &[u8]) -> Result<String, AuthError> {
        Err(AuthError::message("This program keeps no sign-in."))
    }
    fn keyring_changed(&self) -> bool {
        false
    }
}

/// The address is the built-in one. No file and no variable can send the host credential elsewhere.
pub fn central_auth(record: &Record) -> CentralAuth {
    let mut options = Options::new(PathBuf::new(), Arc::new(NoCipher), Arc::new(HttpTransport::new()));
    options.api_url = Some(DEFAULT_URL.to_string());
    let auth = CentralAuth::new(options);
    auth.use_host_credential(&record.server_id, Some(&record.machine_token));
    auth
}

/// The claims of a signed ticket that give a session here: the owner of this server, for this server.
pub fn owners_ticket(claims: &Value, server_id: &str, owner_user_id: &str) -> bool {
    let is = |name: &str, wanted: &str| claims.get(name).and_then(Value::as_str) == Some(wanted);
    is("hostId", server_id) && is("userId", owner_user_id) && is("role", "owner")
}

fn rtc_error(error: AuthError) -> RtcError {
    match error.api() {
        Some(api) => RtcError::request(api.status, String::new(), "The account service refused the request.".to_string()),
        None => RtcError::plain("The account service did not answer."),
    }
}

pub async fn ticket(auth: &CentralAuth, server_id: &str, failed_signal_url: Option<String>) -> RtcResult<SignalBootstrap> {
    let home = failed_signal_url.map_or_else(|| json!({}), |url| json!({ "failedSignalUrl": url }));
    let answer = auth.issue_remote_host_ticket(server_id, Some(&home)).await.map_err(rtc_error)?;
    let text = |key: &str| answer.get(key).and_then(Value::as_str).map(str::to_string);
    match (text("signalUrl"), text("ticket")) {
        (Some(signal_url), Some(ticket)) => Ok(SignalBootstrap { signal_url, ticket }),
        _ => Err(RtcError::plain("The account service gave no ticket.")),
    }
}

pub struct Hooks {
    pub auth: CentralAuth,
    pub server_id: String,
    pub owner_user_id: String,
}

impl HostHooks for Hooks {
    fn has_verify_client_ticket(&self) -> bool {
        true
    }

    fn verify_client_ticket(&self, ticket: String) -> BoxFuture<RtcResult<VerifiedTicket>> {
        let (auth, server, owner) = (self.auth.clone(), self.server_id.clone(), self.owner_user_id.clone());
        Box::pin(async move {
            let claims = auth.verify_remote_session_ticket(&ticket).await.map_err(rtc_error)?;
            if !owners_ticket(&claims, &server, &owner) {
                tracing::warn!("A person who is not the owner was refused.");
                return Err(RtcError::plain("Only the owner can reach this computer before sign-in."));
            }
            VerifiedTicket::from_value(&claims).ok_or_else(|| RtcError::plain("Invalid remote session ticket."))
        })
    }

    fn has_renew_signal(&self) -> bool {
        true
    }

    fn renew_signal(&self, host_id: String, failed_signal_url: Option<String>) -> BoxFuture<RtcResult<SignalBootstrap>> {
        let auth = self.auth.clone();
        Box::pin(async move { ticket(&auth, &host_id, failed_signal_url).await })
    }

    fn renewal_refused(&self, error: &RtcError) -> bool {
        matches!(&error.kind, ErrorKind::Request { status, .. } if (400..500).contains(status) && *status != 408 && *status != 429)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_owner_of_this_server_gets_a_session() {
        let claims = |host: &str, user: &str, role: &str| json!({ "hostId": host, "userId": user, "role": role });
        assert!(owners_ticket(&claims("h", "me", "owner"), "h", "me"));
        for refused in [claims("h", "me", "admin"), claims("h", "me", "member"), claims("h", "other", "owner"), claims("x", "me", "owner"), json!({})] {
            assert!(!owners_ticket(&refused, "h", "me"), "{refused}");
        }
    }
}
