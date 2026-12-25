//! The skill, MCP server and storage routes of `route-skills-admin.ts`, `route-mcp.ts` and `route-storage.ts`
//! (`skills-admin-v1`, `github-skills-v1`, `mcp-servers-v1`, `mcp-many-servers-v1`, `storage-v1`, `storage-disk-v1`)
//! over the app's channels for the local server.
//!
//! - Skills: owners and admins only, the agent of the request must be visible.
//! - MCP servers: owners and admins manage every server. With the MCP server owners (`mcp-member-access-v1`) a member
//!   sees the servers that the MCP access gives them, and changes only the servers they added or manage.
//! - Storage: a member reads the usage of the agents they can see, with the workflow tags of the workflows they see,
//!   and the files of the channels they can see; deleting a file and clearing a category need an owner or admin.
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
/// `GITHUB_SKILLS_CAPABILITY`: the skills of a GitHub repository can be read and installed.
pub const GITHUB_SKILLS_CAPABILITY: &str = "github-skills-v1";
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

/// The channel of `/v1/admin/skills/github/read`.
pub const READ_GITHUB_SKILLS: &str = "agent:admin:read-github-skills";
/// The longest link of `github-skills-v1`.
const GITHUB_LINK_LIMIT: usize = 2_048;

/// `catch (error) { throw new HttpError(409, error.message) }` of the skill routes.
fn skill_failure(failure: ServiceFailure) -> HttpError {
    match failure {
        ServiceFailure::Input(message) | ServiceFailure::Failed(message) | ServiceFailure::Conflict(message) => {
            HttpError::new(409, message)
        }
    }
}

/// `routeGithubSkills`: an owner or admin reads the skills of a GitHub repository.
pub async fn route_github_skills(
    request: &RouteRequest<'_>,
    app: Option<&Arc<dyn TeamAppCalls>>,
) -> Result<Option<RouteAnswer>, HttpError> {
    if request.method != "POST" || request.path != "/v1/admin/skills/github/read" {
        return Ok(None);
    }
    let Some(app) = app.filter(|app| app.has(READ_GITHUB_SKILLS) && request.has(GITHUB_SKILLS_CAPABILITY)) else {
        return Err(HttpError::new(400, text("error.skill.githubHostTooOld")));
    };
    require_admin(request)?;
    let link = codebot_team::host::string_field(&request.body()?, "link", false, GITHUB_LINK_LIMIT)?;
    let source = app.call(READ_GITHUB_SKILLS, Value::String(link)).await.map_err(skill_failure)?;
    Ok(Some(RouteAnswer::Json(200, source)))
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
    let answer = app.call(channel, payload).await.map_err(skill_failure)?;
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
    fn public_address<'a>(&'a self, url: &'a str) -> BoxFuture<'a, bool>;
}

/// `McpMemberAccess`: the member and the owners, or `None` for an owner or admin.
pub(crate) struct McpAccess<'a> {
    member_id: &'a str,
    owners: &'a dyn TeamMcpOwners,
}

fn not_yours() -> HttpError {
    HttpError::new(403, text("error.team.mcpServerNotYours"))
}

fn local_program() -> HttpError {
    HttpError::new(403, text("error.team.mcpLocalNotForMembers"))
}

pub(crate) fn require_remote_mcp(config: &Value) -> Result<(), HttpError> {
    if server_field(config, "transport") == Some("http") { Ok(()) } else { Err(local_program()) }
}

fn site_of(url: &str) -> String {
    let Ok(address) = url::Url::parse(url) else { return String::new() };
    format!("{}/", address.origin().ascii_serialization())
}

fn names_only(pairs: Option<&Value>) -> Value {
    let names = pairs.and_then(Value::as_array).into_iter().flatten();
    Value::Array(names.map(|pair| json!({ "key": pair.get("key").cloned().unwrap_or(json!("")), "value": "" })).collect())
}

