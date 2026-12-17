//! The project and explorer routes of `route-projects.ts` and `route-explorer.ts` (`projects-v1`, `explorer-v1`):
//! each runs the app's `projects:*` or `explorer:*` channel for the local server.
//!
//! Owners and admins use every project. A member uses only the projects that they created, and only with folders inside
//! their own folder below the member projects folder (`<shared root>/../Member projects/<member id>`), with the Strict
//! or Normal folder lock. A member opens only the file trees of the agents of their own projects.
use std::collections::HashSet;
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;

use codebot_team::auth::can_administer_server;
use codebot_team::error::HttpError;
use serde_json::{Map, Value, json};

use super::agents::member_sender;
use super::app_calls::{EventTarget, TeamAppCalls, TeamEvents};
use super::{RouteAnswer, RouteRequest, RouteServices, ServiceFailure};
use crate::texts::text;

/// `PROJECTS_V1_CAPABILITY`.
pub const PROJECTS_CAPABILITY: &str = "projects-v1";
/// `PROJECT_AGENT_PLACEMENT_CAPABILITY`.
pub const PLACEMENT_CAPABILITY: &str = "project-agent-placement-v1";
/// `PROJECT_PROVIDER_USE_CAPABILITY`.
pub const PROVIDER_USE_CAPABILITY: &str = "project-provider-use-v1";
/// `EXPLORER_CAPABILITY`.
pub const EXPLORER_CAPABILITY: &str = "explorer-v1";

/// The capabilities of these routes.
pub const CAPABILITIES: &[&str] = &[PROJECTS_CAPABILITY, PLACEMENT_CAPABILITY, PROVIDER_USE_CAPABILITY, EXPLORER_CAPABILITY];

/// `PROJECTS_V1_ROUTES` and the app channel of each.
fn project_channel(path: &str) -> Option<&'static str> {
    Some(match path {
        "/v1/projects/list" => "projects:list",
        "/v1/projects/get" => "projects:get",
        "/v1/projects/create" => "projects:create",
        "/v1/projects/update" => "projects:update",
        "/v1/projects/provider-use" => "projects:set-provider-use",
        "/v1/projects/archive" => "projects:archive",
        "/v1/projects/restore" => "projects:restore",
        "/v1/projects/delete" => "projects:delete",
        "/v1/projects/folders/add" => "projects:add-folder",
        "/v1/projects/folders/remove" => "projects:remove-folder",
        "/v1/projects/agents/create" => "projects:create-agent",
        "/v1/projects/agents/update" => "projects:update-agent",
        "/v1/projects/agents/add" => "projects:add-agent",
        "/v1/projects/agents/workspace" => "projects:set-agent-workspace",
        "/v1/projects/agents/remove" => "projects:remove-agent",
        "/v1/projects/chats/list" => "projects:list-chats",
        "/v1/projects/chats/get" => "projects:get-chat",
        "/v1/projects/chats/search" => "projects:search-chats",
        "/v1/projects/chats/start" => "projects:start-chat",
        "/v1/projects/chats/archive" => "projects:set-chat-archived",
        "/v1/projects/chats/pin" => "projects:set-chat-pinned",
        "/v1/projects/chats/runtime" => "projects:set-chat-runtime",
        "/v1/projects/activity" => "projects:list-activity",
        _ => return None,
    })
}

/// `EXPLORER_ROUTES` and the app channel of each.
fn explorer_channel(path: &str) -> Option<&'static str> {
    Some(match path {
        "/v1/explorer/roots" => "explorer:roots",
        "/v1/explorer/list" => "explorer:list",
        "/v1/explorer/stat" => "explorer:stat",
        "/v1/explorer/read" => "explorer:read",
        "/v1/explorer/write" => "explorer:write",
        "/v1/explorer/create" => "explorer:create",
        "/v1/explorer/rename" => "explorer:rename",
        "/v1/explorer/trash" => "explorer:trash",
        "/v1/explorer/git/status" => "explorer:git-status",
        "/v1/explorer/git/log" => "explorer:git-log",
        "/v1/explorer/git/commit-files" => "explorer:git-commit-files",
        "/v1/explorer/git/diff" => "explorer:git-diff",
        _ => return None,
    })
}

