//! `acpRegistry` (`IPC_ENDPOINTS.acpRegistry`), owner CLIENT. Electron: `src/main/ipc/acp-registry-handlers.ts` over
//! `src/main/acp-registry.ts`.
//!
//! All six channels, local and remote. The local ones run on [`service::AcpRegistry`] (the records of
//! `<userData>/acp-registry/installed.json`, the catalog download, install, cancel, remove; the parity test replays
//! `tests/fixtures/client-b-acp-registry.json`, recorded from the TypeScript class).
//!
//! `remove` stops the ACP runtime first, as `withRuntimeRemoval` does: `ProviderRuntime::with_custom_agent_runtime_removal`
//! of the agent host (a busy runtime refuses with the `registryRemoveBusy` text).
//!
//! One difference: a records file that is not JSON fails with the `registryInvalid` text here; Electron shows the
//! `JSON.parse` error text.
//!
//! How to add a channel: `crates/tauri-shell/tools/tauri-ipc.md`, "How to add a channel".
pub mod catalog;
pub mod prepare;
pub mod service;
#[cfg(test)]
mod parity;

use self::service::{AcpRegistry, Agents, Boxed};
use super::custom_agents::custom_agents;
use super::{Context, Group};
use crate::agent_groups::inputs::{self, LOCAL_SERVER_ID};
use crate::prefs::files::{self, Text};
use codebot_app_services::RemoteRequestInit;
use codebot_bridge::protocol::RpcError;
use codebot_bridge::server::Registry;
use serde_json::{Value, json};
use std::sync::Arc;

pub const GROUP: Group = Group {
    name: "acpRegistry",
    requests: &[
        "acp-registry:search",
        "acp-registry:installed",
        "acp-registry:status",
        "acp-registry:install",
        "acp-registry:cancel",
        "acp-registry:remove",
    ],
    remote: &[
        "acp-registry:search",
        "acp-registry:installed",
        "acp-registry:status",
        "acp-registry:install",
        "acp-registry:cancel",
        "acp-registry:remove",
    ],
    events: &[],
    register,
};

/// `ACP_REGISTRY_CAPABILITY` and `ACP_REGISTRY_ROUTES`.
pub const CAPABILITY: &str = "acp-registry-v1";
pub const ROUTE_SEARCH: &str = "/v1/admin/acp-registry/search";
pub const ROUTE_INSTALL: &str = "/v1/admin/acp-registry/install";
pub const ROUTE_CANCEL: &str = "/v1/admin/acp-registry/cancel";
pub const ROUTE_REMOVE: &str = "/v1/admin/acp-registry/remove";
pub const ROUTE_INSTALLED: &str = "/v1/admin/acp-registry/installed";
pub const ROUTE_STATUS: &str = "/v1/admin/acp-registry/status";
const DISTRIBUTIONS: &[&str] = &["binary", "npx", "uvx"];

pub mod text {
    /// `error.provider.registryUnavailable`.
    pub const UNAVAILABLE: &str = "The ACP registry is not available. Try again.";
    /// `error.provider.registryInvalid`.
    pub const INVALID: &str = "The ACP registry returned invalid data.";
}

fn register(registry: &mut Registry, context: &Context) {
    for channel in GROUP.requests {
        let context = context.clone();
        registry.register(channel, move |call| {
            let context = context.clone();
            async move { handle(&context, channel, &call.params).await }
        });
    }
}

fn plain(message: impl Into<String>) -> RpcError {
    RpcError::from(crate::agent_groups::Failure::plain(message))
}

fn bounded(value: Option<&Value>, max: usize) -> bool {
    value.and_then(Value::as_str).is_some_and(|text| text.encode_utf16().count() <= max)
}

fn string(value: Option<&Value>) -> bool {
    value.is_some_and(Value::is_string)
}

/// `/^[a-f0-9-]{36}$/u`.
fn is_generation(value: Option<&Value>) -> bool {
    value
        .and_then(Value::as_str)
        .is_some_and(|text| text.len() == 36 && text.bytes().all(|c| matches!(c, b'a'..=b'f' | b'0'..=b'9' | b'-')))
}

/// The `Installed` schema of `acp-registry.ts`.
fn is_record(value: &Value) -> bool {
    value.as_object().is_some_and(|record| {
        string(record.get("registryId"))
            && string(record.get("customAgentId"))
            && string(record.get("version"))
            && record.get("distribution").and_then(Value::as_str).is_some_and(|kind| DISTRIBUTIONS.contains(&kind))
            && record.get("removed").is_none_or(Value::is_boolean)
            && is_generation(record.get("generation"))
            && string(record.get("command"))
    })
}