fn without_secrets(mut server: Value) -> Value {
    let Some(fields) = server.as_object_mut() else { return Value::Null };
    for name in ["env", "headers"] {
        let names = names_only(fields.get(name));
        fields.insert(name.into(), names);
    }
    for name in ["args", "envPassthrough"] {
        fields.insert(name.into(), json!([]));
    }
    fields.insert("workingDirectory".into(), json!(""));
    if let Some(command) = fields.get("command").and_then(Value::as_str) {
        let program = command.rsplit(['/', '\\']).next().unwrap_or_default().split_whitespace().next().unwrap_or_default().to_string();
        fields.insert("command".into(), json!(program));
    }
    if let Some(url) = fields.get("url").and_then(Value::as_str).filter(|url| !url.is_empty()) {
        let address = site_of(url);
        fields.insert("url".into(), json!(address));
    }
    server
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

impl McpAccess<'_> {
    pub(crate) async fn require_public(&self, config: &Value) -> Result<(), HttpError> {
        let Some(url) = http_url(config) else { return Ok(()) };
        if self.owners.public_address(url).await {
            return Ok(());
        }
        Err(HttpError::new(403, text("error.team.mcpPrivateAddressNotForMembers")))
    }

    pub(crate) fn require_own_address(&self, servers: &[Value], url: &str) -> Result<(), HttpError> {
        let key = self.owners.sign_in_key(url);
        for server in servers {
            if let Some(address) = http_url(server)
                && self.owners.sign_in_key(address) == key
            {
                self.require_own(server_field(server, "id").unwrap_or_default())?;
            }
        }
        Ok(())
    }

    fn require_own_sign_in(&self, servers: &[Value], mcp_server_id: &str) -> Result<(), HttpError> {
        self.require_own(mcp_server_id)?;
        let row = servers.iter().find(|server| server_field(server, "id") == Some(mcp_server_id));
        if let Some(url) = row.and_then(http_url) {
            self.require_own_address(servers, url)?;
        }
        Ok(())
    }
}