/// `parse(...)` and `run(...)` of the routes: every refusal and failure is 400 with its text.
fn failed(failure: ServiceFailure) -> HttpError {
    match failure {
        ServiceFailure::Input(message) | ServiceFailure::Failed(message) | ServiceFailure::Conflict(message) => {
            HttpError::new(400, message)
        }
    }
}

fn owner_only() -> HttpError {
    HttpError::new(403, text("error.project.ownerOnly"))
}

fn member_folder_refused() -> HttpError {
    HttpError::new(403, text("error.project.memberFolder"))
}

fn str_of<'a>(value: &'a Value, field: &str) -> Option<&'a str> {
    value.get(field).and_then(Value::as_str)
}

fn agent_ids(project: &Value) -> impl Iterator<Item = &str> {
    project.get("agentIds").and_then(Value::as_array).into_iter().flatten().filter_map(Value::as_str)
}

/// `resolve(base, path)`: the absolute path with `.` and `..` resolved by name.
fn resolve(base: &Path, path: &str) -> PathBuf {
    let joined = if Path::new(path).is_absolute() { PathBuf::from(path) } else { base.join(path) };
    let mut out = PathBuf::new();
    for component in joined.components() {
        match component {
            Component::ParentDir => {
                out.pop();
            }
            Component::CurDir => {}
            other => out.push(other.as_os_str()),
        }
    }
    out
}

/// `isPathInside(parent, child)`: the child is the parent or below it.
fn inside(parent: &Path, child: &Path) -> bool {
    child.starts_with(parent)
}

/// `memberFolder(root, memberId, path)`: the real folder of `path` inside the member's own folder (made when needed).
async fn member_folder(root: &Path, member_id: &str, path: &str) -> Result<String, HttpError> {
    if member_id.is_empty() || !member_id.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-') {
        return Err(member_folder_refused());
    }
    let base = root.join(member_id);
    tokio::fs::create_dir_all(&base).await.map_err(|error| HttpError::new(400, error.to_string()))?;
    let real_base = tokio::fs::canonicalize(&base).await.map_err(|error| HttpError::new(400, error.to_string()))?;
    let target = resolve(&real_base, path);
    if !inside(&real_base, &target) {
        return Err(member_folder_refused());
    }
    if !Path::new(path).is_absolute() {
        tokio::fs::create_dir_all(&target).await.map_err(|error| HttpError::new(400, error.to_string()))?;
    }
    let real = tokio::fs::canonicalize(&target).await.unwrap_or(target);
    if !inside(&real_base, &real) {
        return Err(member_folder_refused());
    }
    Ok(real.to_string_lossy().into_owned())
}

/// `refuseOpenAccess(level)`: a member's project has the Strict or Normal lock.
fn refuse_open_access(input: &Map<String, Value>) -> Result<(), HttpError> {
    match input.get("accessLevel") {
        None => Ok(()),
        Some(Value::String(level)) if level == "strict" || level == "normal" => Ok(()),
        Some(_) => Err(HttpError::new(403, text("error.project.memberOpenAccess"))),
    }
}

struct Projects<'a> {
    app: &'a Arc<dyn TeamAppCalls>,
    member_id: &'a str,
    admin: bool,
}

impl Projects<'_> {
    async fn call(&self, channel: &str, payload: Value) -> Result<Value, HttpError> {
        self.app.call(channel, payload).await.map_err(failed)
    }

    /// `projects.list()`.
    async fn list(&self) -> Result<Vec<Value>, HttpError> {
        let projects = self.call("projects:list", Value::Null).await?.as_array().cloned().unwrap_or_default();
        remember_owners(&projects);
        Ok(projects)
    }

    /// `mine(project)`.
    fn mine(&self, project: &Value) -> bool {
        self.admin || str_of(project, "ownerId") == Some(self.member_id)
    }

    /// `own({ projectId })`.
    async fn own(&self, project_id: Option<&str>) -> Result<(), HttpError> {
        if self.admin {
            return Ok(());
        }
        let projects = self.list().await?;
        let found = project_id.and_then(|id| projects.iter().find(|project| str_of(project, "id") == Some(id)));
        if found.is_some_and(|project| self.mine(project)) { Ok(()) } else { Err(owner_only()) }
    }

    /// `ownChat({ agentId })`.
    async fn own_chat(&self, input: &Value) -> Result<(), HttpError> {
        if self.admin {
            return Ok(());
        }
        let agent_id = str_of(input, "agentId");
        let projects = self.list().await?;
        let mine = projects
            .iter()
            .any(|project| self.mine(project) && agent_ids(project).any(|id| Some(id) == agent_id));
        if mine { Ok(()) } else { Err(owner_only()) }
    }

    /// `myProjectIds()`.
    async fn my_project_ids(&self) -> Result<HashSet<String>, HttpError> {
        Ok(self
            .list()
            .await?
            .iter()
            .filter(|project| self.mine(project))
            .filter_map(|project| str_of(project, "id").map(str::to_string))
            .collect())
    }
}

