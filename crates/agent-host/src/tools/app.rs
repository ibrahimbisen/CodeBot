//! The app's own requests for the tools whose work is in the app, not in the agent host: the core sets [`AppCalls`]
//! ([`set_app_calls`]), which answers a request as the app's channel handler does (with its checks and its events).
use crate::host::AgentHost;
use crate::providers::BoxFuture;
use serde_json::Value;
use std::sync::{Arc, PoisonError};

/// The app's channel handlers as the tools use them.
pub trait AppCalls: Send + Sync {
    /// One request (`method`, its params): the answer, or the failure text. The events go to the windows.
    fn call(&self, method: &str, params: Value) -> BoxFuture<Result<Value, String>>;
    /// Whether the app answers `method`.
    fn has(&self, method: &str) -> bool;
}

/// Sets (or clears) the app's requests.
pub fn set_app_calls(host: &AgentHost, calls: Option<Arc<dyn AppCalls>>) {
    *host.tools().app.write().unwrap_or_else(PoisonError::into_inner) = calls;
}

pub(crate) fn app_calls(host: &AgentHost) -> Option<Arc<dyn AppCalls>> {
    host.tools().app.read().unwrap_or_else(PoisonError::into_inner).clone()
}

/// A request of a local channel (`{ serverId: "local", payload }` when `scoped`): the answer or the failure text.
pub(crate) async fn call(host: &AgentHost, method: &str, params: Value) -> Result<Value, String> {
    let Some(calls) = app_calls(host) else {
        return Err(crate::texts::text("error.app.notReady"));
    };
    if !calls.has(method) {
        tracing::warn!(method, "A tool needs an app request that the app does not answer.");
        return Err(crate::texts::text("error.app.notReady"));
    }
    calls.call(method, params).await
}

/// A request of a scoped local channel: `{ serverId: "local", payload }`.
pub(crate) async fn call_local(host: &AgentHost, method: &str, payload: Value) -> Result<Value, String> {
    call(host, method, serde_json::json!({ "serverId": "local", "payload": payload })).await
}

/// Whether the app answers `method`.
pub(crate) fn has(host: &AgentHost, method: &str) -> bool {
    app_calls(host).is_some_and(|calls| calls.has(method))
}