/// `requireMcpAccess(member, capabilities, owners)`.
pub(crate) fn require_mcp_access<'a>(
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
            servers
                .into_iter()
                .filter_map(|server| match access.level(server_field(&server, "id")?).as_str() {
                    "none" => None,
                    "manage" => Some(server),
                    _ => Some(without_secrets(server)),
                })
                .collect(),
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
                require_remote_mcp(&config)?;
                access.require_public(&config).await?;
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
                let id = body.get("mcpServerId").and_then(Value::as_str).unwrap_or_default();
                access.require_own(id)?;
                if body.get("enabled") != Some(&Value::Bool(false))
                    && let Some(server) = current.iter().find(|server| server_field(server, "id") == Some(id))
                {
                    require_remote_mcp(server)?;
                    access.require_public(server).await?;
                }
            }
            require_mcp_list_fits(request, current.len())?
        }
        _ => {
            if let Some(access) = &access {
                require_remote_mcp(body.get("config").unwrap_or(&Value::Null))?;
                access.require_public(body.get("config").unwrap_or(&Value::Null)).await?;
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

pub const MCP_ACCESS_CAPABILITY: &str = "mcp-access-v1";
pub const MCP_SIGN_IN_APP_CAPABILITY: &str = "mcp-sign-in-app-v1";
const INVALID_ACCESS_CHANGE: &str = "Invalid MCP access change.";

fn server_ids(servers: &[Value]) -> Vec<String> {
    servers.iter().filter_map(|server| server_field(server, "id").map(str::to_string)).collect()
}

fn member_access_snapshot(snapshot: Value, ids: &[String], access: Option<&McpAccess<'_>>) -> Value {
    let Some(access) = access else { return snapshot };
    let mut mine = Map::new();
    for id in ids {
        let level = access.level(id);
        if level != "none" {
            mine.insert(id.clone(), Value::String(level));
        }
    }
    json!({ "revision": snapshot.get("revision").cloned().unwrap_or(json!(0)), "mine": mine })
}

pub async fn route_mcp_access(
    request: &RouteRequest<'_>,
    app: Option<&Arc<dyn TeamAppCalls>>,
    owners: Option<&Arc<dyn TeamMcpOwners>>,
) -> Result<Option<RouteAnswer>, HttpError> {
    let path = request.path;
    if request.method != "POST" || (path != "/v1/mcp-access" && path != "/v1/mcp-access/set") {
        return Ok(None);
    }
    let Some(app) = app.filter(|app| {
        app.has("servers:mcp:get-access") && request.has(MCP_CAPABILITY) && request.has(MCP_ACCESS_CAPABILITY)
    }) else {
        return Err(HttpError::new(400, text("error.team.mcpUnsupported")));
    };
    let access = require_mcp_access(request, owners)?;
    let body = request.body()?;
    let ids = server_ids(&rows(&app.call("servers:mcp:list", Value::Null).await.map_err(http)?));
    if path == "/v1/mcp-access" {
        let snapshot = app.call("servers:mcp:get-access", Value::Null).await.map_err(ServiceFailure::into_http_unhandled)?;
        return Ok(Some(RouteAnswer::Json(200, member_access_snapshot(snapshot, &ids, access.as_ref()))));
    }
    require_admin(request)?;
    let saved = app.call("servers:mcp:set-access", Value::Object(body)).await.map_err(|failure| match failure {
        ServiceFailure::Input(_) => HttpError::new(400, INVALID_ACCESS_CHANGE.to_string()),
        ServiceFailure::Failed(message) | ServiceFailure::Conflict(message) if message == INVALID_ACCESS_CHANGE => {
            HttpError::new(400, message)
        }
        ServiceFailure::Failed(message) | ServiceFailure::Conflict(message)
            if message == text("error.team.mcpAccessStale") =>
        {
            HttpError::new(409, message)
        }
        other => other.into_http_unhandled(),
    })?;
    Ok(Some(RouteAnswer::Json(200, member_access_snapshot(saved, &ids, access.as_ref()))))
}

pub async fn route_mcp_sign_in_app(
    request: &RouteRequest<'_>,
    app: Option<&Arc<dyn TeamAppCalls>>,
    owners: Option<&Arc<dyn TeamMcpOwners>>,
) -> Result<Option<RouteAnswer>, HttpError> {
    let channel = match request.path {
        "/v1/admin/mcp-servers/sign-in-app" => "servers:mcp:sign-in-app",
        "/v1/admin/mcp-servers/sign-in-app/save" => "servers:mcp:save-sign-in-app",
        "/v1/admin/mcp-servers/sign-in-app/remove" => "servers:mcp:remove-sign-in-app",
        _ => return Ok(None),
    };
    if request.method != "POST" {
        return Ok(None);
    }
    let Some(app) = app.filter(|app| app.has(channel) && request.has(MCP_SIGN_IN_APP_CAPABILITY)) else {
        return Err(HttpError::new(400, text("error.team.mcpUnsupported")));
    };
    let access = require_mcp_access(request, owners)?;
    let body = request.body()?;
    if channel != "servers:mcp:sign-in-app"
        && let Some(access) = &access
    {
        let servers = rows(&app.call("servers:mcp:list", Value::Null).await.map_err(http)?);
        let id = body.get("mcpServerId").and_then(Value::as_str).unwrap_or_default();
        access.require_own_sign_in(&servers, id)?;
    }
    let answer = app.call(channel, Value::Object(body)).await.map_err(ServiceFailure::into_http_unhandled)?;
    Ok(Some(RouteAnswer::Json(200, answer)))
}

/// `MCP_SIGN_IN_CAPABILITY`.
pub const MCP_SIGN_IN_CAPABILITY: &str = "mcp-sign-in-v1";
/// `MCP_ACCOUNTS_CAPABILITY`: a server address with an `#account-<id>` part has its own sign-in.
pub const MCP_ACCOUNTS_CAPABILITY: &str = "mcp-accounts-v1";
const MCP_SIGN_IN_ERROR_LIMIT: usize = 2_000;

/// The pages of the MCP sign-ins (`McpHostSignIns`): the runs by sign-in key, the app's sign-in with a page opener,
/// and the browser of the host whose private tabs show the pages.
pub struct McpSignInPages<'a> {
    pub pages: &'a Arc<super::host_sign_in::HostSignInPages>,
    pub sign_ins: Option<&'a Arc<dyn super::host_sign_in::TeamHostSignIns>>,
    pub browser: Option<&'a Arc<dyn super::browser::TeamBrowser>>,
}

/// The result of a finished MCP sign-in run (`resultOf(exit)`).
fn mcp_result(result: Result<Value, ServiceFailure>) -> Value {
    match result {
        Ok(result) => json!({
            "toolCount": result.get("toolCount").and_then(Value::as_u64).unwrap_or(0),
            "error": result.get("error").and_then(Value::as_str).map(limit_error),
        }),
        Err(failure) => json!({ "toolCount": 0, "error": limit_error(&failure.into_http().message) }),
    }
}

impl McpSignInPages<'_> {
    /// `start(input)`: the sign-in runs in the background; its page opens in a private tab of the host when the app
    /// has the page opener and a browser, else the app opens it as on a local sign-in.
    fn start(&self, key: String, app: Arc<dyn TeamAppCalls>, input: Value) {
        let sign_ins = self.sign_ins.cloned();
        let browser = self.browser.cloned().filter(|_| sign_ins.is_some());
        self.pages.start(key, browser, move |open| {
            Box::pin(async move {
                match (sign_ins, open) {
                    (Some(sign_ins), Some(open)) => mcp_result(sign_ins.mcp_sign_in(input, open, None).await),
                    _ => mcp_result(app.call("servers:mcp:sign-in", input).await),
                }
            })
        });
    }

    async fn status(&self, key: &str) -> Value {
        self.pages.status(key, self.browser).await.unwrap_or_else(|| {
            json!({
                "tabId": null,
                "result": { "toolCount": 0, "error": text("error.backend.mcpSignInAbandonedGeneric") },
            })
        })
    }
}