/// The id of a project request: the payload itself (`parseProjectId`) or its `projectId`.
fn project_id_of(input: &Value) -> Option<&str> {
    input.as_str().or_else(|| str_of(input, "projectId"))
}

/// `routeProjects`; `None` when no route matches.
pub async fn route_projects(
    request: &RouteRequest<'_>,
    app: Option<&Arc<dyn TeamAppCalls>>,
    routes: &RouteServices,
) -> Result<Option<RouteAnswer>, HttpError> {
    let path = request.path;
    if request.method != "POST" {
        return Ok(None);
    }
    let Some(channel) = project_channel(path) else { return Ok(None) };
    let Some(app) = app.filter(|app| app.has("projects:list") && request.has(PROJECTS_CAPABILITY)) else {
        return Err(HttpError::new(400, text("error.project.serverTooOld")));
    };
    let admin = can_administer_server(Some(request.member.role));
    let root = if admin { None } else { app.member_projects_root().await };
    if !admin && root.is_none() {
        return Err(HttpError::new(403, text("error.team.adminRequired")));
    }
    let root = root.unwrap_or_default();
    let body = request.body()?;
    let mut input = body.get("input").cloned().unwrap_or(Value::Null);
    let member_id = request.member.id.as_str();
    let projects = Projects { app, member_id, admin };
    let answer = match channel {
        "projects:list" => {
            let listed = projects.list().await?;
            Value::Array(listed.into_iter().filter(|project| projects.mine(project)).collect())
        }
        "projects:create" => {
            if !admin && let Some(fields) = input.as_object_mut() {
                refuse_open_access(fields)?;
                fields.entry("accessLevel").or_insert_with(|| json!("strict"));
                let main = fields.get("mainFolder").and_then(Value::as_str).unwrap_or_default().to_string();
                fields.insert("mainFolder".into(), json!(member_folder(&root, member_id, &main).await?));
                let mut extra = Vec::new();
                let folders: Vec<String> = fields
                    .get("additionalFolders")
                    .and_then(Value::as_array)
                    .into_iter()
                    .flatten()
                    .filter_map(|folder| folder.as_str().map(str::to_string))
                    .collect();
                for folder in folders {
                    extra.push(json!(member_folder(&root, member_id, &folder).await?));
                }
                fields.insert("additionalFolders".into(), Value::Array(extra));
            }
            let detail = app
                .project_call(channel, input, Some(member_id.to_string()), None)
                .await
                .map_err(failed)?;
            claim(routes, member_id, &detail);
            detail
        }
        "projects:update" => {
            projects.own(project_id_of(&input)).await?;
            if !admin && let Some(fields) = input.as_object_mut() {
                refuse_open_access(fields)?;
                if let Some(main) = fields.get("mainFolder").and_then(Value::as_str).map(str::to_string) {
                    fields.insert("mainFolder".into(), json!(member_folder(&root, member_id, &main).await?));
                }
            }
            projects.call(channel, input).await?
        }
        "projects:set-provider-use" => {
            if !request.has(PROVIDER_USE_CAPABILITY) {
                return Err(HttpError::new(400, text("error.project.serverTooOld")));
            }
            projects.own(project_id_of(&input)).await?;
            projects.call(channel, input).await?
        }
        "projects:get" | "projects:archive" | "projects:restore" | "projects:remove-folder" | "projects:update-agent"
        | "projects:remove-agent" | "projects:list-chats" => {
            projects.own(project_id_of(&input)).await?;
            projects.call(channel, input).await?
        }
        "projects:delete" => {
            projects.own(project_id_of(&input)).await?;
            projects.call(channel, input).await?;
            json!({})
        }
        "projects:add-folder" => {
            projects.own(project_id_of(&input)).await?;
            if !admin && let Some(fields) = input.as_object_mut() {
                let folder = fields.get("path").and_then(Value::as_str).unwrap_or_default().to_string();
                fields.insert("path".into(), json!(member_folder(&root, member_id, &folder).await?));
            }
            projects.call(channel, input).await?
        }
        "projects:create-agent" => {
            projects.own(project_id_of(&input)).await?;
            let detail = projects.call(channel, input).await?;
            claim(routes, member_id, &detail);
            detail
        }
        "projects:add-agent" => {
            if !request.has(PLACEMENT_CAPABILITY) {
                return Err(HttpError::new(400, text("error.project.serverTooOld")));
            }
            if !admin {
                return Err(HttpError::new(403, text("error.team.adminRequired")));
            }
            projects.call(channel, input).await?
        }
        "projects:set-agent-workspace" => {
            if !request.has(PLACEMENT_CAPABILITY) {
                return Err(HttpError::new(400, text("error.project.serverTooOld")));
            }
            projects.own(project_id_of(&input)).await?;
            projects.call(channel, input).await?
        }
        "projects:get-chat" | "projects:set-chat-archived" | "projects:set-chat-pinned" | "projects:set-chat-runtime" => {
            projects.own_chat(&input).await?;
            projects.call(channel, input).await?
        }
        "projects:search-chats" => {
            if let Some(project_id) = str_of(&input, "projectId") {
                projects.own(Some(project_id)).await?;
            }
            let mut page = projects.call(channel, input).await?;
            if !admin {
                let visible = projects.my_project_ids().await?;
                if let Some(matches) = page.get_mut("matches").and_then(Value::as_array_mut) {
                    matches.retain(|found| {
                        found.pointer("/chat/projectId").and_then(Value::as_str).is_some_and(|id| visible.contains(id))
                    });
                }
            }
            page
        }
        "projects:start-chat" => {
            projects.own(project_id_of(&input)).await?;
            app.project_call(channel, input, None, member_sender(request.member)).await.map_err(failed)?
        }
        "projects:list-activity" => {
            let visible = projects.my_project_ids().await?;
            let activity = projects.call(channel, Value::Null).await?;
            Value::Array(
                activity
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter(|entry| str_of(entry, "projectId").is_some_and(|id| visible.contains(id)))
                    .cloned()
                    .collect(),
            )
        }
        _ => return Ok(None),
    };
    Ok(Some(RouteAnswer::Json(200, answer)))
}

