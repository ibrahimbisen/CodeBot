//! The skill, MCP server and storage routes of `route-skills-admin.ts`, `route-mcp.ts` and `route-storage.ts`
//! (`skills-admin-v1`, `github-skills-v1`, `mcp-servers-v1`, `mcp-many-servers-v1`, `storage-v1`, `storage-disk-v1`)
//! over the app's channels for the local server.
//!
//! - Skills: owners and admins only, the agent of the request must be visible.
//! - MCP servers: owners and admins only (the Rust host keeps no MCP server owners yet, so `mcp-member-access-v1`
//!   is not served and a member is refused as by a TS host without `mcpServerOwners`).
//! - Storage: a member reads the usage of the agents they can see; deleting a file and clearing a category need an
//!   owner or admin. A member does not see the workflow of a file (the Rust host does not filter the workflows by
//!   member yet), and a channel scope needs a visible channel.
use std::collections::HashSet;
use std::sync::Arc;

use codebot_team::auth::can_administer_server;
use codebot_team::error::HttpError;
use serde_json::{Map, Value, json};

use super::agent_view::{AgentView, require_admin};
use super::app_calls::TeamAppCalls;
use super::{RouteAnswer, RouteRequest, ServiceFailure};
use crate::texts::{Param, text, text_with};

/// `SKILLS_ADMIN_CAPABILITY`.
pub const SKILLS_CAPABILITY: &str = "skills-admin-v1";
/// `GITHUB_SKILLS_CAPABILITY`: GitHub skills can be installed (the GitHub read route is not served).
const GITHUB_SKILLS_CAPABILITY: &str = "github-skills-v1";
/// `MCP_SERVERS_CAPABILITY`.
pub const MCP_CAPABILITY: &str = "mcp-servers-v1";
/// `MCP_MANY_SERVERS_CAPABILITY`.
pub const MCP_MANY_CAPABILITY: &str = "mcp-many-servers-v1";
/// `MCP_FROZEN_SERVERS_LIST_LIMIT`.
const MCP_FROZEN_LIST_LIMIT: usize = 32;
/// `STORAGE_CAPABILITY`.
pub const STORAGE_CAPABILITY: &str = "storage-v1";
/// `STORAGE_DISK_CAPABILITY`.
pub const STORAGE_DISK_CAPABILITY: &str = "storage-disk-v1";
/// `GITHUB_SKILL_ID_PREFIX`.
const GITHUB_SKILL_PREFIX: &str = "github:";

fn http(failure: ServiceFailure) -> HttpError {
    failure.into_http()
}

fn hidden_body_agent(body: &Map<String, Value>, view: &AgentView) -> Result<(), HttpError> {
    match body.get("agentId").and_then(Value::as_str) {
        Some(agent_id) if view.hidden.contains(agent_id) => Err(HttpError::new(404, text("error.team.agentNotFound"))),
        _ => Ok(()),
    }
}

/// `routeSkillsAdmin`: `agent:admin:list-skills`, `install-skill`, `uninstall-skill`, `set-skill-enabled`.
pub async fn route_skills(
    request: &RouteRequest<'_>,
    app: Option<&Arc<dyn TeamAppCalls>>,
    view: &AgentView,
) -> Result<Option<RouteAnswer>, HttpError> {
    if request.method != "POST" {
        return Ok(None);
    }
    let channel = match request.path {
        "/v1/admin/skills/list" => "agent:admin:list-skills",
        "/v1/admin/skills/install" => "agent:admin:install-skill",
        "/v1/admin/skills/uninstall" => "agent:admin:uninstall-skill",
        "/v1/admin/skills/set-enabled" => "agent:admin:set-skill-enabled",
        _ => return Ok(None),
    };
    let Some(app) = app.filter(|app| app.has(channel) && request.has(SKILLS_CAPABILITY)) else {
        return Err(HttpError::new(400, text("error.team.skillsUnsupported")));
    };
    require_admin(request)?;
    let body = request.body()?;
    hidden_body_agent(&body, view)?;
    if channel == "agent:admin:install-skill"
        && body.get("skillId").and_then(Value::as_str).is_some_and(|id| id.starts_with(GITHUB_SKILL_PREFIX))
        && !request.has(GITHUB_SKILLS_CAPABILITY)
    {
        return Err(HttpError::new(400, text("error.skill.githubHostTooOld")));
    }
    let payload = if channel == "agent:admin:list-skills" {
        let agent_id = codebot_team::host::string_field(&body, "agentId", false, 128)?;
        Value::String(agent_id)
    } else {
        Value::Object(body)
    };
    // A failure of the skill service is 409 with its text (`catch (error) { throw new HttpError(409, ...) }`).
    let answer = app.call(channel, payload).await.map_err(|failure| match failure {
        ServiceFailure::Input(message) | ServiceFailure::Failed(message) | ServiceFailure::Conflict(message) => {
            HttpError::new(409, message)
        }
    })?;
    if channel == "agent:admin:uninstall-skill" {
        return Ok(Some(RouteAnswer::Json(200, json!({}))));
    }
    Ok(Some(RouteAnswer::Json(200, answer)))
}