fn limit_error(error: &str) -> String {
    error.chars().take(MCP_SIGN_IN_ERROR_LIMIT).collect()
}

fn sign_in_key(owners: Option<&Arc<dyn TeamMcpOwners>>, url: &str) -> String {
    owners.map_or_else(|| url.to_string(), |owners| owners.sign_in_key(url))
}

fn bad_input(message: &str) -> HttpError {
    HttpError::new(400, message.to_string())
}

/// The `url` of `{ url }` (`parseCancelMcpSignIn`).
fn sign_in_url(body: &Map<String, Value>) -> Result<String, HttpError> {
    match body.get("url").and_then(Value::as_str) {
        Some(url) if body.len() == 1 && url.chars().count() <= 2_048 => Ok(url.to_string()),
        _ => Err(bad_input("Invalid MCP sign-in.")),
    }
}

/// `parseTestMcpServer(body)`: the shape of `{ config }`; the app checks the rest.
fn sign_in_config(body: &Map<String, Value>) -> Result<&Map<String, Value>, HttpError> {
    let config = body.get("config").and_then(Value::as_object).filter(|_| body.len() == 1);
    let config = config.ok_or_else(|| bad_input("Invalid MCP server."))?;
    let texts = ["id", "name", "command", "workingDirectory", "url"];
    let fits = texts.iter().all(|name| config.get(*name).is_none_or(Value::is_string))
        && config.get("url").is_some_and(Value::is_string)
        && config.get("transport").is_none_or(|transport| transport == "http" || transport == "stdio")
        && config.get("enabled").is_none_or(Value::is_boolean);
    if fits { Ok(config) } else { Err(bad_input("Invalid MCP server.")) }
}

/// `visible(states)` of `routeMcpSignIn`: the states of the servers and addresses that the member sees.
fn visible_sign_ins(access: Option<&McpAccess<'_>>, servers: &[Value], states: Value) -> Value {
    let states = rows(&states).into_iter().map(|state| {
        json!({ "mcpServerId": state.get("mcpServerId").cloned().unwrap_or(Value::Null), "signedIn": state.get("signedIn").cloned().unwrap_or(Value::Bool(false)) })
    });
    let Some(access) = access else { return Value::Array(states.collect()) };
    Value::Array(
        states
            .filter(|state| {
                let Some(id) = state.get("mcpServerId").and_then(Value::as_str) else { return false };
                let url = servers.iter().find(|server| server_field(server, "id") == Some(id)).and_then(http_url);
                access.sees(id) && url.is_none_or(|url| access.sees_address(servers, url))
            })
            .collect(),
    )
}

