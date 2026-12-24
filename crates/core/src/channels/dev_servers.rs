use super::{Context, Group};
use codebot_agent_host::dev_servers::{Launch, STATE_FILE, dev_servers};
use codebot_bridge::protocol::RpcError;
use codebot_bridge::server::Registry;
use serde_json::{Value, json};
use std::sync::Arc;

pub const GROUP: Group = Group {
    name: "devServers",
    requests: &[
        "dev-servers:list",
        "dev-servers:start",
        "dev-servers:stop",
        "dev-servers:restart",
        "dev-servers:remove",
        "dev-servers:logs",
        "dev-servers:stop-folder",
        "dev-servers:set-path",
    ],
    remote: &[],
    events: &["dev-servers:changed", "dev-servers:output"],
    register,
};

const SHUTDOWN_ORDER: f64 = 22.6;
const MAX_LOG_BYTES: u64 = 512 * 1024;

fn text<'a>(params: &'a Value, key: &str) -> Option<&'a str> {
    params.get(key).and_then(Value::as_str).filter(|value| !value.is_empty())
}

fn required<'a>(params: &'a Value, key: &str) -> Result<&'a str, RpcError> {
    text(params, key).ok_or_else(|| RpcError::invalid_params(format!("{key} is missing.")))
}

fn register(registry: &mut Registry, context: &Context) {
    let emitter = context.clone();
    dev_servers().set_emitter(Arc::new(move |event: &str, value: Value| emitter.emit(event, value)));
    dev_servers().restore(context.user_data.join(STATE_FILE));
    context.on_shutdown(SHUTDOWN_ORDER, "the dev servers", || async { dev_servers().stop_all().await });
    registry.register("dev-servers:list", |call| async move {
        Ok(Value::Array(dev_servers().list(text(&call.params, "cwd"))))
    });
    registry.register("dev-servers:start", |call| async move {
        let params = &call.params;
        let launch = Launch {
            name: text(params, "name").unwrap_or_default().to_string(),
            command: required(params, "command")?.to_string(),
            cwd: required(params, "cwd")?.to_string(),
            agent_id: None,
            script_id: text(params, "scriptId").map(str::to_string),
            path: None,
            confinement: None,
        };
        dev_servers().start(launch).await.map_err(RpcError::internal)
    });
    registry.register("dev-servers:stop", |call| async move {
        dev_servers().stop(required(&call.params, "id")?).await.map_err(RpcError::internal)
    });
    registry.register("dev-servers:restart", |call| async move {
        dev_servers().restart(required(&call.params, "id")?).await.map_err(RpcError::internal)
    });
    registry.register("dev-servers:remove", |call| async move {
        dev_servers().remove(required(&call.params, "id")?).await.map_err(RpcError::internal)?;
        Ok(Value::Null)
    });
    registry.register("dev-servers:logs", |call| async move {
        let id = required(&call.params, "id")?;
        let limit = call.params.get("maxBytes").and_then(Value::as_u64).unwrap_or(MAX_LOG_BYTES).min(MAX_LOG_BYTES);
        let text = dev_servers()
            .logs(id, usize::try_from(limit).ok())
            .ok_or_else(|| RpcError::internal(format!("There is no dev server {id}.")))?;
        Ok(json!({ "id": id, "text": text }))
    });
    registry.register("dev-servers:stop-folder", |call| async move {
        dev_servers().stop_folder(required(&call.params, "cwd")?).await;
        Ok(Value::Null)
    });
    registry.register("dev-servers:set-path", |call| async move {
        let id = required(&call.params, "id")?;
        let path = call.params.get("path").and_then(Value::as_str).unwrap_or_default();
        dev_servers().set_path(id, path).map_err(RpcError::invalid_params)
    });
}