/// `context.claimAgents(detail.project.agentIds)`.
fn claim(routes: &RouteServices, member_id: &str, detail: &Value) {
    let ids: Vec<String> = detail.get("project").map(agent_ids).into_iter().flatten().map(str::to_string).collect();
    if !ids.is_empty() {
        routes.claim_agents(member_id, &ids);
    }
}

/// `scopeAgentId(path, input)`: the agent whose files the operation uses. `roots` takes the scope itself; every other
/// operation takes its `scope` field.
fn scope_agent_id<'a>(channel: &str, input: &'a Value) -> Option<&'a str> {
    if channel == "explorer:roots" { str_of(input, "agentId") } else { input.get("scope").and_then(|scope| str_of(scope, "agentId")) }
}

/// `routeExplorer`; `None` when no route matches.
pub async fn route_explorer(
    request: &RouteRequest<'_>,
    app: Option<&Arc<dyn TeamAppCalls>>,
) -> Result<Option<RouteAnswer>, HttpError> {
    if request.method != "POST" {
        return Ok(None);
    }
    let Some(channel) = explorer_channel(request.path) else { return Ok(None) };
    let Some(app) = app.filter(|app| app.has("explorer:roots") && request.has(EXPLORER_CAPABILITY)) else {
        return Err(HttpError::new(400, text("error.explorer.serverUnsupported")));
    };
    let input = request.body()?.get("input").cloned().unwrap_or(Value::Null);
    if !can_administer_server(Some(request.member.role)) {
        let agent_id = scope_agent_id(channel, &input);
        let projects = app.call("projects:list", Value::Null).await.map_err(failed)?;
        let own = agent_id.is_some()
            && projects.as_array().into_iter().flatten().any(|project| {
                str_of(project, "ownerId") == Some(request.member.id.as_str()) && agent_ids(project).any(|id| Some(id) == agent_id)
            });
        if !own {
            return Err(HttpError::new(403, text("error.team.adminRequired")));
        }
    }
    let answer = app.call(channel, input).await.map_err(failed)?;
    if channel == "explorer:trash" {
        return Ok(Some(RouteAnswer::Json(200, json!({}))));
    }
    Ok(Some(RouteAnswer::Json(200, answer)))
}

