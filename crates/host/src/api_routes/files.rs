//! The folder of an agent workspace (`route-workspace-directory.ts`, `workspace-directory-v1`), a file of it and the small
//! copy of a picture (`route-files.ts`, `GET /v1/workspace-files` and `attachment-preview-v1`). Owners and admins only: the app of another member shows the
//! picture itself, as before.
use std::sync::Arc;

use codebot_team::error::HttpError;
use codebot_team::host::{path_identifier, string_field};
use codebot_team::server::HttpResponse;
use serde_json::{Value, json};

use super::agent_view::{AgentView, require_admin};
use super::agents::{ATTACHMENT_BYTES_LIMIT, TeamAgentApi, file_headers, require_listed};
use super::app_calls::TeamAppCalls;
use super::{RouteAnswer, RouteRequest, ServiceFailure};
use crate::texts::{Param, text, text_with};

pub const WORKSPACE_DIRECTORY_CAPABILITY: &str = "workspace-directory-v1";
pub const ATTACHMENT_PREVIEW_CAPABILITY: &str = "attachment-preview-v1";
pub const LIST_WORKSPACE_DIRECTORY: &str = "agent:list-workspace-directory";
/// `INPUT_LIMITS.path`.
const PATH_LIMIT: usize = 4_096;

/// A path that does not exist, or that this host does not show: one text, without the place of the folder on the disk.
fn no_path(path: &str) -> HttpError {
    HttpError::new(404, text_with("error.backend.workspacePathMissingForMember", &[("path", Param::from(path))]))
}

/// `routeWorkspaceDirectory`: the service refuses a path outside the workspace and the folders of the agent.
pub async fn route_workspace_directory(
    request: &RouteRequest<'_>,
    app: Option<&Arc<dyn TeamAppCalls>>,
    view: &AgentView,
) -> Result<Option<RouteAnswer>, HttpError> {
    if request.method != "POST" || request.path != "/v1/workspace-directory" {
        return Ok(None);
    }
    let Some(app) = app.filter(|app| app.has(LIST_WORKSPACE_DIRECTORY) && request.has(WORKSPACE_DIRECTORY_CAPABILITY)) else {
        return Err(HttpError::new(400, text("error.team.workspaceDirectoryUnsupported")));
    };
    require_admin(request)?;
    let body = request.body()?;
    let agent_id = string_field(&body, "agentId", false, 128)?;
    let path = string_field(&body, "path", false, PATH_LIMIT)?;
    if view.hidden.contains(&agent_id) {
        return Err(HttpError::new(404, text("error.team.agentNotFound")));
    }
    require_listed(view, &agent_id)?;
    let refused = |failure| match failure {
        ServiceFailure::Failed(message) if message == text("error.backend.workspacePathNotDirectory") => {
            HttpError::new(400, message)
        }
        ServiceFailure::Failed(_) => no_path(&path),
        other => other.into_http(),
    };
    let input = json!({ "agentId": agent_id, "path": path });
    let directory = app.call(LIST_WORKSPACE_DIRECTORY, input).await.map_err(refused)?;
    Ok(Some(RouteAnswer::Json(200, directory)))
}

/// The bytes of a file up to the limit of the file routes; `None` when it is larger.
async fn read_file(path: &std::path::Path) -> std::io::Result<Option<Vec<u8>>> {
    use tokio::io::AsyncReadExt;
    let mut bytes = Vec::new();
    let file = tokio::fs::File::open(path).await?;
    file.take(ATTACHMENT_BYTES_LIMIT as u64 + 1).read_to_end(&mut bytes).await?;
    Ok((bytes.len() <= ATTACHMENT_BYTES_LIMIT).then_some(bytes))
}

/// `GET /v1/workspace-files?botId=&path=&exact=1`: a file in the folders of an agent, as bytes that a browser saves and
/// does not run.
pub async fn route_workspace_file(
    request: &RouteRequest<'_>,
    app: Option<&Arc<dyn TeamAppCalls>>,
    view: &AgentView,
) -> Result<Option<RouteAnswer>, HttpError> {
    let Some(app) = app.filter(|_| request.method == "GET" && request.path == "/v1/workspace-files") else {
        return Ok(None);
    };
    require_admin(request)?;
    let agent_id = query(request, "botId", 128).ok_or_else(|| HttpError::new(400, "A valid agent id is required."))?;
    let path = query(request, "path", PATH_LIMIT)
        .ok_or_else(|| HttpError::new(400, "A valid workspace file path is required."))?;
    require_listed(view, agent_id)?;
    let exact = query(request, "exact", 1) == Some("1");
    let file = app.workspace_file(agent_id, path, exact).await.map_err(|failure| refused_file(failure, path))?;
    file_answer(&file, path, text("error.team.workspaceFileTooLarge")).await.map(Some)
}