/// `#records()` over the read file.
pub fn records(read: Text) -> Result<Vec<Value>, String> {
    match read {
        Text::Missing => Ok(Vec::new()),
        Text::Failed(failure) => Err(failure.to_string()),
        Text::Read(text) => match files::parse_json(&text) {
            Some(Value::Array(records)) if records.iter().all(is_record) => Ok(records),
            _ => Err(text::INVALID.to_owned()),
        },
    }
}

/// `listInstalled()`: the records not removed whose custom agent still runs the recorded command.
pub fn installed(records: &[Value], agents: &[Value]) -> Value {
    let list: Vec<Value> = records
        .iter()
        .filter(|record| {
            record.get("removed") != Some(&json!(true))
                && agents.iter().any(|agent| agent["id"] == record["customAgentId"] && agent["command"] == record["command"])
        })
        .map(|record| {
            json!({
                "registryId": record["registryId"],
                "customAgentId": record["customAgentId"],
                "version": record["version"],
                "distribution": record["distribution"],
            })
        })
        .collect();
    Value::Array(list)
}

/// `isAcpRegistryInstallation`.
fn is_installation(value: &Value) -> bool {
    value.as_object().is_some_and(|entry| {
        bounded(entry.get("registryId"), 128)
            && entry.get("customAgentId").and_then(Value::as_str).is_some_and(codebot_services::custom_agents::is_custom_agent_id)
            && bounded(entry.get("version"), 128)
            && entry.get("distribution").and_then(Value::as_str).is_some_and(|kind| DISTRIBUTIONS.contains(&kind))
    })
}

/// `isAcpRegistryOperation`.
fn is_operation(value: &Value) -> bool {
    value.as_object().is_some_and(|entry| {
        bounded(entry.get("registryId"), 128)
            && matches!(entry.get("state").and_then(Value::as_str), Some("installing" | "failed"))
            && (matches!(entry.get("message"), Some(Value::Null)) || bounded(entry.get("message"), 2048))
    })
}

fn list_of(value: &Value, label: &str, guard: fn(&Value) -> bool) -> Result<Value, String> {
    match value.as_array() {
        Some(list) if list.len() <= 4096 && list.iter().all(guard) => Ok(value.clone()),
        _ => Err(format!("Invalid registry {label}.")),
    }
}

/// `decodeRegistryInstallations`.
pub fn decode_installations(value: &Value) -> Result<Value, String> {
    list_of(value, "installations", is_installation)
}

/// `decodeRegistryOperations`.
pub fn decode_operations(value: &Value) -> Result<Value, String> {
    list_of(value, "operations", is_operation)
}

async fn remote(
    context: &Context,
    server: &str,
    route: &str,
    decode: codebot_app_services::servers::Decoder,
) -> Result<Value, RpcError> {
    remote_with(context, server, route, decode, json!({})).await
}

/// `isAcpRegistryEntry` (the fields the renderer reads).
fn is_entry(value: &Value) -> bool {
    value.as_object().is_some_and(|entry| {
        bounded(entry.get("id"), 128)
            && bounded(entry.get("name"), 160)
            && bounded(entry.get("version"), 128)
            && bounded(entry.get("description"), 4096)
            && (matches!(entry.get("website"), Some(Value::Null)) || bounded(entry.get("website"), 2048))
            && (matches!(entry.get("license"), Some(Value::Null)) || bounded(entry.get("license"), 128))
            && entry.get("distributions").and_then(Value::as_array).is_some_and(|list| {
                list.iter().all(|kind| kind.as_str().is_some_and(|kind| DISTRIBUTIONS.contains(&kind)))
            })
            && (matches!(entry.get("installedVersion"), Some(Value::Null)) || bounded(entry.get("installedVersion"), 128))
            && match entry.get("customAgentId") {
                Some(Value::Null) => true,
                Some(Value::String(id)) => codebot_services::custom_agents::is_custom_agent_id(id),
                _ => false,
            }
    })
}

/// `decodeRegistryEntries`.
pub fn decode_entries(value: &Value) -> Result<Value, String> {
    match value.as_array() {
        Some(list) if list.len() <= 4096 && list.iter().all(is_entry) => Ok(value.clone()),
        _ => Err("Invalid registry response.".to_owned()),
    }
}

/// `decodeRegistryInstallResult`.
pub fn decode_install_result(value: &Value) -> Result<Value, String> {
    if codebot_app_catalog::custom_agents::is_custom_agent_result(value) {
        Ok(value.clone())
    } else {
        Err("Invalid registry installation response.".to_owned())
    }
}

