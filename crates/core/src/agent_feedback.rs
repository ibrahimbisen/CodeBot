//! The account service client and the app facts of the agents' feedback tools (`send_feedback`, `withdraw_feedback`
//! and `agent:withdraw-feedback`): `feedbackSender(centralAuth)` and `feedbackFacts(host)` of `src/main/feedback.ts`,
//! as `src/main/application-services.ts` gives them to the agent service.
//!
//! The session is the account's own ([`codebot_account::CentralAuth`]): the bearer token, the deadline and the end of a
//! revoked session stay there. [`keep_central_auth`] keeps it when the account starts (`channels::auth`), and
//! [`connect`] gives the host the client and the facts (`agent_wiring::connect`). A request before the account is
//! kept counts as signed out.
use std::sync::{Arc, PoisonError, RwLock};

use codebot_account::{AuthError, CentralAuth, Init};
use codebot_agent_host::AgentHost;
use codebot_runtime::tools::net::BoxFuture;
use codebot_runtime::tools::net::feedback::FeedbackFacts;
use codebot_runtime::tools::net::feedback_http::{AuthApiError, AuthFailure, AuthResponse, AuthTransport, FeedbackSender};
use serde_json::Value;

use crate::channels::Context;

/// The account's session, when the account started.
#[derive(Default)]
struct KeptCentralAuth(RwLock<Option<CentralAuth>>);

/// Keeps the account's session for the feedback tools.
pub fn keep_central_auth(context: &Context, auth: &CentralAuth) {
    let kept = context.shared(|_| KeptCentralAuth::default());
    *kept.0.write().unwrap_or_else(PoisonError::into_inner) = Some(auth.clone());
}

/// `FeedbackAuth` on the account's session.
struct AccountTransport(Context);

impl AccountTransport {
    fn auth(&self) -> Option<CentralAuth> {
        self.0.shared(|_| KeptCentralAuth::default()).0.read().unwrap_or_else(PoisonError::into_inner).clone()
    }
}

impl AuthTransport for AccountTransport {
    fn signed_in(&self) -> bool {
        self.auth().is_some_and(|auth| auth.get_state().get("status").and_then(Value::as_str) == Some("signed_in"))
    }

    fn post_json<'a>(&'a self, path: &'a str, body: String) -> BoxFuture<'a, Result<AuthResponse, AuthFailure>> {
        let auth = self.auth();
        Box::pin(async move {
            let Some(auth) = auth else {
                let signed_out = codebot_account::ApiError::sign_in_required();
                return Err(AuthFailure::Api(AuthApiError {
                    status: signed_out.status,
                    code: signed_out.code,
                    message: signed_out.message,
                    retry_after_seconds: None,
                }));
            };
            let init = Init {
                method: "POST",
                headers: vec![("Content-Type".to_owned(), "application/json".to_owned())],
                body: Some(body.into_bytes()),
            };
            match auth.request_authorized(path, init, None).await {
                // `null` is the answer without a body (204).
                Ok(Value::Null) => Ok(AuthResponse { status: 204, retry_after: None, body: Vec::new() }),
                Ok(value) => Ok(AuthResponse {
                    status: 200,
                    retry_after: None,
                    body: serde_json::to_vec(&value).unwrap_or_default(),
                }),
                Err(AuthError::Api(api)) => Err(AuthFailure::Api(AuthApiError {
                    status: api.status,
                    code: api.code,
                    message: api.message,
                    retry_after_seconds: api.retry_after_seconds,
                })),
                Err(other) => Err(AuthFailure::Other(other.text())),
            }
        })
    }

    fn now_ms(&self) -> f64 {
        std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0.0, |elapsed| elapsed.as_millis() as f64)
    }
}

/// `feedbackFacts(host)`: the platform, the app version, the system and where the app runs.
fn facts(context: &Context) -> FeedbackFacts {
    let platform = match std::env::consts::OS {
        "macos" => "macOS",
        "windows" => "Windows",
        _ => "Linux",
    };
    let arch = match std::env::consts::ARCH {
        "x86_64" => "x64",
        "aarch64" => "arm64",
        other => other,
    };
    let system = crate::channels::app::fonts::system_version().unwrap_or_default();
    FeedbackFacts {
        platform: platform.to_owned(),
        version: context.app_version.clone().filter(|version| !version.is_empty()),
        os: Some(format!("{platform} {system} ({arch})")),
        built_from_source: !context.packaged,
        host: Some(if context.local_server_child.is_some() { "Server" } else { "Desktop app" }.to_owned()),
    }
}

/// Gives the host the account service client of the feedback reports and the app facts.
pub fn connect(host: &AgentHost, context: &Context) {
    host.lifecycle().set_feedback(Arc::new(FeedbackSender::new(Arc::new(AccountTransport(context.clone())))));
    codebot_agent_host::tools::feedback::set_feedback_facts(host, facts(context));
}