/// `routeMcpSignIn`: a member starts, follows, cancels and ends the MCP sign-ins of the host (`mcp-sign-in-v1`).
pub async fn route_mcp_sign_in(
    request: &RouteRequest<'_>,
    app: Option<&Arc<dyn TeamAppCalls>>,
    owners: Option<&Arc<dyn TeamMcpOwners>>,
    runs: McpSignInPages<'_>,
) -> Result<Option<RouteAnswer>, HttpError> {
    let path = request.path;
    let known = matches!(
        path,
        "/v1/admin/mcp-servers/sign-in/start"
            | "/v1/admin/mcp-servers/sign-in/status"
            | "/v1/admin/mcp-servers/sign-in/cancel"
            | "/v1/admin/mcp-servers/sign-out"
            | "/v1/admin/mcp-servers/sign-ins"
    );
    if request.method != "POST" || !known {
        return Ok(None);
    }
    let Some(app) = app.filter(|app| app.has("servers:mcp:sign-in") && request.has(MCP_SIGN_IN_CAPABILITY)) else {
        return Err(HttpError::new(400, text("error.team.mcpUnsupported")));
    };
    let access = require_mcp_access(request, owners)?;
    let servers = rows(&app.call("servers:mcp:list", Value::Null).await.map_err(http)?);
    let body = request.body()?;
    match path {
        "/v1/admin/mcp-servers/sign-in/start" => {
            let config = sign_in_config(&body)?;
            let url = config.get("url").and_then(Value::as_str).unwrap_or_default();
            if let Some(access) = &access {
                require_remote_mcp(body.get("config").unwrap_or(&Value::Null))?;
                access.require_public(body.get("config").unwrap_or(&Value::Null)).await?;
                access.require_own_address(&servers, url)?;
            }
            let key = sign_in_key(owners, url);
            if runs.pages.running(&key) {
                app.call("servers:mcp:cancel-sign-in", json!({ "url": url })).await.map_err(http)?;
            }
            runs.start(key, Arc::clone(app), Value::Object(body.clone()));
            Ok(Some(RouteAnswer::Json(200, json!({}))))
        }
        "/v1/admin/mcp-servers/sign-in/status" => {
            let url = sign_in_url(&body)?;
            if let Some(access) = &access {
                access.require_visible_address(&servers, &url)?;
            }
            Ok(Some(RouteAnswer::Json(200, runs.status(&sign_in_key(owners, &url)).await)))
        }
        "/v1/admin/mcp-servers/sign-in/cancel" => {
            let url = sign_in_url(&body)?;
            if let Some(access) = &access {
                access.require_own_address(&servers, &url)?;
            }
            app.call("servers:mcp:cancel-sign-in", json!({ "url": url })).await.map_err(http)?;
            Ok(Some(RouteAnswer::Json(200, json!({}))))
        }
        "/v1/admin/mcp-servers/sign-out" => {
            let id = match body.get("mcpServerId").and_then(Value::as_str) {
                Some(id) if body.len() == 1 && !id.is_empty() && id.len() <= 128 => id.to_string(),
                _ => return Err(bad_input("Invalid MCP server.")),
            };
            if let Some(access) = &access {
                access.require_own_sign_in(&servers, &id)?;
            }
            let count = rows(&app.call("servers:mcp:list-sign-ins", Value::Null).await.map_err(http)?).len();
            require_mcp_list_fits(request, count)?;
            let states = app.call("servers:mcp:sign-out", json!({ "mcpServerId": id })).await.map_err(|failure| match failure {
                ServiceFailure::Input(message) => HttpError::new(400, message),
                other => other.into_http_unhandled(),
            })?;
            Ok(Some(RouteAnswer::Json(200, visible_sign_ins(access.as_ref(), &servers, states))))
        }
        _ => {
            if !body.is_empty() {
                return Err(bad_input("Invalid MCP sign-in list."));
            }
            let states = app.call("servers:mcp:list-sign-ins", Value::Null).await.map_err(http)?;
            require_mcp_list_fits(request, rows(&states).len())?;
            Ok(Some(RouteAnswer::Json(200, visible_sign_ins(access.as_ref(), &servers, states))))
        }
    }
}

