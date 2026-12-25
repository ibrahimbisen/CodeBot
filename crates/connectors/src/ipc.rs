use crate::Connectors;
use crate::error::ConnError;
use codebot_bridge::server::{Call, Registry};
use serde_json::Value;
use std::future::Future;
use std::sync::Arc;

pub const LOCAL_SERVER_ID: &str = "local";
const MAX_IDENTIFIER: usize = 128;

pub const RENDERER_METHODS: &[&str] = &[
    "vault:list",
    "vault:save",
    "vault:delete",
    "vault:reveal",
    "vault:copy",
    "vault:import-csv",
    "vault:reset",
    "vault:codes",
    "vault:host-list",
    "vault:host-save",
    "vault:host-delete",
    "vault:host-reveal",
    "vault:host-copy",
    "vault:host-reset",
    "vault:host-codes",
    "vault:host-import-csv",
    "bitwarden-connector:status",
    "bitwarden-connector:connect",
    "bitwarden-connector:disconnect",
    "bitwarden-connector:host-status",
    "bitwarden-connector:host-connect",
    "bitwarden-connector:host-disconnect",
    "password-managers:list",
    "password-managers:connect",
    "password-managers:cancel",
    "password-managers:disconnect",
    "password-managers:open-sign-in",
    "password-managers:host-list",
    "password-managers:host-connect",
    "password-managers:host-cancel",
    "password-managers:host-disconnect",
    "password-managers:host-open-sign-in",
    "onepassword-connector:status",
    "onepassword-connector:check-setup",
    "onepassword-connector:install-cli",
    "onepassword-connector:open-app",
    "onepassword-connector:connect",
    "onepassword-connector:connect-with-token",
    "onepassword-connector:cancel",
    "onepassword-connector:disconnect",
    "onepassword-connector:host-status",
    "onepassword-connector:host-connect-with-token",
    "onepassword-connector:host-disconnect",
    "github-connector:status",
    "github-connector:connect",
    "github-connector:cancel",
    "github-connector:disconnect",
    "github-connector:repositories",
    "github-connector:open-verification",
    "github-connector:open-install",
    "github-connector:host-status",
    "github-connector:host-connect",
    "github-connector:host-cancel",
    "github-connector:host-disconnect",
    "github-connector:host-repositories",
    "github-connector:host-open-verification",
    "github-connector:host-open-install",
];

/// The main-only methods for a person on another computer (`connectors-v1`, `onepassword-connector-v1`).
pub const FOR_ANOTHER_COMPUTER: [&str; 5] = {
    let [status, connect, cancel, disconnect] = crate::github::ipc::FOR_ANOTHER_COMPUTER;
    [status, connect, cancel, disconnect, crate::onepassword::ipc::STATUS_FOR_ANOTHER_COMPUTER]
};

pub const RENDERER_EVENTS: &[&str] = &["vault:changed", "bitwarden-connector:changed", "password-managers:changed", "onepassword-connector:changed", "github-connector:changed"];

pub fn scoped_target(params: &Value) -> Result<(String, Value), ConnError> {
    if !params.is_object() {
        return Err(ConnError::new("Invalid agent request."));
    }
    let server = match params.get("serverId").and_then(Value::as_str) {
        Some(id) if !codebot_catalog::skills::js_trim(id).is_empty() => id,
        _ => return Err(ConnError::new("serverId is required.")),
    };
    if codebot_services::js_len(server) > MAX_IDENTIFIER {
        return Err(ConnError::new("serverId is too long."));
    }
    Ok((server.to_owned(), params.get("payload").cloned().unwrap_or(Value::Null)))
}

pub fn on_routed<L, LF, R, RF>(registry: &mut Registry, connectors: &Arc<Connectors>, method: &str, local: L, remote: R)
where
    L: Fn(Arc<Connectors>, Value) -> LF + Send + Sync + 'static,
    LF: Future<Output = Result<Value, ConnError>> + Send + 'static,
    R: Fn(Arc<Connectors>, String, Value) -> RF + Send + Sync + 'static,
    RF: Future<Output = Result<Value, ConnError>> + Send + 'static,
{
    let (local, remote) = (Arc::new(local), Arc::new(remote));
    on(registry, connectors, method, move |connectors, params| {
        let (local, remote) = (Arc::clone(&local), Arc::clone(&remote));
        async move {
            let (server, payload) = scoped_target(&params)?;
            if server == LOCAL_SERVER_ID { local(connectors, payload).await } else { remote(connectors, server, payload).await }
        }
    });
}

pub fn scoped_payload(params: &Value) -> Result<Value, ConnError> {
    if !params.is_object() {
        return Err(ConnError::new("Invalid agent request."));
    }
    let server = match params.get("serverId").and_then(Value::as_str) {
        Some(id) if !codebot_catalog::skills::js_trim(id).is_empty() => id,
        _ => return Err(ConnError::new("serverId is required.")),
    };
    if codebot_services::js_len(server) > MAX_IDENTIFIER {
        return Err(ConnError::new("serverId is too long."));
    }
    if server != LOCAL_SERVER_ID {
        return Err(ConnError::new("Remote server not found."));
    }
    Ok(params.get("payload").cloned().unwrap_or(Value::Null))
}

pub fn string_payload(value: &Value, field: &str, limit: usize) -> Result<String, ConnError> {
    match value.as_str() {
        Some(text) if !codebot_catalog::skills::js_trim(text).is_empty() => {
            if codebot_services::js_len(text) > limit {
                Err(ConnError::new(format!("{field} is too long.")))
            } else {
                Ok(text.to_owned())
            }
        }
        _ => Err(ConnError::new(format!("{field} is required."))),
    }
}

pub fn on<F, Fut>(registry: &mut Registry, connectors: &Arc<Connectors>, method: &str, handler: F)
where
    F: Fn(Arc<Connectors>, Value) -> Fut + Send + Sync + 'static,
    Fut: Future<Output = Result<Value, ConnError>> + Send + 'static,
{
    let connectors = Arc::clone(connectors);
    let handler = Arc::new(handler);
    registry.register(method, move |call: Call| {
        connectors.events().remember(&call);
        let (handler, connectors) = (Arc::clone(&handler), Arc::clone(&connectors));
        let events = Arc::clone(connectors.events());
        async move {
            connectors.start().await;
            let outcome = handler(connectors, call.params).await;
            events.flush().await;
            outcome.map_err(|error| error.rpc())
        }
    });
}

pub fn on_scoped<F, Fut>(registry: &mut Registry, connectors: &Arc<Connectors>, method: &str, handler: F)
where
    F: Fn(Arc<Connectors>, Value) -> Fut + Send + Sync + 'static,
    Fut: Future<Output = Result<Value, ConnError>> + Send + 'static,
{
    let handler = Arc::new(handler);
    on(registry, connectors, method, move |connectors, params| {
        let handler = Arc::clone(&handler);
        async move {
            let payload = scoped_payload(&params)?;
            handler(connectors, payload).await
        }
    });
}

pub fn register(registry: &mut Registry, connectors: &Arc<Connectors>) {
    crate::vault::ipc::register(registry, connectors);
    crate::bitwarden::register(registry, connectors);
    crate::password_managers::register(registry, connectors);
    crate::onepassword::ipc::register(registry, connectors);
    crate::github::ipc::register(registry, connectors);
}