pub async fn route_shared_file(
    request: &RouteRequest<'_>,
    app: Option<&Arc<dyn TeamAppCalls>>,
) -> Result<Option<RouteAnswer>, HttpError> {
    let Some(app) = app.filter(|_| request.method == "GET" && request.path == "/v1/shared-files") else {
        return Ok(None);
    };
    require_admin(request)?;
    let path = query(request, "path", PATH_LIMIT)
        .ok_or_else(|| HttpError::new(400, "A valid shared file path is required."))?;
    let file = app.shared_file(path).await.map_err(|failure| refused_file(failure, path))?;
    file_answer(&file, path, text("error.team.sharedFileTooLarge")).await.map(Some)
}

fn query<'a>(request: &'a RouteRequest<'_>, name: &str, limit: usize) -> Option<&'a str> {
    let value = request.query.iter().find(|(key, _)| key == name).map(|(_, value)| value.as_str());
    value.filter(|value| !value.is_empty() && value.encode_utf16().count() <= limit)
}

fn refused_file(failure: ServiceFailure, path: &str) -> HttpError {
    match failure {
        ServiceFailure::Conflict(message) | ServiceFailure::Input(message) => HttpError::new(400, message),
        ServiceFailure::Failed(_) => no_path(path),
    }
}

async fn file_answer(file: &std::path::Path, path: &str, too_large: String) -> Result<RouteAnswer, HttpError> {
    let Some(bytes) = read_file(file).await.map_err(|_| no_path(path))? else {
        return Err(HttpError::new(413, too_large));
    };
    let name = file.file_name().map(|name| name.to_string_lossy().into_owned()).unwrap_or_default();
    let headers = file_headers("application/octet-stream", bytes.len(), &name);
    Ok(RouteAnswer::Raw(HttpResponse { status: 200, headers, body: bytes, accept: None }))
}

/// `GET /v1/attachments/<id>/preview`.
pub async fn route_attachment_preview(
    request: &RouteRequest<'_>,
    agents: Option<&Arc<dyn TeamAgentApi>>,
) -> Result<Option<RouteAnswer>, HttpError> {
    let id = request.path.strip_prefix("/v1/attachments/").and_then(|rest| rest.strip_suffix("/preview"));
    let (Some(id), Some(agents), "GET") = (id.filter(|id| !id.is_empty() && !id.contains('/')), agents, request.method) else {
        return Ok(None);
    };
    require_admin(request)?;
    let id = path_identifier(id, "attachmentId")?;
    super::agents::require_chat_attachment(request, agents, &id).await?;
    let Some(attachment) = agents.resolve_attachment(id).await.map_err(ServiceFailure::into_http)? else {
        return Err(HttpError::new(404, text("error.team.attachmentNotFound")));
    };
    preview_answer(agents, &attachment).await.map(Some)
}

pub(crate) async fn preview_answer(agents: &Arc<dyn TeamAgentApi>, attachment: &Value) -> Result<RouteAnswer, HttpError> {
    let field = |name: &str| attachment.get(name).and_then(Value::as_str).unwrap_or_default().to_string();
    let mime_type = field("mimeType");
    if !mime_type.starts_with("image/") {
        return Err(HttpError::new(415, "The attachment is not an image."));
    }
    let Some((bytes, mime_type)) = agents.preview_image(field("path"), mime_type).await else {
        return Err(HttpError::new(415, "The attachment has no preview."));
    };
    let headers = vec![
        ("content-type".to_string(), mime_type),
        ("content-length".to_string(), bytes.len().to_string()),
        ("content-disposition".to_string(), "attachment".to_string()),
        ("x-content-type-options".to_string(), "nosniff".to_string()),
    ];
    Ok(RouteAnswer::Raw(HttpResponse { status: 200, headers, body: bytes, accept: None }))
}