/// `STORAGE_CHANNEL_CAPABILITY`.
pub const STORAGE_CHANNEL_CAPABILITY: &str = "storage-channel-v1";
/// `STORAGE_USER_FILES_CAPABILITY`.
pub const STORAGE_USER_FILES_CAPABILITY: &str = "storage-user-files-v1";

/// A test of one stored file row (`visibleFile` of `storage.usage(input, visibleFile)`).
pub type FileFilter = Arc<dyn Fn(&Value) -> bool + Send + Sync>;

/// `options.storage.usage(input, visibleFile)`: the usage of a scope, with only the file rows that pass the filter
/// (before the Library files go first and the list is cut).
pub trait TeamStorage: Send + Sync {
    fn usage<'a>(&'a self, input: Value, visible: Option<FileFilter>) -> BoxFuture<'a, Result<Value, ServiceFailure>>;
}

/// `agentVisibility(hiddenAgentIds, livingAgentIds)`: `None` when every agent is visible.
fn agent_visibility(hidden: &HashSet<String>, living: Option<&HashSet<String>>) -> Option<Arc<dyn Fn(Option<&str>) -> bool + Send + Sync>> {
    if hidden.is_empty() && living.is_none() {
        return None;
    }
    let (hidden, living) = (hidden.clone(), living.cloned());
    Some(Arc::new(move |agent_id: Option<&str>| {
        agent_id.is_some_and(|id| !hidden.contains(id) && living.as_ref().is_none_or(|living| living.contains(id)))
    }))
}

fn agent_of(row: &Value) -> Option<&str> {
    row.get("agentId").and_then(Value::as_str)
}

/// `visibleFile(file, agentVisible, shownWorkflows)`: the row, the row without its workflow tag, or nothing.
fn visible_file(file: &Value, agent_visible: bool, shown: &HashSet<String>) -> Option<Value> {
    let workflow = file.get("workflow").filter(|workflow| !workflow.is_null());
    let shown_workflow = workflow.and_then(|workflow| workflow.get("id")).and_then(Value::as_str).is_some_and(|id| shown.contains(id));
    if workflow.is_some() && shown_workflow && (agent_of(file).is_none() || agent_visible) {
        return Some(file.clone());
    }
    if !agent_visible {
        return None;
    }
    let mut untagged = file.clone();
    if let Some(fields) = untagged.as_object_mut() {
        fields.remove("workflow");
    }
    Some(untagged)
}

/// `visibleStorage(usage, hiddenAgentIds, livingAgentIds, workflowIds)`.
fn visible_storage(
    mut usage: Value,
    agent_visible: Option<&Arc<dyn Fn(Option<&str>) -> bool + Send + Sync>>,
    shown: &HashSet<String>,
) -> Value {
    let tagged = usage.get("files").and_then(Value::as_array).is_some_and(|files| files.iter().any(|file| file.get("workflow").is_some()));
    if agent_visible.is_none() && !tagged {
        return usage;
    }
    let visible = |agent_id: Option<&str>| agent_visible.is_none_or(|test| test(agent_id));
    for list in ["agents", "conversations"] {
        if let Some(rows) = usage.get_mut(list).and_then(Value::as_array_mut) {
            rows.retain(|row| visible(agent_of(row)));
        }
    }
    if let Some(files) = usage.get_mut("files").and_then(Value::as_array_mut) {
        let kept: Vec<Value> = files.iter().filter_map(|file| visible_file(file, visible(agent_of(file)), shown)).collect();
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

/// What the storage routes read besides the storage: the visible channels and their messages, and the workflows the
/// member sees.
pub struct StorageViews<'a> {
    pub storage: Option<&'a Arc<dyn TeamStorage>>,
    pub agents: Option<&'a Arc<dyn super::agents::TeamAgentApi>>,
    pub workflows: Option<&'a Arc<dyn super::workflows::TeamWorkflows>>,
}

impl StorageViews<'_> {
    async fn workflow_ids(&self, request: &RouteRequest<'_>, view: &AgentView) -> Result<HashSet<String>, HttpError> {
        visible_workflow_ids(self.workflows, request, view).await
    }
}

