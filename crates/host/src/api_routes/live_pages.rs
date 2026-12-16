//! The Live Pages routes for the phone (`live-pages-v1`). The host reads the pages with its own Cloud Sync account, so
//! the phone needs no Cloud Sync sign-in. The routes only read; the folders are read-only on the phone.
use std::sync::Arc;

use codebot_team::error::HttpError;
use serde_json::Value;

use super::agent_view::require_admin;
use super::{RouteAnswer, RouteRequest, ServiceFailure};
use crate::ports::BoxFuture;

pub const CAPABILITY: &str = "live-pages-v1";

/// The Live Pages of the host's Cloud Sync account.
pub trait TeamLivePages: Send + Sync {
    /// `live-pages:list`: `{ pages, complete }`.
    fn list(&self) -> BoxFuture<'_, Result<Value, ServiceFailure>>;
    /// `live-pages:folders`: `{ text, etag }`, the folders file as the desktop saves it.
    fn folders(&self) -> BoxFuture<'_, Result<Value, ServiceFailure>>;
    /// `live-pages:preview`: the preview of a page (`kind` is `image`, `text`, `none` or `unavailable`).
    fn preview<'a>(&'a self, input: Value) -> BoxFuture<'a, Result<Value, ServiceFailure>>;
    /// `{ kind: "app" | "doc", html }` of the page at `path`.
    fn page<'a>(&'a self, path: &'a str) -> BoxFuture<'a, Result<Value, ServiceFailure>>;
}

fn unsupported() -> HttpError {
    HttpError::new(400, "This computer does not serve Live Pages.".to_string())
}

fn failure(failure: ServiceFailure) -> HttpError {
    match failure {
        ServiceFailure::Input(message) | ServiceFailure::Conflict(message) => HttpError::new(400, message),
        other => other.into_http_unhandled(),
    }
}

pub async fn route_live_pages(
    request: &RouteRequest<'_>,
    port: Option<&Arc<dyn TeamLivePages>>,
) -> Result<Option<RouteAnswer>, HttpError> {
    if request.method != "POST" || !request.path.starts_with("/v1/live-pages/") {
        return Ok(None);
    }
    let op = &request.path["/v1/live-pages/".len()..];
    if !matches!(op, "list" | "folders" | "preview" | "page") {
        return Ok(None);
    }
    let Some(port) = port.filter(|_| request.has(CAPABILITY)) else { return Err(unsupported()) };
    require_admin(request)?;
    let answer = match op {
        "list" => port.list().await,
        "folders" => port.folders().await,
        _ => {
            let body = Value::Object(request.body()?);
            if op == "preview" {
                port.preview(body).await
            } else {
                match body.get("path").and_then(Value::as_str).filter(|path| !path.is_empty() && path.len() <= 4096) {
                    Some(path) => port.page(path).await,
                    None => Err(ServiceFailure::Input("path is required.".to_string())),
                }
            }
        }
    }
    .map_err(failure)?;
    Ok(Some(RouteAnswer::Json(200, answer)))
}
