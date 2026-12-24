use super::flow::GitHubError;
use crate::Connectors;
use crate::error::ConnError;
use crate::ipc::{on, on_routed};
use codebot_bridge::server::Registry;
use serde_json::{Map, Value, json};
use std::sync::Arc;

pub const CONNECTORS_CAPABILITY: &str = "connectors-v1";
pub const STATUS_ROUTE: &str = "/v1/admin/connectors/github/status";
pub const CONNECT_ROUTE: &str = "/v1/admin/connectors/github/connect";
pub const CANCEL_ROUTE: &str = "/v1/admin/connectors/github/cancel";
pub const DISCONNECT_ROUTE: &str = "/v1/admin/connectors/github/disconnect";
pub const REPOSITORIES_ROUTE: &str = "/v1/admin/connectors/github/repositories";
const STATES: [&str; 4] = ["disconnected", "pending", "connected", "expired"];
const STATUS_KEYS: [&str; 7] = ["available", "state", "login", "avatarUrl", "userCode", "verificationUri", "error"];

/// The main-only methods for a person on another computer: the answer has the addresses of the pages, and no page opens
/// on this computer.
pub const FOR_ANOTHER_COMPUTER: [&str; 4] =
    ["github-connector:app.status", "github-connector:app.connect", "github-connector:app.cancel", "github-connector:app.disconnect"];

fn failure(error: GitHubError) -> ConnError {
    ConnError::new(error.message())
}

fn nullable_string(value: Option<&Value>) -> Option<Value> {
    match value {
        Some(Value::Null) => Some(Value::Null),
        Some(Value::String(text)) => Some(json!(text)),
        _ => None,
    }
}

fn parse_status(value: &Value) -> Option<Map<String, Value>> {
    let map = value.as_object()?;
    let available = map.get("available")?.as_bool()?;
    let state = map.get("state")?.as_str().filter(|state| STATES.contains(state))?;
    let mut status = Map::new();
    status.insert("available".into(), json!(available));
    status.insert("state".into(), json!(state));
    for key in &STATUS_KEYS[2..] {
        status.insert((*key).into(), nullable_string(map.get(*key))?);
    }
    Some(status)
}

pub fn decode_host_status(value: &Value) -> Result<Value, String> {
    let invalid = || "Invalid GitHub connector response.".to_owned();
    let mut status = parse_status(value).ok_or_else(invalid)?;
    let map = value.as_object().ok_or_else(invalid)?;
    status.insert("installUrl".into(), nullable_string(map.get("installUrl")).ok_or_else(invalid)?);
    status.insert("revokeUrl".into(), nullable_string(map.get("revokeUrl")).ok_or_else(invalid)?);
    Ok(Value::Object(status))
}

pub fn decode_host_repositories(value: &Value) -> Result<Value, String> {
    let invalid = || "Invalid GitHub connector response.".to_owned();
    let map = value.as_object().ok_or_else(invalid)?;
    let list = map.get("repositories").and_then(Value::as_array).ok_or_else(invalid)?;
    let total = map.get("total").filter(|total| total.is_number()).ok_or_else(invalid)?;
    let repositories = list
        .iter()
        .map(|item| {
            let item = item.as_object()?;
            Some(json!({ "fullName": item.get("fullName")?.as_str()?, "private": item.get("private")?.as_bool()? }))
        })
        .collect::<Option<Vec<_>>>()
        .ok_or_else(invalid)?;
    Ok(json!({ "repositories": repositories, "total": total }))
}

pub fn without_pages(status: &Value) -> Value {
    let mut out = Map::new();
    for key in STATUS_KEYS {
        out.insert(key.into(), status.get(key).cloned().unwrap_or(Value::Null));
    }
    Value::Object(out)
}

pub fn github_page(address: Option<&str>) -> Option<String> {
    let url = url::Url::parse(address?).ok()?;
    (url.scheme() == "https" && url.host_str() == Some("github.com") && url.port().is_none()).then(|| url.to_string())
}

async fn host_status(connectors: &Connectors, server_id: &str, path: &'static str) -> Result<Value, ConnError> {
    crate::remote::post(connectors, server_id, CONNECTORS_CAPABILITY, path, json!({}), decode_host_status).await
}

async fn open(connectors: &Connectors, address: Option<&str>) -> Result<(), ConnError> {
    match github_page(address) {
        Some(page) => connectors.effects().open_link(page).await,
        None => Ok(()),
    }
}

fn open_later(connectors: &Arc<Connectors>, address: Option<String>) {
    let connectors = Arc::clone(connectors);
    tokio::spawn(async move {
        let _ = open(&connectors, address.as_deref()).await;
    });
}