/// `visibleWorkflowIds(context, workflows, agents, hiddenAgentIds)`.
pub async fn visible_workflow_ids(
    workflows: Option<&Arc<dyn super::workflows::TeamWorkflows>>,
    request: &RouteRequest<'_>,
    view: &AgentView,
) -> Result<HashSet<String>, HttpError> {
    {
        let Some(workflows) = workflows else { return Ok(HashSet::new()) };
        let visibility = super::workflows::Visibility { workflows: workflows.as_ref(), view, protocol: request.protocol };
        Ok(visibility
            .listed()
            .await?
            .into_iter()
            .filter(|(_, shown)| *shown)
            .filter_map(|(item, _)| item.pointer("/summary/id").and_then(Value::as_str).map(str::to_string))
            .collect())
    }
}

async fn hidden_chat_files(
    request: &RouteRequest<'_>,
    agents: Option<&Arc<dyn super::agents::TeamAgentApi>>,
) -> Result<HashSet<String>, HttpError> {
    let Some(agents) = agents else { return Ok(HashSet::new()) };
    let files = agents.channels("hidden-files", Value::Null, &super::agents::Caller::of(request.member)).await.map_err(http)?;
    Ok(files.as_array().into_iter().flatten().filter_map(Value::as_str).map(str::to_string).collect())
}

fn is_one_of(file: &Value, ids: &HashSet<String>) -> bool {
    file.get("id").and_then(Value::as_str).is_some_and(|id| ids.contains(id))
}

