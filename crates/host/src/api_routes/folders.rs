//! The folder routes of `route-agent-folders.ts` (`agent-folders-v1`), `route-channel-folders.ts`
//! (`channel-folders-v1`) and `route-library-folders.ts` (`library-folders-v1`).
//!
//! - Agent and channel folders: owners and admins only; the agent must be visible and listed, the channel must exist.
//! - Library folders: each member sees the folders of the agents they can see and the files of the workflows they see,
//!   and changes only folders and files of agents where they have `chat`.
use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use codebot_team::error::HttpError;
use serde_json::{Map, Value};

use super::agent_view::{AgentView, require_admin};
use super::{RouteAnswer, RouteRequest, ServiceFailure};
use crate::ports::BoxFuture;
use crate::texts::text;

/// `AGENT_FOLDERS_CAPABILITY`.
pub const AGENT_FOLDERS_CAPABILITY: &str = "agent-folders-v1";
/// `AGENT_FOLDER_CREATE_CAPABILITY`: an owner or admin makes an empty folder in the folder browser.
pub const AGENT_FOLDER_CREATE_CAPABILITY: &str = "agent-folder-create-v1";
/// `CHANNEL_FOLDERS_CAPABILITY`.
pub const CHANNEL_FOLDERS_CAPABILITY: &str = "channel-folders-v1";
/// `LIBRARY_FOLDERS_CAPABILITY`.
pub const LIBRARY_FOLDERS_CAPABILITY: &str = "library-folders-v1";

/// The operation of a folder route.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FolderOp {
    Read,
    Add,
    Remove,
    Exclude,
    Include,
    Browse,
    Create,
}

/// `admin.folders` and `admin.channelFolders`: the body is checked by the port (`parse...Input`, a refusal is
/// [`ServiceFailure::Input`]); `Ok(None)` is a folder that the host cannot browse.
pub trait TeamFolders: Send + Sync {
    fn agent_folders<'a>(&'a self, op: FolderOp, body: Value) -> BoxFuture<'a, Result<Option<Value>, ServiceFailure>>;
    fn channel_folders<'a>(&'a self, op: FolderOp, body: Value) -> BoxFuture<'a, Result<Option<Value>, ServiceFailure>>;
    /// `hasChannel(channelId)`.
    fn has_channel<'a>(&'a self, channel_id: &'a str) -> BoxFuture<'a, bool>;
}

/// `LibraryFolderActionAgents`.
pub struct LibraryActionAgents {
    pub agent_ids: HashSet<String>,
    pub orphan_file: bool,
    /// The files without an agent, with the workflow that made each one.
    pub agentless_files: Vec<(String, Option<String>)>,
}

/// The check of an action before it is saved.
pub type LibraryAuthorize<'a> = Box<dyn FnOnce(&LibraryActionAgents) -> Result<(), HttpError> + Send + 'a>;

/// A failed Library change.
pub enum LibraryFailure {
    /// The check refused the action.
    Denied(HttpError),
    /// `LibraryFolderChangeRefused`: `not_found` for an unknown agent, folder or file.
    Refused { not_found: bool, message: String },
    Failed(ServiceFailure),
}

/// `options.libraryFolders`.
pub trait TeamLibraryFolders: Send + Sync {
    /// `snapshot()`.
    fn snapshot(&self) -> Result<Value, ServiceFailure>;
    /// `workflowFiles()`: the workflow id of each file that a workflow made.
    fn workflow_files(&self) -> BoxFuture<'_, Result<HashMap<String, String>, ServiceFailure>>;
    /// `change(parseLibraryFolderAction(body), authorize)`: the new snapshot.
    fn change<'a>(&'a self, body: Value, authorize: LibraryAuthorize<'a>) -> BoxFuture<'a, Result<Value, LibraryFailure>>;
}

fn agent_op(path: &str) -> Option<FolderOp> {
    Some(match path {
        "/v1/admin/agents/folders" => FolderOp::Read,
        "/v1/admin/agents/folders/add" => FolderOp::Add,
        "/v1/admin/agents/folders/remove" => FolderOp::Remove,
        "/v1/admin/agents/folders/exclude" => FolderOp::Exclude,
        "/v1/admin/agents/folders/include" => FolderOp::Include,
        "/v1/admin/agents/folders/browse" => FolderOp::Browse,
        "/v1/admin/agents/folders/create" => FolderOp::Create,
        _ => return None,
    })
}

