//! `providerDetection` (`IPC_ENDPOINTS.providerDetection`), owners CLIENT (settings) and CLIENT-B (scans). Electron:
//! `src/main/ipc/provider-detection-handlers.ts`.
//!
//! All five channels, local and remote: `get-settings` and `set-settings` (the store
//! `provider-detection-settings-store.ts` and the parser `parseProviderDetectionSettings`), and `scan-model-servers`,
//! `scan-agents`, `discover-models` (`ProviderDiscovery` of `provider-detection.ts`, in `scan`).
//!
//! One difference: Electron stops at start when the settings file cannot be read (not missing, not bad JSON). Here
//! the settings are read on first use, and such a file makes them read-only, as a file with bad JSON does.
//!
//! How to add a channel: `docs/rust-migration/status/tauri-ipc.md`, "How to add a channel".
use super::{Context, Group};
use crate::agent_groups::inputs::{self, LOCAL_SERVER_ID};
use crate::prefs::files::{self, Text};
use codebot_app_services::RemoteRequestInit;
use codebot_bridge::protocol::RpcError;
use codebot_bridge::server::Registry;
use serde_json::{Value, json};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, PoisonError};

pub const GROUP: Group = Group {
    name: "providerDetection",
    requests: &[
        "provider-detection:scan-model-servers",
        "provider-detection:scan-agents",
        "provider-detection:discover-models",
        "provider-detection:get-settings",
        "provider-detection:set-settings",
    ],
    remote: &[
        "provider-detection:scan-model-servers",
        "provider-detection:scan-agents",
        "provider-detection:discover-models",
        "provider-detection:get-settings",
        "provider-detection:set-settings",
    ],
    events: &[],
    register,
};

/// `PROVIDER_DETECTION_SETTINGS_FILE`.
pub const SETTINGS_FILE: &str = "codebot-provider-detection-v1.json";
/// `PROVIDER_DETECTION_CAPABILITY` and `PROVIDER_DETECTION_ROUTES`.
pub const CAPABILITY: &str = "provider-detection-v1";
pub const ROUTE_SETTINGS: &str = "/v1/admin/provider-detection/settings";
pub const ROUTE_UPDATE_SETTINGS: &str = "/v1/admin/provider-detection/settings/update";
pub const ROUTE_SCAN_MODEL_SERVERS: &str = "/v1/admin/provider-detection/scan-model-servers";
pub const ROUTE_SCAN_AGENTS: &str = "/v1/admin/provider-detection/scan-agents";
pub const ROUTE_DISCOVER_MODELS: &str = "/v1/admin/provider-detection/discover-models";

pub mod scan;

/// `PROVIDER_DETECTION_LIMITS`.
const LIMIT_ENTRIES: usize = 16;
const LIMIT_ENTRY_LENGTH: usize = 2_048;
const LIMIT_HIDDEN: usize = 64;