pub fn register(registry: &mut Registry, connectors: &Arc<Connectors>) {
    on(registry, connectors, "github-connector:status", |connectors, _| async move { Ok(connectors.github().status()) });
    on(registry, connectors, "github-connector:connect", |connectors, _| async move { connectors.github().connect(true).await.map_err(failure) });
    on(registry, connectors, "github-connector:cancel", |connectors, _| async move { Ok(connectors.github().cancel()) });
    on(registry, connectors, "github-connector:disconnect", |connectors, _| async move { connectors.github().disconnect(true).await.map_err(failure) });
    on(registry, connectors, "github-connector:repositories", |connectors, _| async move { connectors.github().repositories().await.map_err(failure) });
    on(registry, connectors, "github-connector:open-verification", |connectors, _| async move {
        connectors.github().open_verification().await;
        Ok(Value::Null)
    });
    on(registry, connectors, "github-connector:open-install", |connectors, _| async move {
        connectors.github().open_install().await;
        Ok(Value::Null)
    });
    let [status, connect, cancel, disconnect] = FOR_ANOTHER_COMPUTER;
    on(registry, connectors, status, |connectors, _| async move { Ok(connectors.github().host_status()) });
    on(registry, connectors, connect, |connectors, _| async move {
        connectors.github().connect(false).await.map_err(failure)?;
        Ok(connectors.github().host_status())
    });
    on(registry, connectors, cancel, |connectors, _| async move {
        connectors.github().cancel();
        Ok(connectors.github().host_status())
    });
    on(registry, connectors, disconnect, |connectors, _| async move {
        connectors.github().disconnect(false).await.map_err(failure)?;
        Ok(connectors.github().host_status())
    });
    on_routed(
        registry,
        connectors,
        "github-connector:host-status",
        |connectors, _| async move { Ok(connectors.github().status()) },
        |connectors, server, _| async move { Ok(without_pages(&host_status(&connectors, &server, STATUS_ROUTE).await?)) },
    );
    on_routed(
        registry,
        connectors,
        "github-connector:host-connect",
        |connectors, _| async move { connectors.github().connect(true).await.map_err(failure) },
        |connectors, server, _| async move {
            let status = host_status(&connectors, &server, CONNECT_ROUTE).await?;
            if status["state"] == "pending" {
                open_later(&connectors, status["verificationUri"].as_str().map(str::to_owned));
            }
            Ok(without_pages(&status))
        },
    );
    on_routed(
        registry,
        connectors,
        "github-connector:host-cancel",
        |connectors, _| async move { Ok(connectors.github().cancel()) },
        |connectors, server, _| async move { Ok(without_pages(&host_status(&connectors, &server, CANCEL_ROUTE).await?)) },
    );
    on_routed(
        registry,
        connectors,
        "github-connector:host-disconnect",
        |connectors, _| async move { connectors.github().disconnect(true).await.map_err(failure) },
        |connectors, server, _| async move {
            let before = host_status(&connectors, &server, STATUS_ROUTE).await?;
            let status = host_status(&connectors, &server, DISCONNECT_ROUTE).await?;
            if before["state"] == "connected" || before["state"] == "expired" {
                open_later(&connectors, status["revokeUrl"].as_str().map(str::to_owned));
            }
            Ok(without_pages(&status))
        },
    );
    on_routed(
        registry,
        connectors,
        "github-connector:host-repositories",
        |connectors, _| async move { connectors.github().repositories().await.map_err(failure) },
        |connectors, server, _| async move {
            crate::remote::post(&connectors, &server, CONNECTORS_CAPABILITY, REPOSITORIES_ROUTE, json!({}), decode_host_repositories).await
        },
    );
    on_routed(
        registry,
        connectors,
        "github-connector:host-open-verification",
        |connectors, _| async move {
            connectors.github().open_verification().await;
            Ok(Value::Null)
        },
        |connectors, server, _| async move {
            let status = host_status(&connectors, &server, STATUS_ROUTE).await?;
            open(&connectors, status["verificationUri"].as_str()).await?;
            Ok(Value::Null)
        },
    );
    on_routed(
        registry,
        connectors,
        "github-connector:host-open-install",
        |connectors, _| async move {
            connectors.github().open_install().await;
            Ok(Value::Null)
        },
        |connectors, server, _| async move {
            let status = host_status(&connectors, &server, STATUS_ROUTE).await?;
            open(&connectors, status["installUrl"].as_str()).await?;
            Ok(Value::Null)
        },
    );
}
