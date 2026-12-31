use std::sync::Arc;
use std::time::Duration;

use codebot_team::auth::TeamRole;
use codebot_team::error::HttpError;
use codebot_team::host::{IDENTIFIER_LIMIT, nullable_string, string_field};
use serde_json::{Map, Value, json};

use super::agent_view::AgentView;
use super::browser::{TeamBrowser, open_page};
use super::{RouteAnswer, RouteRequest, ServiceFailure};
use crate::ports::BoxFuture;
use crate::remote_tools::{OpenTerminal, RemoteTools, ToolAction, ToolsError};
use crate::texts::text;

pub const TERMINALS_CAPABILITY: &str = "remote-terminals-v1";
pub const DEV_SERVERS_CAPABILITY: &str = "remote-dev-servers-v1";

const PATH_LIMIT: usize = 4_096;
const COMMAND_LIMIT: usize = 4_000;
const NAME_LIMIT: usize = 80;
const PAGE_LIMIT: usize = 2_000;

pub struct StartedServer {
    pub server: Value,
    pub new: bool,
}

pub trait TeamDevServers: Send + Sync {
    fn list(&self) -> Vec<Value>;
    fn start(&self, input: Value, person: Option<String>) -> BoxFuture<'_, Result<StartedServer, ServiceFailure>>;
    fn stop<'a>(&'a self, id: &'a str) -> BoxFuture<'a, Result<Value, ServiceFailure>>;
    fn restart<'a>(&'a self, id: &'a str, person: Option<String>) -> BoxFuture<'a, Result<Value, ServiceFailure>>;
    fn remove<'a>(&'a self, id: &'a str) -> BoxFuture<'a, Result<(), ServiceFailure>>;
    fn logs(&self, id: &str) -> Result<String, ServiceFailure>;
    fn set_path(&self, id: &str, path: &str) -> Result<Value, ServiceFailure>;
    fn scripts<'a>(&'a self, folder: &'a str) -> BoxFuture<'a, Result<Value, ServiceFailure>>;
    fn save_scripts<'a>(&'a self, folder: &'a str, scripts: Value) -> BoxFuture<'a, Result<Value, ServiceFailure>>;
    fn starters(&self) -> Vec<String>;
    fn stop_started_by(&self, member_id: &str);
}

fn refused(error: ToolsError) -> HttpError {
    let (status, key) = match error {
        ToolsError::Forbidden => (403, "error.team.remoteToolsForbidden"),
        ToolsError::Closed => (404, "error.team.terminalClosed"),
        ToolsError::TooMany => (409, "error.team.terminalLimit"),
        ToolsError::InputOrder => (409, "error.team.terminalInputOrder"),
        ToolsError::InputFull => (409, "error.team.terminalInputFull"),
        ToolsError::InputTooLong => (413, "error.team.terminalInputFull"),
        ToolsError::NoFolder => (400, "error.team.terminalNoFolder"),
        ToolsError::Failed => (500, "error.team.terminalFailed"),
    };
    HttpError::new(status, text(key))
}

fn whole(body: &Map<String, Value>, key: &str) -> Result<u64, HttpError> {
    body.get(key).and_then(Value::as_u64).ok_or_else(|| HttpError::new(400, format!("{key} is required.")))
}

fn failure(failure: ServiceFailure) -> HttpError {
    failure.any_text(400)
}

fn done() -> Value {
    json!({})
}

pub async fn route_terminals(request: &RouteRequest<'_>, tools: Option<&Arc<RemoteTools>>) -> Result<Option<RouteAnswer>, HttpError> {
    let Some(operation) = request.path.strip_prefix("/v1/terminals/").filter(|_| request.method == "POST") else {
        return Ok(None);
    };
    if !matches!(operation, "open" | "list" | "output" | "input" | "resize" | "close") {
        return Ok(None);
    }
    let Some(tools) = tools.filter(|_| request.has(TERMINALS_CAPABILITY)) else {
        return Err(HttpError::new(400, text("error.team.remoteTerminalsUnsupported")));
    };
    let member = request.member;
    tools.require(member).map_err(refused)?;
    let session = request.session_id().ok_or_else(|| refused(ToolsError::Forbidden))?;
    let body = request.body()?;
    let id = || string_field(&body, "id", false, IDENTIFIER_LIMIT);
    let answer = match operation {
        "list" => tools.list(member, session),
        "open" => {
            let input = OpenTerminal {
                key: string_field(&body, "key", false, IDENTIFIER_LIMIT)?,
                cwd: nullable_string(&body, "cwd", PATH_LIMIT)?,
                cols: whole(&body, "cols")?,
                rows: whole(&body, "rows")?,
            };
            let (tools, member, session) = (Arc::clone(tools), member.clone(), session.to_owned());
            tokio::task::spawn_blocking(move || tools.open(&member, &session, &input)).await.unwrap_or(Err(ToolsError::Failed))
        }
        "output" => {
            let wait = Duration::from_millis(whole(&body, "waitMs")?);
            tools.read(member, session, &id()?, whole(&body, "after")?, wait).await
        }
        "input" => {
            let data = body.get("data").and_then(Value::as_str).ok_or_else(|| HttpError::new(400, "data is required."))?;
            tools.write(member, session, &id()?, whole(&body, "sequence")?, data)
        }
        "resize" => {
            tools.resize(member, session, &id()?, whole(&body, "cols")?, whole(&body, "rows")?).map(|()| done())
        }
        _ => tools.close(member, session, &id()?).map(|()| done()),
    };
    Ok(Some(RouteAnswer::Json(200, answer.map_err(refused)?)))
}

