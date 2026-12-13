//! The skill, MCP server and storage routes of `route-skills-admin.ts`, `route-mcp.ts` and `route-storage.ts`
//! (`skills-admin-v1`, `github-skills-v1`, `mcp-servers-v1`, `mcp-many-servers-v1`, `storage-v1`, `storage-disk-v1`)
//! over the app's channels for the local server.
//!
//! - Skills: owners and admins only, the agent of the request must be visible.
//! - MCP servers: owners and admins manage every server. With the MCP server owners (`mcp-member-access-v1`) a member
//!   sees the servers that the MCP access gives them, and changes only the servers they added or manage.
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
use crate::ports::BoxFuture;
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

/// `MCP_MEMBER_ACCESS_CAPABILITY`.
pub const MCP_MEMBER_ACCESS_CAPABILITY: &str = "mcp-member-access-v1";

/// `options.mcpServerOwners` with the MCP access store (`#mcpServerOwners()` of `team-api-server.ts`).
pub trait TeamMcpOwners: Send + Sync {
    /// `level(mcpServerId, memberId)`: `"none"`, `"use"` or `"manage"` for a member.
    fn level(&self, mcp_server_id: &str, member_id: &str) -> String;
    /// `add(mcpServerId, memberId)`.
    fn add<'a>(&'a self, mcp_server_id: &'a str, member_id: &'a str) -> BoxFuture<'a, Result<(), ServiceFailure>>;
    /// `remove(mcpServerId)`: the owner and the access of the server.
    fn remove<'a>(&'a self, mcp_server_id: &'a str) -> BoxFuture<'a, Result<(), ServiceFailure>>;
    /// `signInKey(url)`: `mcpOAuthAccountKey(url) ?? url`.
    fn sign_in_key(&self, url: &str) -> String;
}

/// `McpMemberAccess`: the member and the owners, or `None` for an owner or admin.
struct McpAccess<'a> {
    member_id: &'a str,
    owners: &'a dyn TeamMcpOwners,
}

fn not_yours() -> HttpError {
    HttpError::new(403, text("error.team.mcpServerNotYours"))
}

fn server_field<'a>(server: &'a Value, field: &str) -> Option<&'a str> {
    server.get(field).and_then(Value::as_str)
}

fn http_url(server: &Value) -> Option<&str> {
    (server_field(server, "transport") == Some("http")).then(|| server_field(server, "url")).flatten()
}

impl McpAccess<'_> {
    fn level(&self, mcp_server_id: &str) -> String {
        self.owners.level(mcp_server_id, self.member_id)
    }

    fn sees(&self, mcp_server_id: &str) -> bool {
        self.level(mcp_server_id) != "none"
    }

    fn require_own(&self, mcp_server_id: &str) -> Result<(), HttpError> {
        if self.level(mcp_server_id) == "manage" { Ok(()) } else { Err(not_yours()) }
    }

    /// `seesMcpAddress(access, servers, url)`.
    fn sees_address(&self, servers: &[Value], url: &str) -> bool {
        let key = self.owners.sign_in_key(url);
        !servers.iter().any(|server| {
            http_url(server).is_some_and(|address| self.owners.sign_in_key(address) == key)
                && server_field(server, "id").is_some_and(|id| self.level(id) == "none")
        })
    }

    fn require_visible_address(&self, servers: &[Value], url: &str) -> Result<(), HttpError> {
        if self.sees_address(servers, url) { Ok(()) } else { Err(not_yours()) }
    }

    /// `requireVisibleMcpTest(access, servers, config)`.
    fn require_visible_test(&self, servers: &[Value], config: &Value) -> Result<(), HttpError> {
        if let Some(id) = server_field(config, "id")
            && servers.iter().any(|server| server_field(server, "id") == Some(id))
            && self.level(id) == "none"
        {
            return Err(not_yours());
        }
        if let Some(url) = http_url(config) {
            self.require_visible_address(servers, url)?;
        }
        Ok(())
    }
}

/// `requireMcpAccess(member, capabilities, owners)`.
fn require_mcp_access<'a>(
    request: &'a RouteRequest<'_>,
    owners: Option<&'a Arc<dyn TeamMcpOwners>>,
) -> Result<Option<McpAccess<'a>>, HttpError> {
    if can_administer_server(Some(request.member.role)) {
        return Ok(None);
    }
    match owners {
        Some(owners) if request.has(MCP_MEMBER_ACCESS_CAPABILITY) => {
            Ok(Some(McpAccess { member_id: request.member.id.as_str(), owners: owners.as_ref() }))
        }
        _ => {
            require_admin(request)?;
            Ok(None)
        }
    }
}