/// `acceptEmpty`.
fn accept_empty(_: &Value) -> Result<Value, String> {
    Ok(Value::Null)
}

/// An installation downloads a program: the usual limit of 15 seconds shows an error while the other computer goes on.
const INSTALL_TIMEOUT_MS: u64 = 10 * 60_000;

async fn remote_with(
    context: &Context,
    server: &str,
    route: &str,
    decode: codebot_app_services::servers::Decoder,
    body: Value,
) -> Result<Value, RpcError> {
    let servers = context.services.servers();
    if !servers.supports_capability(server, CAPABILITY).await {
        return Err(plain(text::UNAVAILABLE));
    }
    let timeout_ms = (route == ROUTE_INSTALL).then_some(INSTALL_TIMEOUT_MS);
    let init = RemoteRequestInit { timeout_ms, ..RemoteRequestInit::post(body) };
    servers.request_decoded(server, route, init, decode).await.map_err(RpcError::from)
}

async fn handle(context: &Context, channel: &str, params: &Value) -> Result<Value, RpcError> {
    let server = inputs::agent_scope(params).map_err(plain)?;
    match channel {
        "acp-registry:installed" => {
            if server != LOCAL_SERVER_ID {
                return remote(context, &server, ROUTE_INSTALLED, decode_installations).await;
            }
            let agents = custom_agents(context).list().await;
            let path = context.user_data.join("acp-registry").join("installed.json");
            let read = tokio::task::spawn_blocking(move || files::read_text(&path))
                .await
                .map_err(|error| plain(error.to_string()))?;
            Ok(installed(&records(read).map_err(plain)?, &agents))
        }
        "acp-registry:status" => {
            if server != LOCAL_SERVER_ID {
                return remote(context, &server, ROUTE_STATUS, decode_operations).await;
            }
            Ok(service(context).status())
        }
        "acp-registry:search" => {
            let (server, query) = inputs::agent_request(params, service::parse_registry_query).map_err(plain)?;
            if server != LOCAL_SERVER_ID {
                return remote_with(context, &server, ROUTE_SEARCH, decode_entries, json!({ "query": query })).await;
            }
            service(context).search(&query).await.map_err(plain)
        }
        "acp-registry:install" => {
            let (server, input) = inputs::agent_request(params, service::parse_registry_install).map_err(plain)?;
            if server != LOCAL_SERVER_ID {
                return remote_with(context, &server, ROUTE_INSTALL, decode_install_result, input.to_json()).await;
            }
            service(context).install(input).await.map_err(plain)
        }
        "acp-registry:cancel" => {
            let (server, id) = inputs::agent_request(params, service::parse_registry_id).map_err(plain)?;
            if server != LOCAL_SERVER_ID {
                return remote_with(context, &server, ROUTE_CANCEL, accept_empty, json!({ "registryId": id })).await;
            }
            service(context).cancel(&id);
            Ok(Value::Null)
        }
        "acp-registry:remove" => {
            let (server, id) = inputs::agent_request(params, service::parse_registry_id).map_err(plain)?;
            if server != LOCAL_SERVER_ID {
                return remote_with(context, &server, ROUTE_REMOVE, accept_empty, json!({ "registryId": id })).await;
            }
            service(context).uninstall(&id).await.map_err(plain)?;
            Ok(Value::Null)
        }
        _ => Err(plain(format!("No handler registered for '{channel}'"))),
    }
}

/// `CustomAgentChanges` over the app's custom agents.
struct AppAgents(Arc<codebot_app_catalog::custom_agents::CustomAgents>);

impl Agents for AppAgents {
    fn list(&self) -> Boxed<Vec<Value>> {
        let agents = self.0.clone();
        Box::pin(async move { agents.list().await })
    }

    fn save_if_unchanged(&self, input: codebot_services::custom_agents::SaveInput, expected: Option<Value>) -> Boxed<Result<Value, String>> {
        let agents = self.0.clone();
        Box::pin(async move { agents.save_if_unchanged(input, expected).await.map_err(|error| error.message) })
    }

    fn remove(&self, id: String) -> Boxed<Result<Value, String>> {
        let agents = self.0.clone();
        Box::pin(async move { agents.remove(id).await.map_err(|error| error.message) })
    }
}

