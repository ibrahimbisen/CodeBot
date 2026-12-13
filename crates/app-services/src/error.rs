//! The error of a shared service call, as the Electron app shows it.
use codebot_bridge::protocol::{RpcError, code};
use serde_json::json;
use std::fmt;

/// A failed call of a shared service: the English text of the Electron app (`sourceText(key)`) and, when the Electron
/// error has one, the user-error reference (`errorReference` of packages/user-errors; the renderer reads it from
/// `Error[ref:<reference>]: <text>`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServiceError {
    pub message: String,
    pub reference: Option<String>,
}

/// `error.app.notReady`.
pub const TEXT_NOT_READY: &str = "CodeBot is not ready.";
/// `error.auth.signInFirst`.
pub const TEXT_SIGN_IN_FIRST: &str = "Sign in to CodeBot first.";
/// `error.remote.serverNotFound`.
pub const TEXT_SERVER_NOT_FOUND: &str = "Remote server not found.";
/// `error.team.agentSettingsUnsupported`.
pub const TEXT_AGENT_SETTINGS_UNSUPPORTED: &str = "Agent settings are not supported by this connection.";

impl ServiceError {
    pub fn new(message: impl Into<String>) -> Self {
        Self { message: message.into(), reference: None }
    }

    pub fn with_reference(message: impl Into<String>, reference: impl Into<String>) -> Self {
        Self { message: message.into(), reference: Some(reference.into()) }
    }

    /// The service is not running yet: `error.app.notReady`, no reference (Electron's `DynamicIslandFailed` and
    /// `AgentDockFailed` before the agent service is set).
    pub fn not_ready() -> Self {
        Self::new(TEXT_NOT_READY)
    }

    /// Nobody is signed in: `CentralAuthManager.getSignedInUser` throws `AuthApiError(401, "unauthorized",
    /// error.auth.signInFirst)`, and `errorReference` gives it `http/401/unauthorized`.
    pub fn sign_in_first() -> Self {
        Self::with_reference(TEXT_SIGN_IN_FIRST, "http/401/unauthorized")
    }

    /// The server is not in the server list: `RemoteServerStore.require` throws `error.remote.serverNotFound`.
    pub fn server_not_found() -> Self {
        Self::new(TEXT_SERVER_NOT_FOUND)
    }

    pub fn is_not_ready(&self) -> bool {
        self.message == TEXT_NOT_READY && self.reference.is_none()
    }
}

impl fmt::Display for ServiceError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.reference {
            Some(reference) => write!(f, "{} ({reference})", self.message),
            None => f.write_str(&self.message),
        }
    }
}

impl std::error::Error for ServiceError {}

/// The error of an app channel: the text, and the reference in `data.reference` (the Tauri shell makes
/// `Error[ref:<reference>]: <text>` of it, `contract::rejection`).
impl From<ServiceError> for RpcError {
    fn from(error: ServiceError) -> Self {
        let mut rpc = RpcError::new(code::INTERNAL, error.message);
        if let Some(reference) = error.reference {
            rpc.data = Some(json!({ "reference": reference }));
        }
        rpc
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn catalog(file: &str) -> String {
        let path = format!("{}/../../packages/i18n/src/messages/en/error/{file}", env!("CARGO_MANIFEST_DIR"));
        std::fs::read_to_string(path).unwrap()
    }

    #[test]
    fn the_texts_are_those_of_the_app() {
        for (file, key, text) in [
            ("app.ts", "error.app.notReady", TEXT_NOT_READY),
            ("auth.ts", "error.auth.signInFirst", TEXT_SIGN_IN_FIRST),
            ("remote.ts", "error.remote.serverNotFound", TEXT_SERVER_NOT_FOUND),
            ("team.ts", "error.team.agentSettingsUnsupported", TEXT_AGENT_SETTINGS_UNSUPPORTED),
        ] {
            assert!(catalog(file).contains(&format!("\"{key}\": \"{text}\"")), "{key}");
        }
        let auth =
            std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/../../src/main/central-auth-manager.ts"))
                .unwrap();
        assert!(auth.contains(r#"throw new AuthApiError(401, "unauthorized", sourceText("error.auth.signInFirst"));"#));
        let store =
            std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/../../src/main/remote-server-store.ts"))
                .unwrap();
        assert!(store.contains(r#"if (!server) throw new Error(sourceText("error.remote.serverNotFound"));"#));
    }

    #[test]
    fn a_service_error_is_a_channel_error_with_its_reference() {
        let plain = RpcError::from(ServiceError::not_ready());
        assert_eq!((plain.message.as_str(), plain.data), (TEXT_NOT_READY, None));
        let signed_out = RpcError::from(ServiceError::sign_in_first());
        assert_eq!(signed_out.message, TEXT_SIGN_IN_FIRST);
        assert_eq!(signed_out.data, Some(json!({ "reference": "http/401/unauthorized" })));
        assert!(ServiceError::not_ready().is_not_ready());
        assert!(!ServiceError::sign_in_first().is_not_ready());
    }
}