/// The owner of each project that the last project list named (`None`: no owner, so only the admins see it).
fn project_owners() -> &'static std::sync::Mutex<std::collections::HashMap<String, Option<String>>> {
    static OWNERS: std::sync::OnceLock<std::sync::Mutex<std::collections::HashMap<String, Option<String>>>> =
        std::sync::OnceLock::new();
    OWNERS.get_or_init(Default::default)
}

/// Keeps the owners of `projects` (a full project list) for the project events.
pub fn remember_owners(projects: &[Value]) {
    let mut owners = project_owners().lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    owners.clear();
    for project in projects {
        if let Some(id) = str_of(project, "id") {
            owners.insert(id.to_string(), str_of(project, "ownerId").map(str::to_string));
        }
    }
}

/// True when the member owns the project (as the last project list named it).
fn member_sees(project_id: Option<&str>, member_id: &str) -> bool {
    let Some(project_id) = project_id else { return false };
    let owners = project_owners().lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    owners.get(project_id).is_some_and(|owner| owner.as_deref() == Some(member_id))
}

/// `#sendProjectEvent(projectsWireFrom(event))`: a project event of the app (`projects:changed`,
/// `projects:chats-changed`, `projects:activity-changed`) to the clients with `projects-v1`. Owners and admins get
/// every event; a member gets the events of the projects that they own, with only their own projects and activity.
pub fn send_project_event(events: &TeamEvents, name: &str, payload: &Value) {
    let event = match name {
        "projects:changed" => json!({
            "type": "projects-changed",
            "projectId": payload.get("projectId").cloned().unwrap_or(Value::Null),
            "projects": payload.get("projects").cloned().unwrap_or_else(|| json!([])),
        }),
        "projects:chats-changed" => json!({
            "type": "project-chats-changed",
            "projectId": payload.get("projectId").cloned().unwrap_or(Value::Null),
            "chats": payload.get("chats").cloned().unwrap_or_else(|| json!([])),
            "removedTaskIds": payload.get("removedTaskIds").cloned().unwrap_or_else(|| json!([])),
        }),
        "projects:activity-changed" => json!({
            "type": "project-activity-changed",
            "activity": payload.get("activity").cloned().unwrap_or_else(|| json!([])),
        }),
        _ => return,
    };
    let previous_owner = str_of(&event, "projectId").and_then(|id| {
        project_owners().lock().unwrap_or_else(std::sync::PoisonError::into_inner).get(id).cloned().flatten()
    });
    if name == "projects:changed"
        && let Some(projects) = event.get("projects").and_then(Value::as_array)
    {
        remember_owners(projects);
    }
    let event_for = |member_id: &str, admin: bool| -> Option<Value> {
        if admin {
            return Some(event.clone());
        }
        let mine = |project: &Value| str_of(project, "ownerId") == Some(member_id);
        let project_id = str_of(&event, "projectId");
        match name {
            "projects:changed" => {
                let was_mine = previous_owner.as_deref() == Some(member_id);
                if project_id.is_some() && !was_mine && !member_sees(project_id, member_id) {
                    return None;
                }
                let projects: Vec<Value> =
                    event["projects"].as_array().into_iter().flatten().filter(|project| mine(project)).cloned().collect();
                let mut event = event.clone();
                event["projects"] = Value::Array(projects);
                Some(event)
            }
            "projects:chats-changed" => member_sees(project_id, member_id).then(|| event.clone()),
            _ => {
                let activity: Vec<Value> = event["activity"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter(|entry| member_sees(str_of(entry, "projectId"), member_id))
                    .cloned()
                    .collect();
                let mut event = event.clone();
                event["activity"] = Value::Array(activity);
                Some(event)
            }
        }
    };
    events(EventTarget::Members { capability: PROJECTS_CAPABILITY, event_for: &event_for }, &event);
}