/// `requireMcpListFits(capabilities, rows)`.
fn require_mcp_list_fits(request: &RouteRequest<'_>, rows: usize) -> Result<(), HttpError> {
    if rows > MCP_FROZEN_LIST_LIMIT && !request.has(MCP_MANY_CAPABILITY) {
        let limit = Param::from(MCP_FROZEN_LIST_LIMIT);
        return Err(HttpError::new(409, text_with("error.team.mcpServerListNeedsUpdate", &[("limit", limit)])));
    }
    Ok(())
}

fn rows(list: &Value) -> Vec<Value> {
    list.as_array().cloned().unwrap_or_default()
}

/// `routeMcpServers`: `servers:mcp:list`, `save`, `remove`, `set-enabled`, `test`.
pub async fn route_mcp(
    request: &RouteRequest<'_>,
    app: Option<&Arc<dyn TeamAppCalls>>,
) -> Result<Option<RouteAnswer>, HttpError> {
    let (method, path) = (request.method, request.path);
    let channel = match (method, path) {
        ("GET", "/v1/mcp-servers") => "servers:mcp:list",
        ("POST", "/v1/mcp-servers/save") => "servers:mcp:save",
        ("POST", "/v1/mcp-servers/delete") => "servers:mcp:remove",
        ("POST", "/v1/mcp-servers/toggle") => "servers:mcp:set-enabled",
        ("POST", "/v1/mcp-servers/test") => "servers:mcp:test",
        _ => return Ok(None),
    };
    let Some(app) = app.filter(|app| app.has(channel) && request.has(MCP_CAPABILITY)) else {
        return Err(HttpError::new(400, text("error.team.mcpUnsupported")));
    };
    // `requireMcpAccess(member, capabilities, undefined)`: no owner store, so a member needs the admin role.
    require_admin(request)?;
    let list = || async { app.call("servers:mcp:list", Value::Null).await.map_err(http).map(|list| rows(&list)) };
    if channel == "servers:mcp:list" {
        let servers = list().await?;
        require_mcp_list_fits(request, servers.len())?;
        return Ok(Some(RouteAnswer::Json(200, Value::Array(servers))));
    }
    let body = request.body()?;
    let current = list().await?;
    let has = |id: Option<&str>| current.iter().any(|server| server.get("id").and_then(Value::as_str) == id && id.is_some());
    match channel {
        "servers:mcp:save" => {
            let id = body.get("config").and_then(|config| config.get("id")).and_then(Value::as_str);
            require_mcp_list_fits(request, current.len() + usize::from(!has(id)))?;
        }
        "servers:mcp:remove" => {
            let id = body.get("mcpServerId").and_then(Value::as_str);
            require_mcp_list_fits(request, current.len() - usize::from(has(id)))?;
        }
        "servers:mcp:set-enabled" => require_mcp_list_fits(request, current.len())?,
        _ => {}
    }
    let answer = app.call(channel, Value::Object(body)).await.map_err(|failure| match failure {
        ServiceFailure::Input(message) => HttpError::new(400, message),
        other => http(other),
    })?;
    Ok(Some(RouteAnswer::Json(200, answer)))
}