/// `withRuntimeRemoval(customAgentIds, operation)` of application-services.ts: the agent host's provider runtime.
fn runtime_removal(context: &Context) -> service::RuntimeRemoval {
    let host = super::agent::host(context);
    Arc::new(move |_custom_agent_ids, operation| {
        let host = Arc::clone(&host);
        Box::pin(async move {
            let outcome = host
                .run(move |host| async move {
                    host.providers()
                        .with_custom_agent_runtime_removal(move || {
                            Box::pin(async move { operation.await.map_err(codebot_agent_host::providers::runtime::ProviderError::Other) })
                        })
                        .await
                })
                .await
                .map_err(|error| error.message)?;
            outcome.map_err(|error| error.message())
        })
    })
}

/// The app's registry (`createAcpRegistry` of application-services.ts), one per process; its stop is
/// `TEARDOWN_ORDER.providerRuntimes - 1`.
fn service(context: &Context) -> Arc<AcpRegistry> {
    struct Shared(Arc<AcpRegistry>);
    let shared = context.shared::<Shared>(|context| {
        let client = codebot_provider_admin::http::HttpClient::new(None);
        let target = catalog::registry_target();
        let catalog_client = client.clone();
        let registry = AcpRegistry::new(service::Options {
            directory: context.user_data.clone(),
            agents: Arc::new(AppAgents(custom_agents(context))),
            catalog: Arc::new(move || {
                let client = catalog_client.clone();
                Box::pin(async move { catalog::read_registry(&client).await })
            }),
            prepare: prepare::app_prepare(client, target.clone()),
            runtime_removal: runtime_removal(context),
            target,
        });
        let stopping = registry.clone();
        context.on_shutdown(49.0, "ACP registry installations", move || async move { stopping.close().await });
        Shared(registry)
    });
    shared.0.clone()
}

#[cfg(test)]
mod tests {
    use super::*;

    const GENERATION: &str = "0123abcd-0123-4567-89ab-0123456789ab";

    #[test]
    fn installed_lists_the_records_that_match_an_agent() {
        let record = |id: &str, agent: &str, command: &str, removed: Option<bool>| {
            let mut value = json!({ "registryId": id, "customAgentId": agent, "version": "1", "distribution": "npx",
                "generation": GENERATION, "command": command });
            if let Some(removed) = removed {
                value["removed"] = json!(removed);
            }
            value
        };
        let text = json!([record("a", "agent-a", "npx a", None), record("b", "agent-b", "old", None),
            record("c", "agent-c", "npx c", Some(true)), record("d", "agent-d", "npx d", Some(false))])
        .to_string();
        let records = records(Text::Read(text)).unwrap();
        let agents = [json!({ "id": "agent-a", "command": "npx a" }), json!({ "id": "agent-b", "command": "new" }),
            json!({ "id": "agent-c", "command": "npx c" }), json!({ "id": "agent-d", "command": "npx d" })];
        assert_eq!(
            installed(&records, &agents),
            json!([{ "registryId": "a", "customAgentId": "agent-a", "version": "1", "distribution": "npx" },
                { "registryId": "d", "customAgentId": "agent-d", "version": "1", "distribution": "npx" }])
        );
        assert_eq!(super::records(Text::Missing).unwrap(), Vec::<Value>::new());
        assert_eq!(super::records(Text::Read("{".into())).unwrap_err(), text::INVALID);
        let bad = json!([{ "registryId": "a", "customAgentId": "x", "version": "1", "distribution": "pip",
            "generation": GENERATION, "command": "c" }]);
        assert_eq!(super::records(Text::Read(bad.to_string())).unwrap_err(), text::INVALID);
    }

    #[tokio::test]
    async fn the_state_of_an_installation_reaches_the_page() {
        let (context, _folder) = crate::channels::host::capability_guard::test_context();
        let request = json!({ "serverId": "local" });
        assert_eq!(handle(&context, "acp-registry:status", &request).await.expect("a list"), json!([]));
        service(&context).set_status("one", "installing", None);
        let shown = handle(&context, "acp-registry:status", &request).await.expect("a list");
        assert_eq!(shown, json!([{ "registryId": "one", "state": "installing", "message": null }]));
    }

    #[test]
    fn remote_answers_are_checked() {
        let entry = json!({ "registryId": "a", "customAgentId": "agent-a", "version": "1", "distribution": "binary" });
        assert!(decode_installations(&json!([entry])).is_ok());
        assert_eq!(
            decode_installations(&json!([{ "registryId": "a", "customAgentId": "codex", "version": "1", "distribution": "npx" }]))
                .unwrap_err(),
            "Invalid registry installations."
        );
        assert!(decode_operations(&json!([{ "registryId": "a", "state": "failed", "message": null }])).is_ok());
        assert_eq!(decode_operations(&json!({})).unwrap_err(), "Invalid registry operations.");
    }
}
