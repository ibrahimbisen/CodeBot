use super::{Context, Group};
use codebot_agent_host::claude_settings;
use codebot_bridge::protocol::RpcError;
use codebot_bridge::server::Registry;
use serde_json::Value;

pub const GROUP: Group = Group {
    name: "claudeSettings",
    requests: &[
        "claude-settings:get",
        "claude-settings:plugins",
        "claude-settings:save-hook",
        "claude-settings:remove-hook",
        "claude-settings:set-value",
        "claude-settings:set-plugin-enabled",
        "claude-settings:plugin-command",
        "claude-settings:save-file",
        "claude-settings:delete-file",
    ],
    remote: &[],
    events: &[],
    register,
};

fn project(params: &Value) -> Option<String> {
    params.get("projectFolder").and_then(Value::as_str).filter(|folder| !folder.is_empty()).map(str::to_string)
}

async fn blocking<T: Send + 'static>(work: impl FnOnce() -> Result<T, String> + Send + 'static) -> Result<T, RpcError> {
    tokio::task::spawn_blocking(work).await.map_err(|error| RpcError::internal(error.to_string()))?.map_err(RpcError::internal)
}

fn register(registry: &mut Registry, _context: &Context) {
    registry.register("claude-settings:get", |call| async move {
        let folder = project(&call.params);
        blocking(move || Ok(claude_settings::overview(folder.as_deref()))).await
    });
    registry.register("claude-settings:plugins", |call| async move {
        Ok(claude_settings::plugins(project(&call.params).as_deref()).await)
    });
    registry.register("claude-settings:save-hook", |call| async move {
        let params = call.params.clone();
        blocking(move || claude_settings::save_hook(&params).map(|()| Value::Null)).await
    });
    registry.register("claude-settings:remove-hook", |call| async move {
        let params = call.params.clone();
        blocking(move || claude_settings::remove_hook(&params).map(|()| Value::Null)).await
    });
    registry.register("claude-settings:set-value", |call| async move {
        let params = call.params.clone();
        blocking(move || claude_settings::set_value(&params).map(|()| Value::Null)).await
    });
    registry.register("claude-settings:set-plugin-enabled", |call| async move {
        let params = call.params.clone();
        blocking(move || claude_settings::set_plugin_enabled(&params).map(|()| Value::Null)).await
    });
    registry.register("claude-settings:plugin-command", |call| async move {
        claude_settings::plugin_command(&call.params).await.map_err(RpcError::internal)
    });
    registry.register("claude-settings:save-file", |call| async move {
        let params = call.params.clone();
        blocking(move || claude_settings::save_file(&params).map(|()| Value::Null)).await
    });
    registry.register("claude-settings:delete-file", |call| async move {
        let params = call.params.clone();
        blocking(move || claude_settings::delete_file(&params).map(|()| Value::Null)).await
    });
}