/// `agentVisibility(hiddenAgentIds, livingAgentIds)`: `None` when every agent is visible.
fn agent_visible<'a>(
    hidden: &'a HashSet<String>,
    living: Option<&'a HashSet<String>>,
) -> Option<impl Fn(Option<&str>) -> bool + 'a> {
    if hidden.is_empty() && living.is_none() {
        return None;
    }
    Some(move |agent_id: Option<&str>| {
        agent_id.is_some_and(|id| !hidden.contains(id) && living.is_none_or(|living| living.contains(id)))
    })
}

/// `visibleStorage(usage, hiddenAgentIds, livingAgentIds, workflowIds)` with no workflow shown to a member.
fn visible_storage(mut usage: Value, hidden: &HashSet<String>, living: Option<&HashSet<String>>) -> Value {
    let Some(visible) = agent_visible(hidden, living) else { return usage };
    let agent_of = |row: &Value| row.get("agentId").and_then(Value::as_str).map(str::to_string);
    for list in ["agents", "conversations"] {
        if let Some(rows) = usage.get_mut(list).and_then(Value::as_array_mut) {
            rows.retain(|row| visible(agent_of(row).as_deref()));
        }
    }
    if let Some(files) = usage.get_mut("files").and_then(Value::as_array_mut) {
        let kept: Vec<Value> = files
            .drain(..)
            .filter(|file| visible(agent_of(file).as_deref()))
            .map(|mut file| {
                if let Some(fields) = file.as_object_mut() {
                    fields.remove("workflow");
                }
                file
            })
            .collect();
        *files = kept;
    }
    usage
}

/// The storage failures: a missing file or category is 404 (`StorageNotFoundError`).
fn storage_failure(failure: ServiceFailure) -> HttpError {
    match failure {
        ServiceFailure::Input(message) => HttpError::new(400, message),
        ServiceFailure::Failed(message) if message.contains("not found") || message.contains("no longer") => {
            HttpError::new(404, message)
        }
        other => http(other),
    }
}

/// `routeStorage` (`storage-v1`, `storage-disk-v1`).
pub async fn route_storage(
    request: &RouteRequest<'_>,
    app: Option<&Arc<dyn TeamAppCalls>>,
    view: &AgentView,
    channel_visible: impl AsyncFnOnce(&str) -> Result<(), HttpError>,
) -> Result<Option<RouteAnswer>, HttpError> {
    if request.method != "POST" {
        return Ok(None);
    }
    let path = request.path;
    if path == "/v1/storage/disk" {
        let Some(app) = app.filter(|app| app.has("storage:get-disk") && request.has(STORAGE_DISK_CAPABILITY)) else {
            return Err(HttpError::new(400, text("error.team.storageUnsupported")));
        };
        request.body()?;
        let disk = app.call("storage:get-disk", Value::Null).await.map_err(http)?;
        return Ok(Some(RouteAnswer::Json(200, disk)));
    }
    let channel = match path {
        "/v1/storage/usage" => "storage:get-usage",
        "/v1/storage/delete-file" => "storage:delete-file",
        "/v1/storage/clear" => "storage:clear",
        _ => return Ok(None),
    };
    let Some(app) = app.filter(|app| app.has(channel) && request.has(STORAGE_CAPABILITY)) else {
        return Err(HttpError::new(400, text("error.team.storageUnsupported")));
    };
    if channel != "storage:get-usage" {
        require_admin(request)?;
    }
    let body = request.body()?;
    if channel == "storage:get-usage" {
        hidden_body_agent(&body, view)?;
        let admin = can_administer_server(Some(request.member.role));
        if !admin && let Some(channel_id) = body.get("channelId").and_then(Value::as_str) {
            channel_visible(channel_id).await?;
        }
        let usage = app.call(channel, Value::Object(body)).await.map_err(storage_failure)?;
        let living = (!admin).then_some(&view.listed);
        return Ok(Some(RouteAnswer::Json(200, visible_storage(usage, &view.hidden, living))));
    }
    let payload = Value::Object(body);
    app.call(channel, payload).await.map_err(storage_failure)?;
    Ok(Some(RouteAnswer::Json(200, json!({}))))
}
