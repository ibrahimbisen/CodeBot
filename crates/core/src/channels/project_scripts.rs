use super::{Context, Group};
use codebot_agent_host::project_scripts;
use codebot_bridge::protocol::RpcError;
use codebot_bridge::server::Registry;
use serde_json::Value;

pub const GROUP: Group = Group {
    name: "projectScripts",
    requests: &["project-scripts:get", "project-scripts:save"],
    remote: &[],
    events: &[],
    register,
};

fn folder(params: &Value) -> Result<String, RpcError> {
    params
        .get("folder")
        .and_then(Value::as_str)
        .filter(|folder| !folder.is_empty())
        .map(str::to_string)
        .ok_or_else(|| RpcError::invalid_params("folder is missing."))
}

fn register(registry: &mut Registry, _context: &Context) {
    registry.register("project-scripts:get", |call| async move {
        let folder = folder(&call.params)?;
        tokio::task::spawn_blocking(move || project_scripts::read(&folder))
            .await
            .map_err(|error| RpcError::internal(error.to_string()))?
            .map_err(RpcError::internal)
    });
    registry.register("project-scripts:save", |call| async move {
        let folder = folder(&call.params)?;
        let scripts = call.params.get("scripts").cloned().unwrap_or(Value::Null);
        tokio::task::spawn_blocking(move || project_scripts::save(&folder, &scripts))
            .await
            .map_err(|error| RpcError::internal(error.to_string()))?
            .map_err(RpcError::internal)
    });
}