fn channel_op(path: &str) -> Option<FolderOp> {
    Some(match path {
        "/v1/admin/channels/folders" => FolderOp::Read,
        "/v1/admin/channels/folders/add" => FolderOp::Add,
        "/v1/admin/channels/folders/remove" => FolderOp::Remove,
        "/v1/admin/channels/folders/browse" => FolderOp::Browse,
        _ => return None,
    })
}

fn agent_missing() -> HttpError {
    HttpError::new(404, text("error.team.agentNotFound"))
}

fn folder_answer(answer: Option<Value>) -> Result<Option<RouteAnswer>, HttpError> {
    match answer {
        Some(value) => Ok(Some(RouteAnswer::Json(200, value))),
        None => Err(HttpError::new(404, text("error.team.folderUnavailable"))),
    }
}

/// `routeAgentFolders`.
pub async fn route_agent_folders(
    request: &RouteRequest<'_>,
    folders: Option<&Arc<dyn TeamFolders>>,
    view: &AgentView,
) -> Result<Option<RouteAnswer>, HttpError> {
    if request.method != "POST" {
        return Ok(None);
    }
    let Some(op) = agent_op(request.path) else { return Ok(None) };
    let Some(folders) = folders.filter(|_| request.has(AGENT_FOLDERS_CAPABILITY)) else {
        return Err(HttpError::new(400, text("error.team.agentFoldersUnsupported")));
    };
    if op == FolderOp::Create && !request.has(AGENT_FOLDER_CREATE_CAPABILITY) {
        return Err(HttpError::new(400, text("error.team.folderCreateUnsupported")));
    }
    require_admin(request)?;
    let body = request.body()?;
    let agent_id = body.get("agentId").and_then(Value::as_str).unwrap_or_default().to_string();
    if view.hidden.contains(&agent_id) || !view.listed.contains(&agent_id) {
        return Err(agent_missing());
    }
    let answer = folders.agent_folders(op, Value::Object(body)).await.map_err(|failure| match failure {
        ServiceFailure::Input(message) => HttpError::new(400, message),
        other => other.into_http_unhandled(),
    })?;
    folder_answer(answer)
}

/// `routeChannelFolders`.
pub async fn route_channel_folders(
    request: &RouteRequest<'_>,
    folders: Option<&Arc<dyn TeamFolders>>,
) -> Result<Option<RouteAnswer>, HttpError> {
    if request.method != "POST" {
        return Ok(None);
    }
    let Some(op) = channel_op(request.path) else { return Ok(None) };
    let Some(folders) = folders.filter(|_| request.has(CHANNEL_FOLDERS_CAPABILITY)) else {
        return Err(HttpError::new(400, text("error.team.channelFoldersUnsupported")));
    };
    require_admin(request)?;
    let body = request.body()?;
    let channel_id = body.get("channelId").and_then(Value::as_str).unwrap_or_default().to_string();
    if !folders.has_channel(&channel_id).await {
        return Err(HttpError::new(404, text("error.backend.channelNotFound")));
    }
    let answer = folders.channel_folders(op, Value::Object(body)).await.map_err(|failure| match failure {
        ServiceFailure::Input(message) => HttpError::new(400, message),
        other => other.into_http_unhandled(),
    })?;
    folder_answer(answer)
}

fn folder_agent(folder: &Value) -> &str {
    folder.get("agentId").and_then(Value::as_str).unwrap_or_default()
}

/// `visibleLibraryFolders(snapshot, hiddenAgentIds, livingAgentIds)`.
fn visible_folders(mut snapshot: Value, view: &AgentView) -> Value {
    let admin = view.admin;
    if view.hidden.is_empty() && admin {
        return snapshot;
    }
    let visible = |agent_id: &str| !view.hidden.contains(agent_id) && (admin || view.listed.contains(agent_id));
    let folders: Vec<Value> =
        snapshot.get("folders").and_then(Value::as_array).into_iter().flatten().filter(|folder| visible(folder_agent(folder))).cloned().collect();
    let shown: HashSet<&str> = folders.iter().filter_map(|folder| folder.get("id").and_then(Value::as_str)).collect();
    let placement: Map<String, Value> = snapshot
        .get("placement")
        .and_then(Value::as_object)
        .into_iter()
        .flatten()
        .filter(|(_, folder)| folder.as_str().is_some_and(|id| shown.contains(id)))
        .map(|(file, folder)| (file.clone(), folder.clone()))
        .collect();
    snapshot["folders"] = Value::Array(folders);
    snapshot["placement"] = Value::Object(placement);
    snapshot
}