/// `visibleMcpServers(access, servers)`.
fn visible_servers(access: Option<&McpAccess<'_>>, servers: Vec<Value>) -> Value {
    match access {
        None => Value::Array(servers),
        Some(access) => Value::Array(
            servers.into_iter().filter(|server| server_field(server, "id").is_some_and(|id| access.sees(id))).collect(),
        ),
    }
}

/// `routeMcpServers`: `servers:mcp:list`, `save`, `remove`, `set-enabled`, `test`.
pub async fn route_mcp(
    request: &RouteRequest<'_>,
    app: Option<&Arc<dyn TeamAppCalls>>,
    owners: Option<&Arc<dyn TeamMcpOwners>>,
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
    let access = require_mcp_access(request, owners)?;
    let list = || async { app.call("servers:mcp:list", Value::Null).await.map_err(http).map(|list| rows(&list)) };
    if channel == "servers:mcp:list" {
        let servers = list().await?;
        require_mcp_list_fits(request, servers.len())?;
        return Ok(Some(RouteAnswer::Json(200, visible_servers(access.as_ref(), servers))));
    }
    let body = request.body()?;
    let current = list().await?;
    let has = |id: Option<&str>| current.iter().any(|server| server.get("id").and_then(Value::as_str) == id && id.is_some());
    match channel {
        "servers:mcp:save" => {
            let config = body.get("config").cloned().unwrap_or(Value::Null);
            let id = server_field(&config, "id");
            if let Some(access) = &access {
                if let Some(id) = id.filter(|id| has(Some(id))) {
                    access.require_own(id)?;
                }
                if let Some(url) = http_url(&config) {
                    access.require_visible_address(&current, url)?;
                }
            }
            require_mcp_list_fits(request, current.len() + usize::from(!has(id)))?;
        }
        "servers:mcp:remove" => {
            let id = body.get("mcpServerId").and_then(Value::as_str);
            if let Some(access) = &access {
                access.require_own(id.unwrap_or_default())?;
            }
            require_mcp_list_fits(request, current.len() - usize::from(has(id)))?;
        }
        "servers:mcp:set-enabled" => {
            if let Some(access) = &access {
                access.require_own(body.get("mcpServerId").and_then(Value::as_str).unwrap_or_default())?;
            }
            require_mcp_list_fits(request, current.len())?
        }
        _ => {
            if let Some(access) = &access {
                access.require_visible_test(&current, body.get("config").unwrap_or(&Value::Null))?;
            }
        }
    }
    let answer = app.call(channel, Value::Object(body.clone())).await.map_err(|failure| match failure {
        ServiceFailure::Input(message) => HttpError::new(400, message),
        other => http(other),
    })?;
    match channel {
        "servers:mcp:save" => {
            let saved = rows(&answer);
            let name = body
                .get("config")
                .and_then(|config| server_field(config, "name"))
                .map(|name| name.trim().to_string())
                .unwrap_or_default();
            let before: HashSet<&str> = current.iter().filter_map(|server| server_field(server, "id")).collect();
            let added = saved.iter().find(|server| {
                server_field(server, "id").is_some_and(|id| !before.contains(id)) && server_field(server, "name") == Some(name.as_str())
            });
            if let (Some(owners), Some(id)) = (owners, added.and_then(|server| server_field(server, "id"))) {
                owners.add(id, &request.member.id).await.map_err(ServiceFailure::into_http_unhandled)?;
            }
            Ok(Some(RouteAnswer::Json(200, visible_servers(access.as_ref(), saved))))
        }
        "servers:mcp:remove" => {
            if let (Some(owners), Some(id)) = (owners, body.get("mcpServerId").and_then(Value::as_str)) {
                owners.remove(id).await.map_err(ServiceFailure::into_http_unhandled)?;
            }
            Ok(Some(RouteAnswer::Json(200, visible_servers(access.as_ref(), rows(&answer)))))
        }
        "servers:mcp:set-enabled" => Ok(Some(RouteAnswer::Json(200, visible_servers(access.as_ref(), rows(&answer))))),
        _ => Ok(Some(RouteAnswer::Json(200, answer))),
    }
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