fn wire_server(server: &Value) -> Value {
    let exit = server.get("exitCode").and_then(Value::as_i64).map(|code| if code < 0 { code & 0xffff_ffff } else { code });
    let mut wire = server.clone();
    wire["exitCode"] = json!(exit);
    wire
}

fn page_url(server: &Value, port: u64) -> Option<String> {
    let used = server.get("ports").and_then(Value::as_array)?.iter().any(|known| known.as_u64() == Some(port));
    let path = server.get("path").and_then(Value::as_str).filter(|path| path.starts_with('/')).unwrap_or("/");
    used.then(|| format!("http://localhost:{port}{path}"))
}

pub async fn route_dev_servers(
    request: &RouteRequest<'_>,
    tools: Option<&Arc<RemoteTools>>,
    servers: Option<&Arc<dyn TeamDevServers>>,
    browser: Option<&Arc<dyn TeamBrowser>>,
    view: &AgentView,
) -> Result<Option<RouteAnswer>, HttpError> {
    let Some(operation) = request.path.strip_prefix("/v1/dev-servers/").filter(|_| request.method == "POST") else {
        return Ok(None);
    };
    if !matches!(
        operation,
        "list" | "start" | "stop" | "restart" | "remove" | "logs" | "set-path" | "open" | "scripts" | "scripts/save"
    ) {
        return Ok(None);
    }
    let (Some(tools), Some(servers), true) = (tools, servers, request.has(DEV_SERVERS_CAPABILITY)) else {
        return Err(HttpError::new(400, text("error.team.remoteDevServersUnsupported")));
    };
    tools.require(request.member).map_err(refused)?;
    let body = request.body()?;
    let member = request.member;
    let person = || (member.role != TeamRole::Owner).then(|| member.id.clone());
    let id = || string_field(&body, "id", false, IDENTIFIER_LIMIT);
    let folder = || string_field(&body, "folder", false, PATH_LIMIT);
    let answer = match operation {
        "list" => json!({ "servers": servers.list().iter().map(wire_server).collect::<Vec<_>>() }),
        "start" => {
            let input = json!({
                "cwd": string_field(&body, "cwd", false, PATH_LIMIT)?,
                "command": string_field(&body, "command", false, COMMAND_LIMIT)?,
                "name": nullable_string(&body, "name", NAME_LIMIT)?,
                "scriptId": nullable_string(&body, "scriptId", IDENTIFIER_LIMIT)?,
            });
            let started = servers.start(input, person()).await.map_err(failure)?;
            if started.new {
                tools.record(ToolAction::DevServerStarted, member);
            }
            tools.require(member).map_err(refused)?;
            wire_server(&started.server)
        }
        "stop" => wire_server(&servers.stop(&id()?).await.map_err(failure)?),
        "restart" => {
            let server = servers.restart(&id()?, person()).await.map_err(failure)?;
            tools.record(ToolAction::DevServerRestarted, member);
            tools.require(member).map_err(refused)?;
            wire_server(&server)
        }
        "remove" => {
            servers.remove(&id()?).await.map_err(failure)?;
            done()
        }
        "logs" => {
            let id = id()?;
            let text = servers.logs(&id).map_err(failure)?;
            json!({ "id": id, "text": text })
        }
        "set-path" => {
            let path = string_field(&body, "path", true, PAGE_LIMIT)?;
            wire_server(&servers.set_path(&id()?, &path).map_err(failure)?)
        }
        "open" => {
            let (id, port) = (id()?, whole(&body, "port")?);
            let known = servers.list().into_iter().find(|server| server["id"] == id.as_str());
            let url = known
                .and_then(|server| page_url(&server, port))
                .ok_or_else(|| HttpError::new(400, text("error.team.devServerPortUnknown")))?;
            let browser = browser.ok_or_else(|| HttpError::new(409, text("error.team.devServerNoBrowser")))?;
            let agent = nullable_string(&body, "agentId", IDENTIFIER_LIMIT)?;
            let thread = nullable_string(&body, "threadId", IDENTIFIER_LIMIT)?;
            json!({ "tabId": open_page(browser, view, url, agent, thread).await? })
        }
        "scripts" => servers.scripts(&folder()?).await.map_err(failure)?,
        _ => {
            let scripts = body.get("scripts").cloned().unwrap_or(Value::Null);
            let saved = servers.save_scripts(&folder()?, scripts).await.map_err(failure)?;
            tools.record(ToolAction::ScriptsSaved, member);
            saved
        }
    };
    Ok(Some(RouteAnswer::Json(200, answer)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_page_has_a_port_of_the_dev_server_and_the_address_of_this_computer() {
        let server = json!({ "id": "dev-1", "ports": [5173], "path": "/plan/" });
        assert_eq!(page_url(&server, 5173).as_deref(), Some("http://localhost:5173/plan/"));
        assert_eq!(page_url(&server, 22), None);
        assert_eq!(page_url(&json!({ "ports": [80], "path": "@evil.example/" }), 80).as_deref(), Some("http://localhost:80/"));
        assert_eq!(page_url(&json!({ "ports": [80], "path": null }), 80).as_deref(), Some("http://localhost:80/"));
        assert_eq!(page_url(&json!({}), 80), None);
    }
}
