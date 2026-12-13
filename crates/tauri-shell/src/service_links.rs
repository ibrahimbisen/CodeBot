//! The deep links that go to a service of the core, never to a page (`acceptDeepLink` of `src/main/index.ts`).
//!
//! The install grants of Slack and Discord (`codebot://slack-workspace`, `codebot://discord-guild`;
//! `receiveMessagingInstall`) go to `messaging:app.completeInstall` (owner MSG3, `crates/messaging-app`). That method
//! is the main process's: the renderer cannot call it. It finishes an install of this run, or forwards the grant to the
//! joined server that waits for it, and warns when nobody takes it. An accepted install shows the main window; a
//! failure is logged (`Unable to finish the <platform> install:`).
use std::sync::Arc;

use serde_json::{Value, json};
use tauri::{AppHandle, Manager};

use crate::core::Core;
use crate::shell;

/// The core method that finishes a Slack or Discord install (`crates/messaging-app/src/ipc.rs`).
pub const COMPLETE_INSTALL: &str = "messaging:app.completeInstall";

/// The params of [`COMPLETE_INSTALL`]: `platform` is `slack` or `discord`.
pub fn install_params(platform: &str, nonce: &str, grant: &str) -> Value {
    json!({ "platform": platform, "nonce": nonce, "grant": grant })
}

/// Whether the core took the grant (`{ accepted: true }`).
pub fn accepted(answer: &Value) -> bool {
    answer.get("accepted") == Some(&Value::Bool(true))
}

/// `receiveMessagingInstall(link)`: sends the grant to the core, without waiting. Nothing before the core starts
/// (Electron: no services yet).
pub fn messaging_install(app: &AppHandle, platform: &'static str, nonce: String, grant: String) {
    let Some(core) = app.try_state::<Arc<Core>>().map(|core| Arc::clone(&core)) else { return };
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        match core.request(COMPLETE_INSTALL, install_params(platform, &nonce, &grant)).await {
            Ok(answer) if accepted(&answer) => {
                if let Some(window) = app.get_webview_window(shell::MAIN_LABEL) {
                    crate::features::lifecycle::show_main_window(&app, &window);
                }
            }
            // The core warns when no install takes the grant.
            Ok(_) => {}
            Err(error) => tracing::error!(platform, error = %error.message, "Unable to finish the {platform} install"),
        }
    });
}

pub const RECEIVE_MCP_AUTHORIZATION_CODE: &str = "mcp:oauth.receiveAuthorizationCode";

pub fn mcp_authorization_code(app: &AppHandle, state: String, code: String) {
    let Some(core) = app.try_state::<Arc<Core>>().map(|core| Arc::clone(&core)) else { return };
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        match core.request(RECEIVE_MCP_AUTHORIZATION_CODE, json!({ "state": state, "code": code })).await {
            Ok(answer) if answer.get("received") == Some(&Value::Bool(true)) => {
                if let Some(window) = app.get_webview_window(shell::MAIN_LABEL) {
                    crate::features::lifecycle::show_main_window(&app, &window);
                }
            }
            Ok(_) => tracing::warn!("An MCP sign-in link came for a sign-in that has ended."),
            Err(error) => tracing::error!(error = %error.message, "Unable to finish the MCP sign-in"),
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_install_link_goes_to_the_core_method_of_messaging() {
        assert_eq!(
            install_params("slack", "n-1", "g-1"),
            json!({ "platform": "slack", "nonce": "n-1", "grant": "g-1" })
        );
        assert!(accepted(&json!({ "accepted": true })));
        for refused in [json!({ "accepted": false }), json!({}), json!(null), json!({ "accepted": "true" })] {
            assert!(!accepted(&refused), "{refused}");
        }
        let read = |path: &str| std::fs::read_to_string(format!("{}/../{path}", env!("CARGO_MANIFEST_DIR"))).unwrap();
        let ipc = read("messaging-app/src/ipc.rs");
        assert!(ipc.contains(&format!("pub const COMPLETE_INSTALL: &str = \"{COMPLETE_INSTALL}\";")));
        assert!(ipc.contains("Ok((platform, text(\"nonce\")?, text(\"grant\")?))"), "the params of the method");
        // The renderer can never call it: it is no app channel.
        assert!(!codebot_core::domain_endpoints::renderer_may_call(COMPLETE_INSTALL));
        assert!(crate::contract::endpoint(COMPLETE_INSTALL).is_none());
    }
}