/// `withoutHiddenWorkflowFiles(snapshot, workflowFiles, workflowIds)`.
fn without_hidden_workflow_files(mut snapshot: Value, workflow_files: &HashMap<String, String>, shown: &HashSet<String>) -> Value {
    if let Some(placement) = snapshot.get_mut("placement").and_then(Value::as_object_mut) {
        placement.retain(|file, _| workflow_files.get(file).is_none_or(|workflow| shown.contains(workflow)));
    }
    snapshot
}

/// `routeLibraryFolders`; `shown_workflows` gives the workflows the member sees (`visibleWorkflowIds`).
pub async fn route_library_folders(
    request: &RouteRequest<'_>,
    library: Option<&Arc<dyn TeamLibraryFolders>>,
    view: &AgentView,
    shown_workflows: impl AsyncFnOnce() -> Result<HashSet<String>, HttpError>,
) -> Result<Option<RouteAnswer>, HttpError> {
    if request.method != "POST" || (request.path != "/v1/library-folders" && request.path != "/v1/library-folders/actions") {
        return Ok(None);
    }
    let Some(library) = library.filter(|_| request.has(LIBRARY_FOLDERS_CAPABILITY)) else {
        return Err(HttpError::new(400, text("error.team.libraryFoldersUnsupported")));
    };
    let body = request.body()?;
    let mut shown_workflows = Some(shown_workflows);
    let mut shown: Option<HashSet<String>> = None;
    let carries_files = match body.get("type").and_then(Value::as_str) {
        Some("place" | "restore") => true,
        Some("create") => body.get("fileIds").is_some_and(|ids| !ids.is_null()),
        _ => false,
    };
    if request.path != "/v1/library-folders" && carries_files
        && let Some(read) = shown_workflows.take()
    {
        shown = Some(read().await?);
    }
    let snapshot = if request.path == "/v1/library-folders" {
        library.snapshot().map_err(ServiceFailure::into_http_unhandled)?
    } else {
        let visible_workflows = shown.clone().unwrap_or_default();
        let authorize: LibraryAuthorize<'_> = Box::new(move |agents: &LibraryActionAgents| {
            if agents.agent_ids.iter().any(|id| view.hidden.contains(id)) {
                return Err(agent_missing());
            }
            if agents.orphan_file
                || agents.agentless_files.iter().any(|(_, workflow)| workflow.as_ref().is_some_and(|id| !visible_workflows.contains(id)))
            {
                return Err(HttpError::new(404, text("error.backend.fileGone")));
            }
            for agent_id in &agents.agent_ids {
                view.require_level(agent_id, "chat")?;
            }
            Ok(())
        });
        library.change(Value::Object(body), authorize).await.map_err(|failure| match failure {
            LibraryFailure::Denied(error) => error,
            LibraryFailure::Refused { not_found, message } => HttpError::new(if not_found { 404 } else { 400 }, message),
            LibraryFailure::Failed(ServiceFailure::Input(message)) => HttpError::new(400, message),
            LibraryFailure::Failed(other) => other.into_http_unhandled(),
        })?
    };
    let folders = visible_folders(snapshot, view);
    if folders.get("placement").and_then(Value::as_object).is_none_or(Map::is_empty) {
        return Ok(Some(RouteAnswer::Json(200, folders)));
    }
    let workflow_files = library.workflow_files().await.map_err(ServiceFailure::into_http_unhandled)?;
    let placed_by_workflow = folders
        .get("placement")
        .and_then(Value::as_object)
        .is_some_and(|placement| placement.keys().any(|file| workflow_files.contains_key(file)));
    if !placed_by_workflow {
        return Ok(Some(RouteAnswer::Json(200, folders)));
    }
    let shown = match (shown, shown_workflows.take()) {
        (Some(shown), _) => shown,
        (None, Some(read)) => read().await?,
        (None, None) => HashSet::new(),
    };
    Ok(Some(RouteAnswer::Json(200, without_hidden_workflow_files(folders, &workflow_files, &shown))))
}