/// `routeStorage` (`storage-v1`, `storage-disk-v1`, `storage-user-files-v1`, `storage-channel-v1`).
pub async fn route_storage(
    request: &RouteRequest<'_>,
    app: Option<&Arc<dyn TeamAppCalls>>,
    view: &AgentView,
    views: StorageViews<'_>,
) -> Result<Option<RouteAnswer>, HttpError> {
    if request.method != "POST" {
        return Ok(None);
    }
    let path = request.path;
    let unsupported = || HttpError::new(400, text("error.team.storageUnsupported"));
    let admin = can_administer_server(Some(request.member.role));
    if path == "/v1/storage/channel-files" {
        let (Some(storage), Some(agents)) = (views.storage, views.agents) else { return Err(unsupported()) };
        if !request.has(STORAGE_CHANNEL_CAPABILITY) {
            return Err(unsupported());
        }
        let body = request.body()?;
        let Some(channel_id) = body.get("channelId").and_then(Value::as_str).map(str::to_string) else {
            return Err(unsupported());
        };
        let mut input = json!({ "scope": "channel", "channelId": channel_id });
        if let Some(force) = body.get("force") {
            input["force"] = force.clone();
        }
        // A chat of people is closed to everyone who is not one of its people, an admin included.
        super::channels::require_visible_channel(request, Some(agents), view, &channel_id).await?;
        let usage = storage.usage(input, None).await.map_err(storage_failure)?;
        let hidden = &view.hidden;
        let caller = super::agents::Caller::of(request.member);
        let since = match agents.channels("get", json!(channel_id), &caller).await.map_err(http)? {
            channel if channel.is_null() => 0,
            channel => super::channel_people::reader_since(&channel, &caller.id).unwrap_or(0),
        };
        let hidden_messages: HashSet<String> = if hidden.is_empty() && since == 0 {
            HashSet::new()
        } else {
            let messages = agents.channels("message-authors", json!(channel_id), &caller).await.map_err(http)?;
            messages
                .as_array()
                .into_iter()
                .flatten()
                .filter(|message| {
                    // A file of a message before the person joined is not theirs; nor is one of a hidden agent.
                    message.get("sequence").and_then(Value::as_i64).is_some_and(|sequence| sequence < since)
                        || (message.pointer("/author/kind").and_then(Value::as_str) == Some("agent")
                            && message.pointer("/author/id").and_then(Value::as_str).is_some_and(|id| hidden.contains(id)))
                })
                .filter_map(|message| message.get("id").and_then(Value::as_str).map(str::to_string))
                .collect()
        };
        let files: Vec<Value> = usage
            .get("files")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter(|file| {
                !file.get("messageId").and_then(Value::as_str).is_some_and(|id| hidden_messages.contains(id))
                    && !agent_of(file).is_some_and(|id| hidden.contains(id))
            })
            .cloned()
            .collect();
        let answer = json!({
            "channelId": channel_id,
            "scannedAt": usage.get("scannedAt").cloned().unwrap_or(Value::Null),
            "files": files,
            "truncated": usage.get("truncated").cloned().unwrap_or(Value::Bool(false)),
        });
        return Ok(Some(RouteAnswer::Json(200, answer)));
    }
    if path == "/v1/storage/disk" || path == "/v1/storage/user-files" {
        let capability = if path == "/v1/storage/disk" { STORAGE_DISK_CAPABILITY } else { STORAGE_USER_FILES_CAPABILITY };
        let Some(app) = app.filter(|app| app.has("storage:get-disk") && request.has(capability)) else {
            return Err(unsupported());
        };
        request.body()?;
        if !admin {
            return Ok(Some(RouteAnswer::Json(200, json!({ "freeBytes": null, "totalBytes": null, "userBytes": null }))));
        }
        let mut disk = app.call("storage:get-disk", Value::Null).await.map_err(http)?;
        if capability == STORAGE_USER_FILES_CAPABILITY
            && let Some(fields) = disk.as_object_mut()
        {
            fields.insert("userBytes".into(), Value::Null);
        }
        return Ok(Some(RouteAnswer::Json(200, disk)));
    }
    let channel = match path {
        "/v1/storage/usage" => "storage:get-usage",
        "/v1/storage/delete-file" => "storage:delete-file",
        "/v1/storage/clear" => "storage:clear",
        _ => return Ok(None),
    };
    let Some(app) = app.filter(|app| app.has(channel) && request.has(STORAGE_CAPABILITY)) else {
        return Err(unsupported());
    };
    if channel != "storage:get-usage" {
        require_admin(request)?;
    }
    let body = request.body()?;
    if channel == "storage:get-usage" {
        hidden_body_agent(&body, view)?;
        let one_agent = body.get("scope").and_then(Value::as_str) == Some("agent")
            && body.get("agentId").and_then(Value::as_str).is_some_and(|id| view.listed.contains(id));
        if let Some(channel_id) = body.get("channelId").and_then(Value::as_str) {
            super::channels::require_visible_channel(request, views.agents, view, channel_id).await?;
        }
        let living = (!admin).then_some(&view.listed);
        let agent_visible = agent_visibility(&view.hidden, living);
        let shown = Arc::new(views.workflow_ids(request, view).await?);
        let chat_files = Arc::new(hidden_chat_files(request, views.agents).await?);
        let filter: Option<FileFilter> = (agent_visible.is_some() || !chat_files.is_empty()).then(|| {
            let (test, shown, chat_files) = (agent_visible.clone(), Arc::clone(&shown), Arc::clone(&chat_files));
            Arc::new(move |file: &Value| {
                !is_one_of(file, &chat_files)
                    && test.as_ref().is_none_or(|test| visible_file(file, test(agent_of(file)), &shown).is_some())
            }) as FileFilter
        });
        let usage = match views.storage {
            Some(storage) => storage.usage(Value::Object(body), filter).await,
            None => app.call(channel, Value::Object(body)).await,
        }
        .map_err(storage_failure)?;
        let mut usage = usage;
        if let Some(files) = usage.get_mut("files").and_then(Value::as_array_mut) {
            files.retain(|file| !is_one_of(file, &chat_files));
        }
        let mut shown_usage = visible_storage(usage, agent_visible.as_ref(), &shown);
        if !admin && let Some(fields) = shown_usage.as_object_mut() {
            fields.insert("freeBytes".into(), Value::Null);
            if !one_agent {
                fields.insert("breakdown".into(), json!([]));
            }
        }
        return Ok(Some(RouteAnswer::Json(200, shown_usage)));
    }
    app.call(channel, Value::Object(body)).await.map_err(storage_failure)?;
    Ok(Some(RouteAnswer::Json(200, json!({}))))
}