pub mod text {
    pub const READ_ONLY: &str = "The detection settings were written by a newer version of CodeBot, or the file cannot be read. Update CodeBot to change them.";
    pub const ENTRY_INVALID: &str =
        "An address must be an http:// or https:// URL with no password, and a folder must be an absolute path.";
    pub const ENTRIES_TOO_MANY: &str = "There are too many addresses or folders.";
    pub const UNSUPPORTED: &str = "This connection cannot find the model servers and agents of the server.";
    pub const INVALID: &str = "Invalid detection settings.";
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

fn utf16_len(text: &str) -> usize {
    text.encode_utf16().count()
}

/// `String.prototype.trim`.
fn js_trim(text: &str) -> &str {
    codebot_providers::opencode_server::js_trim(text)
}

fn entry_list(value: Option<&Value>, limit: usize) -> bool {
    value.and_then(Value::as_array).is_some_and(|entries| {
        entries.len() <= limit
            && entries.iter().all(|entry| entry.as_str().is_some_and(|text| utf16_len(text) <= LIMIT_ENTRY_LENGTH))
    })
}

/// `isProviderDetectionSettings`.
pub fn is_settings(value: &Value) -> bool {
    value.as_object().is_some_and(|settings| {
        settings.get("enabled").is_some_and(Value::is_boolean)
            && entry_list(settings.get("addresses"), LIMIT_ENTRIES)
            && entry_list(settings.get("folders"), LIMIT_ENTRIES)
            && entry_list(settings.get("hiddenIds"), LIMIT_HIDDEN)
    })
}

/// `copy(settings)`: only the four fields.
fn copy(settings: &Value) -> Value {
    json!({
        "enabled": settings["enabled"],
        "addresses": settings["addresses"],
        "folders": settings["folders"],
        "hiddenIds": settings["hiddenIds"],
    })
}

/// `DEFAULT_PROVIDER_DETECTION_SETTINGS`.
pub fn default_settings() -> Value {
    json!({ "enabled": true, "addresses": [], "folders": [], "hiddenIds": [] })
}

/// `isDetectionFolder`.
pub fn is_detection_folder(value: &str) -> bool {
    if value.contains('\0') {
        return false;
    }
    let bytes = value.as_bytes();
    value.starts_with('/')
        || value.starts_with("~/")
        || value == "~"
        || (bytes.len() >= 3 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' && matches!(bytes[2], b'\\' | b'/'))
}

/// `isScanAddress`: `customProviderEndpointKey(value)` (an http or https URL after trimming) with no user or password.
fn is_scan_address(value: &str) -> bool {
    match url::Url::parse(js_trim(value)) {
        Ok(url) => matches!(url.scheme(), "http" | "https") && url.username().is_empty() && url.password().is_none(),
        Err(_) => false,
    }
}

/// `/^(models|agent):/`.
fn is_hidden_id(value: &str) -> bool {
    value.starts_with("models:") || value.starts_with("agent:")
}

fn parse_list(value: Option<&Value>, limit: usize, check: fn(&str) -> bool) -> Result<Vec<String>, String> {
    let Some(list) = value.and_then(Value::as_array) else { return Err("The list is not a list.".to_owned()) };
    let mut entries: Vec<String> = Vec::new();
    for entry in list {
        let Some(entry) = entry.as_str().filter(|text| utf16_len(text) <= LIMIT_ENTRY_LENGTH) else {
            return Err("A list entry is not valid text.".to_owned());
        };
        let trimmed = js_trim(entry);
        if trimmed.is_empty() {
            continue;
        }
        if !check(trimmed) {
            return Err(text::ENTRY_INVALID.to_owned());
        }
        if !entries.iter().any(|known| known == trimmed) {
            entries.push(trimmed.to_owned());
        }
    }
    if entries.len() > limit {
        return Err(text::ENTRIES_TOO_MANY.to_owned());
    }
    Ok(entries)
}

/// `parseProviderDetectionSettings`.
pub fn parse_settings(value: &Value) -> Result<Value, String> {
    let Some(input) = value.as_object() else { return Err(text::INVALID.to_owned()) };
    let Some(enabled) = input.get("enabled").and_then(Value::as_bool) else { return Err(text::INVALID.to_owned()) };
    Ok(json!({
        "enabled": enabled,
        "addresses": parse_list(input.get("addresses"), LIMIT_ENTRIES, is_scan_address)?,
        "folders": parse_list(input.get("folders"), LIMIT_ENTRIES, is_detection_folder)?,
        "hiddenIds": parse_list(input.get("hiddenIds"), LIMIT_HIDDEN, is_hidden_id)?,
    }))
}

/// `decodeDetectionSettings`.
fn decode_settings(value: &Value) -> Result<Value, String> {
    if is_settings(value) { Ok(value.clone()) } else { Err(text::INVALID.to_owned()) }
}

/// The loaded store: the settings, and whether the file may be written.
#[derive(Debug, Clone, PartialEq)]
pub struct Loaded {
    pub settings: Value,
    pub read_only: bool,
}

/// `ProviderDetectionSettingsStore.load()` over the read file.
pub fn load(read: Text) -> Loaded {
    let read_only = || Loaded { settings: default_settings(), read_only: true };
    match read {
        Text::Missing => Loaded { settings: default_settings(), read_only: false },
        Text::Failed(_) => read_only(),
        Text::Read(text) => match files::parse_json(&text) {
            Some(parsed) if parsed.get("version") == Some(&json!(1)) && parsed.get("settings").is_some_and(is_settings) => {
                Loaded { settings: copy(&parsed["settings"]), read_only: false }
            }
            _ => read_only(),
        },
    }
}

struct Store {
    path: PathBuf,
    loaded: Mutex<Loaded>,
    writes: tokio::sync::Mutex<()>,
}

fn store(context: &Context) -> Arc<Store> {
    context.shared(|context| {
        let path = context.user_data.join(SETTINGS_FILE);
        let loaded = load(files::read_text(&path));
        Store { path, loaded: Mutex::new(loaded), writes: tokio::sync::Mutex::new(()) }
    })
}

impl Store {
    fn get(&self) -> Value {
        copy(&self.loaded.lock().unwrap_or_else(PoisonError::into_inner).settings)
    }

    async fn set(&self, settings: Value) -> Result<Value, RpcError> {
        if self.loaded.lock().unwrap_or_else(PoisonError::into_inner).read_only {
            return Err(plain(text::READ_ONLY));
        }
        let _permit = self.writes.lock().await;
        let next = copy(&settings);
        let path = self.path.clone();
        let file = json!({ "version": 1, "settings": next });
        tokio::task::spawn_blocking(move || {
            if let Some(folder) = path.parent() {
                std::fs::create_dir_all(folder).map_err(|error| error.to_string())?;
            }
            files::write_json_atomically(&path, &file).map_err(|error| error.to_string())
        })
        .await
        .map_err(|error| plain(error.to_string()))?
        .map_err(plain)?;
        self.loaded.lock().unwrap_or_else(PoisonError::into_inner).settings = next;
        Ok(self.get())
    }
}

async fn remote(context: &Context, server: &str, route: &str, body: Value) -> Result<Value, RpcError> {
    remote_decoded(context, server, route, body, decode_settings).await
}

async fn remote_decoded(
    context: &Context,
    server: &str,
    route: &str,
    body: Value,
    decode: fn(&Value) -> Result<Value, String>,
) -> Result<Value, RpcError> {
    let servers = context.services.servers();
    if !servers.supports_capability(server, CAPABILITY).await {
        return Err(plain(text::UNSUPPORTED));
    }
    servers.request_decoded(server, route, RemoteRequestInit::post(body), decode).await.map_err(RpcError::from)
}

/// `isDetectedModel`.
fn is_detected_model(value: &Value) -> bool {
    use codebot_provider_admin::custom::{is_context_window, is_inputs, is_max_output, is_model_efforts};
    let Some(model) = value.as_object() else { return false };
    let id = model.get("id").and_then(Value::as_str).unwrap_or_default();
    let present = |key: &str| model.get(key).is_some();
    !id.is_empty()
        && utf16_len(id) <= 128
        && model.get("inputs").is_none_or(is_inputs)
        && model.get("contextWindow").is_none_or(is_context_window)
        && model.get("maxOutput").is_none_or(|value| present("contextWindow") && is_max_output(value))
        && model.get("reasoningEfforts").is_none_or(is_model_efforts)
}

fn is_detected_models(value: Option<&Value>) -> bool {
    value.and_then(Value::as_array).is_some_and(|models| models.len() <= 256 && models.iter().all(is_detected_model))
}

fn bounded(value: Option<&Value>, limit: usize) -> bool {
    value.and_then(Value::as_str).is_some_and(|text| utf16_len(text) <= limit)
}

/// `decodeDetectedModelServers`.
fn decode_model_servers(value: &Value) -> Result<Value, String> {
    let servers = value.get("servers").and_then(Value::as_array);
    let valid = servers.is_some_and(|servers| {
        servers.iter().all(|server| {
            server.as_object().is_some_and(|server| {
                !server.contains_key("apiKey")
                    && !server.contains_key("headers")
                    && server.get("id").is_some_and(codebot_provider_admin::custom::is_new_provider_id)
                    && bounded(server.get("name"), 80)
                    && bounded(server.get("baseUrl"), 2_048)
                    && is_detected_models(server.get("models"))
            })
        })
    });
    if !valid || !value.is_object() {
        return Err("Invalid model server list.".to_owned());
    }
    Ok(Value::Array(servers.cloned().unwrap_or_default()))
}

/// `decodeDetectedAgents`.
fn decode_agents(value: &Value) -> Result<Value, String> {
    let agents = value.get("agents").and_then(Value::as_array);
    let valid = agents.is_some_and(|agents| {
        agents.iter().all(|agent| {
            agent.as_object().is_some_and(|agent| {
                !agent.contains_key("env")
                    && agent
                        .get("id")
                        .and_then(Value::as_str)
                        .is_some_and(codebot_services::custom_agents::is_new_custom_agent_id)
                    && bounded(agent.get("name"), 80)
                    && bounded(agent.get("command"), 1_024)
                    && agent.get("args").and_then(Value::as_array).is_some_and(|args| {
                        args.len() <= 32 && args.iter().all(|arg| bounded(Some(arg), 1_024))
                    })
            })
        })
    });
    if !valid || !value.is_object() {
        return Err("Invalid agent list.".to_owned());
    }
    Ok(Value::Array(agents.cloned().unwrap_or_default()))
}

/// `decodeDiscoveredModels`.
fn decode_discovered(value: &Value) -> Result<Value, String> {
    if !value.is_object() || !is_detected_models(value.get("models")) {
        return Err("Invalid model list.".to_owned());
    }
    Ok(value.clone())
}

/// `ProviderDiscovery` of the app: the settings, the saved endpoints and custom agents, the real reader.
fn detection(context: &Context) -> Arc<scan::Detection> {
    struct Shared(Arc<scan::Detection>);
    Arc::clone(
        &context
            .shared::<Shared>(|context| {
                let settings = store(context);
                let admin = super::provider_admin::provider_admin(context);
                let providers = Arc::clone(admin.custom_providers());
                let agents = super::custom_agents::custom_agents(context).store();
                let reader: Arc<dyn codebot_services::model_servers::ServerReader + Send + Sync> =
                    Arc::new(codebot_services::model_server_http::HttpServerReader);
                let home = std::env::var("HOME").unwrap_or_default();
                Shared(Arc::new(scan::Detection::new(scan::Sources {
                    settings: Arc::new(move || settings.get()),
                    custom_providers: Arc::new(move || providers.configs()),
                    custom_agents: Arc::new(move || {
                        let ids = agents
                            .lock()
                            .unwrap_or_else(PoisonError::into_inner)
                            .list()
                            .iter()
                            .filter_map(|agent| agent["id"].as_str().map(str::to_owned))
                            .collect();
                        Box::pin(async move { ids })
                    }),
                    probe: scan::probe_with(Arc::clone(&reader)),
                    recognize: scan::recognize_with(reader),
                    resolve: scan::app_resolve(),
                    home,
                    catalog: Some(super::local_model_servers::release_catalog(context)),
                })))
            })
            .0,
    )
}

async fn handle(context: &Context, channel: &str, params: &Value) -> Result<Value, RpcError> {
    match channel {
        "provider-detection:scan-model-servers" => {
            let server = inputs::agent_scope(params).map_err(plain)?;
            if server == LOCAL_SERVER_ID {
                return Ok(detection(context).scan_model_servers().await);
            }
            remote_decoded(context, &server, ROUTE_SCAN_MODEL_SERVERS, json!({}), decode_model_servers).await
        }
        "provider-detection:scan-agents" => {
            let server = inputs::agent_scope(params).map_err(plain)?;
            if server == LOCAL_SERVER_ID {
                return Ok(detection(context).scan_agents().await);
            }
            remote_decoded(context, &server, ROUTE_SCAN_AGENTS, json!({}), decode_agents).await
        }
        "provider-detection:discover-models" => {
            let (server, input) = inputs::agent_request(params, scan::parse_discover).map_err(plain)?;
            if server == LOCAL_SERVER_ID {
                return detection(context).discover_models(input).await.map_err(plain);
            }
            remote_decoded(context, &server, ROUTE_DISCOVER_MODELS, input.to_json(), decode_discovered).await
        }
        "provider-detection:get-settings" => {
            let server = inputs::agent_scope(params).map_err(plain)?;
            if server == LOCAL_SERVER_ID {
                return Ok(store(context).get());
            }
            remote(context, &server, ROUTE_SETTINGS, json!({})).await
        }
        "provider-detection:set-settings" => {
            let (server, next) = inputs::agent_request(params, parse_settings).map_err(plain)?;
            if server == LOCAL_SERVER_ID {
                return store(context).set(next).await;
            }
            remote(context, &server, ROUTE_UPDATE_SETTINGS, next).await
        }
        _ => Err(plain(format!("No handler registered for '{channel}'"))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Recorded by `crates/providers/tests/ts/record-client-channels.ts`.
    fn cases() -> Value {
        serde_json::from_str(include_str!("../../tests/fixtures/client-channels.cases.json")).unwrap()
    }

    fn outcome(result: Result<Value, String>) -> Value {
        match result {
            Ok(value) => json!({ "ok": value }),
            Err(error) => json!({ "error": error }),
        }
    }

    #[test]
    fn settings_parse_like_ts() {
        let cases = cases();
        let all = cases["detection"].as_array().unwrap();
        assert!(all.len() > 20);
        for case in all {
            let mut expected = case.clone();
            let input = expected.as_object_mut().unwrap().remove("input").unwrap();
            assert_eq!(outcome(parse_settings(&input)), expected, "input {input}");
        }
    }

    #[test]
    fn store_loads_like_ts() {
        for case in cases()["loads"].as_array().unwrap() {
            let read = match case["text"].as_str() {
                None => Text::Missing,
                Some(text) => Text::Read(text.to_owned()),
            };
            let loaded = load(read);
            assert_eq!(loaded.settings, case["settings"], "text {}", case["text"]);
            assert_eq!(loaded.read_only, case["readOnly"] == json!(true), "text {}", case["text"]);
            if let Some(error) = case["setError"].as_str() {
                assert_eq!(error, text::READ_ONLY);
            }
        }
    }

    #[tokio::test]
    async fn store_writes_the_versioned_file() {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join(SETTINGS_FILE);
        let store = Store { path: path.clone(), loaded: Mutex::new(load(Text::Missing)), writes: Default::default() };
        let next = json!({ "enabled": false, "addresses": [], "folders": ["/a"], "hiddenIds": [] });
        assert_eq!(store.set(next.clone()).await.unwrap(), next);
        let written: Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(written, json!({ "version": 1, "settings": next }));
        let read_only = Store { path, loaded: Mutex::new(load(Text::Read("{".into()))), writes: Default::default() };
        assert_eq!(read_only.set(next).await.unwrap_err().message, text::READ_ONLY);
    }
}
