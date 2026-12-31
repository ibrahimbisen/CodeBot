use std::sync::Arc;

use super::{Context, Group};
use crate::agent_groups::inputs::{LOCAL_SERVER_ID, agent_request};
use codebot_agent_host::dev_servers::{Launch, dev_servers};
use codebot_agent_host::project_scripts;
use codebot_app_services::servers::RemoteRequestInit;
use codebot_bridge::protocol::RpcError;
use codebot_bridge::server::Registry;
use codebot_host::api_routes::ServiceFailure;
use codebot_host::api_routes::remote_tools::{DEV_SERVERS_CAPABILITY, StartedServer, TERMINALS_CAPABILITY, TeamDevServers};
use codebot_host::ports::BoxFuture;
use codebot_host::remote_tools::{RemoteTools, parse_policy};
use codebot_host::texts::text;
use serde_json::{Value, json};

pub const GROUP: Group = Group {
    name: "remoteTools",
    requests: &[
        "remote-tools:get-policy",
        "remote-tools:set-policy",
        "remote-tools:open-terminal",
        "remote-tools:list-terminals",
        "remote-tools:read-terminal",
        "remote-tools:write-terminal",
        "remote-tools:resize-terminal",
        "remote-tools:close-terminal",
        "remote-tools:list-dev-servers",
        "remote-tools:start-dev-server",
        "remote-tools:stop-dev-server",
        "remote-tools:restart-dev-server",
        "remote-tools:remove-dev-server",
        "remote-tools:dev-server-logs",
        "remote-tools:set-dev-server-path",
        "remote-tools:open-dev-server",
        "remote-tools:get-scripts",
        "remote-tools:save-scripts",
    ],
    remote: &[
        "remote-tools:open-terminal",
        "remote-tools:list-terminals",
        "remote-tools:read-terminal",
        "remote-tools:write-terminal",
        "remote-tools:resize-terminal",
        "remote-tools:close-terminal",
        "remote-tools:list-dev-servers",
        "remote-tools:start-dev-server",
        "remote-tools:stop-dev-server",
        "remote-tools:restart-dev-server",
        "remote-tools:remove-dev-server",
        "remote-tools:dev-server-logs",
        "remote-tools:set-dev-server-path",
        "remote-tools:open-dev-server",
        "remote-tools:get-scripts",
        "remote-tools:save-scripts",
    ],
    events: &[],
    register,
};

const SHUTDOWN_ORDER: f64 = 22.7;
const LOG_BYTES: usize = 64 * 1024;

struct Route {
    channel: &'static str,
    capability: &'static str,
    path: &'static str,
    answers: bool,
}

const fn terminal(channel: &'static str, path: &'static str, answers: bool) -> Route {
    Route { channel, capability: TERMINALS_CAPABILITY, path, answers }
}

const fn dev_server(channel: &'static str, path: &'static str, answers: bool) -> Route {
    Route { channel, capability: DEV_SERVERS_CAPABILITY, path, answers }
}

const ROUTES: &[Route] = &[
    terminal("remote-tools:open-terminal", "/v1/terminals/open", true),
    terminal("remote-tools:list-terminals", "/v1/terminals/list", true),
    terminal("remote-tools:read-terminal", "/v1/terminals/output", true),
    terminal("remote-tools:write-terminal", "/v1/terminals/input", true),
    terminal("remote-tools:resize-terminal", "/v1/terminals/resize", false),
    terminal("remote-tools:close-terminal", "/v1/terminals/close", false),
    dev_server("remote-tools:list-dev-servers", "/v1/dev-servers/list", true),
    dev_server("remote-tools:start-dev-server", "/v1/dev-servers/start", true),
    dev_server("remote-tools:stop-dev-server", "/v1/dev-servers/stop", true),
    dev_server("remote-tools:restart-dev-server", "/v1/dev-servers/restart", true),
    dev_server("remote-tools:remove-dev-server", "/v1/dev-servers/remove", false),
    dev_server("remote-tools:dev-server-logs", "/v1/dev-servers/logs", true),
    dev_server("remote-tools:set-dev-server-path", "/v1/dev-servers/set-path", true),
    dev_server("remote-tools:open-dev-server", "/v1/dev-servers/open", true),
    dev_server("remote-tools:get-scripts", "/v1/dev-servers/scripts", true),
    dev_server("remote-tools:save-scripts", "/v1/dev-servers/scripts/save", true),
];

struct AppRemoteTools(Arc<RemoteTools>);

pub fn remote_tools(context: &Context) -> Arc<RemoteTools> {
    let shared = context.shared(|context| {
        let tools = RemoteTools::new(&context.user_data);
        let ending = Arc::clone(&tools);
        context.on_shutdown(SHUTDOWN_ORDER, "the terminals of other devices", move || async move {
            let _ = tokio::task::spawn_blocking(move || ending.end_all().wait()).await;
        });
        AppRemoteTools(tools)
    });
    Arc::clone(&shared.0)
}

fn unsupported(capability: &str) -> RpcError {
    RpcError::internal(text(if capability == TERMINALS_CAPABILITY {
        "error.team.remoteTerminalsUnsupported"
    } else {
        "error.team.remoteDevServersUnsupported"
    }))
}

