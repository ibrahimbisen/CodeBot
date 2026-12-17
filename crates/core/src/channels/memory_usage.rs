use super::{Context, Group};
use codebot_bridge::protocol::RpcError;
use codebot_bridge::server::Registry;
use serde_json::{Value, json};

pub const GROUP: Group = Group {
    name: "memoryUsage",
    requests: &["memory-usage:read", "memory-usage:report"],
    remote: &[],
    events: &[],
    register,
};

const LONGEST_HOURS: i64 = 7 * 24;

fn register(registry: &mut Registry, context: &Context) {
    let reader = context.clone();
    registry.register("memory-usage:read", move |call| {
        let tracker = crate::memory_usage::shared(&reader);
        async move {
            let hours = call.params.get("hours").and_then(Value::as_i64).unwrap_or(1).clamp(1, LONGEST_HOURS);
            tracker.read(hours).await.map_err(RpcError::internal)
        }
    });
    let reporter = context.clone();
    registry.register("memory-usage:report", move |_call| {
        let tracker = crate::memory_usage::shared(&reporter);
        async move { tracker.report().await.map(|text| json!({ "text": text })).map_err(RpcError::internal) }
    });
}
