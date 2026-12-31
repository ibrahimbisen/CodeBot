//! codebot-workspace-app: the app channels of agent folders, channel folders, local servers, macOS Automation and the
//! core side of Computer Use, and the window-free part of the hidden reload, for the app without a TypeScript main
//! process (the Tauri shell). The groups of `crates/core/src/channels/` (owner WS) register them.
pub mod agent_folders;
pub mod channel_folders;
pub mod collate;
pub mod explorer_remote;
pub mod folders;
pub mod hidden_reload;
pub mod local_servers;
pub mod inputs;
pub mod mac_automation;
pub use codebot_bridge::node_path;
pub mod ports;
pub mod remote;
#[cfg(all(test, unix))]
#[path = "../../bridge/tests/support/executable.rs"]
mod test_executable;
pub mod serial;
pub mod texts;

use codebot_app_services::ServiceError;
use codebot_bridge::protocol::{RpcError, code};
use codebot_bridge::server::CallResult;
use serde_json::Value;
use std::future::Future;

/// Runs blocking work (file system, database) on the blocking threads.
pub(crate) async fn blocking<T: Send + 'static>(work: impl FnOnce() -> T + Send + 'static) -> T {
    match tokio::task::spawn_blocking(work).await {
        Ok(value) => value,
        Err(error) => std::panic::resume_unwind(error.into_panic()),
    }
}

/// The answer of a channel call that runs as its own task: it runs to its end even when the bridge drops the call
/// (`$/cancel`, a closed window), as the promise of an Electron handler does. A panic is an internal error.
pub fn spawned<F>(call: F) -> impl Future<Output = CallResult> + Send + 'static
where
    F: Future<Output = Result<Value, ServiceError>> + Send + 'static,
{
    let task = tokio::spawn(call);
    async move {
        match task.await {
            Ok(answer) => answer.map_err(RpcError::from),
            Err(error) => {
                tracing::error!(%error, "an app channel call failed");
                Err(RpcError::new(code::INTERNAL, "The call failed."))
            }
        }
    }
}