async fn ask(context: &Context, route: &Route, params: &Value) -> Result<Value, RpcError> {
    let (server, payload) = agent_request(params, |payload| Ok(payload.clone())).map_err(RpcError::invalid_params)?;
    if server == LOCAL_SERVER_ID {
        return Err(unsupported(route.capability));
    }
    let servers = context.services.servers();
    if !servers.supports_capability(&server, route.capability).await {
        return Err(unsupported(route.capability));
    }
    let body = if payload.is_null() { json!({}) } else { payload };
    let answer = servers.request_decoded(&server, route.path, RemoteRequestInit::post(body), |value| Ok(value.clone())).await?;
    Ok(if route.answers { answer } else { Value::Null })
}

fn register(registry: &mut Registry, context: &Context) {
    let tools = remote_tools(context);
    registry.register("remote-tools:get-policy", move |_call| {
        let tools = Arc::clone(&tools);
        async move { tools.policy().map_err(|error| RpcError::internal(error.message)) }
    });
    let tools = remote_tools(context);
    registry.register("remote-tools:set-policy", move |call| {
        let tools = Arc::clone(&tools);
        async move {
            let policy = parse_policy(&call.params).ok_or_else(|| RpcError::invalid_params("Invalid remote tools policy."))?;
            tools.set_policy(policy).map_err(|error| RpcError::internal(error.message))
        }
    });
    for route in ROUTES {
        let context = context.clone();
        registry.register(route.channel, move |call| {
            let context = context.clone();
            async move { ask(&context, route, &call.params).await }
        });
    }
}

pub struct AppDevServers;

fn unknown(id: &str) -> ServiceFailure {
    ServiceFailure::Failed(format!("There is no dev server {id}."))
}

fn optional(input: &Value, key: &str) -> Option<String> {
    input.get(key).and_then(Value::as_str).filter(|value| !value.is_empty()).map(str::to_string)
}

impl TeamDevServers for AppDevServers {
    fn list(&self) -> Vec<Value> {
        dev_servers().list(None)
    }

    fn start(&self, input: Value, person: Option<String>) -> BoxFuture<'_, Result<StartedServer, ServiceFailure>> {
        Box::pin(async move {
            let launch = Launch {
                name: optional(&input, "name").unwrap_or_default(),
                command: optional(&input, "command").unwrap_or_default(),
                cwd: optional(&input, "cwd").unwrap_or_default(),
                agent_id: None,
                script_id: optional(&input, "scriptId"),
                path: None,
                confinement: None,
            };
            let (server, new) = dev_servers().start_for(launch, person).await.map_err(ServiceFailure::Failed)?;
            Ok(StartedServer { server, new })
        })
    }

    fn stop<'a>(&'a self, id: &'a str) -> BoxFuture<'a, Result<Value, ServiceFailure>> {
        Box::pin(async move { dev_servers().stop(id).await.map_err(ServiceFailure::Failed) })
    }

    fn restart<'a>(&'a self, id: &'a str, person: Option<String>) -> BoxFuture<'a, Result<Value, ServiceFailure>> {
        Box::pin(async move { dev_servers().restart_for(id, person).await.map_err(ServiceFailure::Failed) })
    }

    fn remove<'a>(&'a self, id: &'a str) -> BoxFuture<'a, Result<(), ServiceFailure>> {
        Box::pin(async move { dev_servers().remove(id).await.map_err(ServiceFailure::Failed) })
    }

    fn logs(&self, id: &str) -> Result<String, ServiceFailure> {
        dev_servers().logs(id, Some(LOG_BYTES)).ok_or_else(|| unknown(id))
    }

    fn set_path(&self, id: &str, path: &str) -> Result<Value, ServiceFailure> {
        dev_servers().set_path(id, path).map_err(ServiceFailure::Failed)
    }

    fn scripts<'a>(&'a self, folder: &'a str) -> BoxFuture<'a, Result<Value, ServiceFailure>> {
        let folder = folder.to_string();
        Box::pin(async move { blocking(move || project_scripts::read(&folder)).await })
    }

    fn save_scripts<'a>(&'a self, folder: &'a str, scripts: Value) -> BoxFuture<'a, Result<Value, ServiceFailure>> {
        let folder = folder.to_string();
        Box::pin(async move { blocking(move || project_scripts::save(&folder, &scripts)).await })
    }

    fn starters(&self) -> Vec<String> {
        dev_servers().starters()
    }

    fn stop_started_by(&self, member_id: &str) {
        let Ok(runtime) = tokio::runtime::Handle::try_current() else { return };
        for id in dev_servers().started_by(member_id) {
            runtime.spawn(async move {
                if let Err(error) = dev_servers().stop(&id).await {
                    tracing::warn!(%error, "A dev server of a person without access did not stop.");
                }
            });
        }
    }
}

async fn blocking(work: impl FnOnce() -> Result<Value, String> + Send + 'static) -> Result<Value, ServiceFailure> {
    tokio::task::spawn_blocking(work)
        .await
        .map_err(|error| ServiceFailure::Failed(error.to_string()))?
        .map_err(ServiceFailure::Failed)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_channel_of_another_server_has_a_route() {
        let routed: Vec<&str> = ROUTES.iter().map(|route| route.channel).collect();
        assert_eq!(routed, GROUP.remote);
        assert_eq!(GROUP.requests[2..], *GROUP.remote);
    }
}
