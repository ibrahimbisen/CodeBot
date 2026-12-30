//! `storage` (`IPC_ENDPOINTS.storage`), owner CORE3-B (from CORE3). Electron: `src/main/ipc/storage-handlers.ts`.
//!
//! How to add a channel: `crates/tauri-shell/tools/tauri-ipc.md`, "How to add a channel".
//!
//! `storage:get-machine-metrics` and `:get-machine-load` are the shell's (`routes.rs`). Here: the disk, the agent's
//! folder and the provider runtimes that can go (`providerRuntimes.removableRuntimes()` of PROV-ADMIN's
//! `ProviderRuntimeManager`). The storage scan is in [`usage`], the Library folders are in [`library_service`].
pub(crate) mod parse;
mod library;
#[cfg(test)]
mod parity;
mod library_channels;
mod library_service;
mod library_tools;
mod usage;
use super::{Context, Group};
use crate::agent_groups::{Failure, inputs};
use codebot_app_services::{AppServices, RemoteRequestInit};
use codebot_bridge::protocol::RpcError;
use codebot_bridge::server::{Call, Registry};
use codebot_host::api_routes::machine_usage;
use serde_json::{Map, Value, json};
use codebot_provider_admin::manager::RemovableRuntimes;
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// `storage:get-disk`: the free and whole size of the disk that holds the data folder (`storage.disk()`).
pub const GET_DISK: &str = "storage:get-disk";
/// `STORAGE_USER_FILES_CAPABILITY`, `STORAGE_USER_FILES_ROUTES.disk`.
pub const USER_FILES_CAPABILITY: &str = "storage-user-files-v1";
pub const USER_FILES_ROUTE: &str = "/v1/storage/user-files";
/// `STORAGE_DISK_CAPABILITY`, `STORAGE_DISK_ROUTES.disk`.
pub const DISK_CAPABILITY: &str = "storage-disk-v1";
pub const DISK_ROUTE: &str = "/v1/storage/disk";
/// The internal method of the shell's `storage:get-machine-metrics` and `:get-machine-load` for another server: its
/// `machine-load-v1` reading, or `null` when the server does not give one.
pub const REMOTE_MACHINE_LOAD: &str = "storage:machine.remoteLoad";
pub const MACHINE_LOAD_CAPABILITY: &str = "machine-load-v1";
pub const MACHINE_LOAD_ROUTE: &str = "/v1/host/machine/load";
pub const GET_COMPUTER_USAGE: &str = "storage:get-computer-usage";
/// The internal method of the shell's `storage:get-machine-metrics` for another server without `machine-load-v1`: the
/// whole metrics of its older `machine-resources-v1` admin route, or `null` when the server gives neither.
pub const REMOTE_MACHINE_RESOURCES: &str = "storage:machine.remoteResources";
pub const MACHINE_RESOURCES_CAPABILITY: &str = "machine-resources-v1";
pub const MACHINE_RESOURCES_ROUTE: &str = "/v1/admin/host/machine/metrics";
/// `storage:open-location`: opens the agent's workspace folder in the file manager (`shell.openPath`).
pub const OPEN_LOCATION: &str = "storage:open-location";
/// `storage:get-removable-runtimes`, `storage:remove-removable-runtimes`: `{ bytes, providers }` of the old runtime
/// versions and the downloads of providers that are off.
pub const GET_REMOVABLE_RUNTIMES: &str = "storage:get-removable-runtimes";
pub const REMOVE_REMOVABLE_RUNTIMES: &str = "storage:remove-removable-runtimes";
/// `sourceText("error.storage.agentMissing")`.
pub const AGENT_MISSING: &str = "The agent does not exist.";
/// `Number.MAX_SAFE_INTEGER`.
const MAX_SAFE_INTEGER: u64 = (1 << 53) - 1;

pub const GROUP: Group = Group {
    name: "storage",
    requests: &[
        "storage:get-usage",
        "storage:get-disk",
        "storage:get-computer-usage",
        "storage:delete-file",
        "storage:clear",
        "storage:open-location",
        "storage:get-removable-runtimes",
        "storage:remove-removable-runtimes",
        "storage:open-file",
        "storage:get-library-folders",
        "storage:change-library-folders",
    ],
    remote: &[
        "storage:get-usage",
        "storage:get-disk",
        "storage:get-computer-usage",
        "storage:delete-file",
        "storage:clear",
        "storage:open-file",
        "storage:get-library-folders",
        "storage:change-library-folders",
    ],
    events: &[],
    register,
};

/// The storage scan and the Library folders of the app, one each (`context.shared`).
struct Storage {
    usage: Arc<usage::Service>,
    library: Arc<library_service::Service>,
}

fn storage(context: &Context) -> Arc<Storage> {
    context.shared(|context| {
        let store = Arc::new(library::Store::new(&context.user_data));
        let sources = usage::Sources {
            roots: usage::Roots {
                runtimes: Some(super::provider_admin::runtime_root(context)),
                ..usage::Roots::for_app(&context.user_data, &super::agent::codebot_folder(context))
            },
            db: usage::Sources::app_db(Arc::clone(&context.db)),
            services: context.services.clone(),
        };
        let placed = Arc::clone(&store);
        let usage = Arc::new(usage::Service::new(sources, move || {
            placed.snapshot().map(|snapshot| snapshot.placement.keys().cloned().collect()).unwrap_or_default()
        }));
        let library = Arc::new(library_service::Service::new(store, Arc::clone(&usage), context.services.clone()));
        Storage { usage, library }
    })
}

/// `libraryFolders.removeAgent(agentId)` of the app's Library folders.
pub(crate) fn remove_agent_library_folders(context: &Context, agent_id: &str) -> Result<(), String> {
    storage(context).library.remove_agent(agent_id).map(drop).map_err(|failure| failure.message)
}

/// `libraryFolders.reconcileAgents(agentIds)` and `.reconcileFiles(fileIds)` at the start of the app.
pub(crate) fn settle_library_folders(context: &Context, agents: &HashSet<String>, files: &HashSet<String>) -> Result<(), String> {
    storage(context).library.settle(agents, files).map(drop).map_err(|failure| failure.message)
}

/// `libraryFolders.forAgents()`: the Library folders for the tools of the agents.
pub(crate) fn agent_library(context: &Context) -> Arc<dyn codebot_agent_host::tools::library::AgentLibrary> {
    Arc::new(library_tools::AgentTools(Arc::clone(&storage(context).library)))
}

/// The storage of the Team API routes (`options.storage.usage(input, visibleFile)`).
pub fn team_storage(context: &Context) -> Arc<dyn codebot_host::api_routes::admin_tools::TeamStorage> {
    Arc::new(TeamStorage(storage(context)))
}

struct TeamStorage(Arc<Storage>);

impl codebot_host::api_routes::admin_tools::TeamStorage for TeamStorage {
    fn usage<'a>(
        &'a self,
        input: Value,
        visible: Option<codebot_host::api_routes::admin_tools::FileFilter>,
    ) -> codebot_host::ports::BoxFuture<'a, Result<Value, codebot_host::api_routes::ServiceFailure>> {
        use codebot_host::api_routes::ServiceFailure;
        Box::pin(async move {
            let input = parse::parse_get_usage(&input).map_err(ServiceFailure::Input)?;
            let usage = match visible {
                Some(visible) => self.0.usage.usage_visible(&input, visible.as_ref()).await,
                None => self.0.usage.usage(&input).await,
            };
            usage.map_err(|failure| ServiceFailure::Failed(RpcError::from(failure).message))
        })
    }
}

/// The Library folders of the Team API routes (`options.libraryFolders`).
pub fn team_library_folders(context: &Context) -> Arc<dyn codebot_host::api_routes::folders::TeamLibraryFolders> {
    Arc::new(TeamLibrary(storage(context)))
}

struct TeamLibrary(Arc<Storage>);

impl codebot_host::api_routes::folders::TeamLibraryFolders for TeamLibrary {
    fn snapshot(&self) -> Result<Value, codebot_host::api_routes::ServiceFailure> {
        self.0
            .library
            .snapshot()
            .map(|snapshot| snapshot.to_value())
            .map_err(|failure| codebot_host::api_routes::ServiceFailure::Failed(failure.message))
    }

    fn workflow_files(
        &self,
    ) -> codebot_host::ports::BoxFuture<'_, Result<std::collections::HashMap<String, String>, codebot_host::api_routes::ServiceFailure>>
    {
        Box::pin(async move {
            self.0.library.workflow_files().await.map_err(|failure| codebot_host::api_routes::ServiceFailure::Failed(failure.message))
        })
    }

    fn change<'a>(
        &'a self,
        body: Value,
        authorize: codebot_host::api_routes::folders::LibraryAuthorize<'a>,
    ) -> codebot_host::ports::BoxFuture<'a, Result<Value, codebot_host::api_routes::folders::LibraryFailure>> {
        use codebot_host::api_routes::ServiceFailure;
        use codebot_host::api_routes::folders::{LibraryActionAgents, LibraryFailure};
        Box::pin(async move {
            let action = library::parse_action(&body).map_err(|text| LibraryFailure::Failed(ServiceFailure::Input(text)))?;
            enum Stop {
                Denied(codebot_team::error::HttpError),
                Failed(Failure),
            }
            impl From<Failure> for Stop {
                fn from(failure: Failure) -> Self {
                    Stop::Failed(failure)
                }
            }
            let check = move |agents: &library_service::ActionAgents| {
                let agents = LibraryActionAgents {
                    agent_ids: agents.agent_ids.clone(),
                    orphan_file: agents.orphan_file,
                    agentless_files: agents.agentless_files.clone(),
                };
                authorize(&agents).map_err(Stop::Denied)
            };
            match self.0.library.change_authorized(&action, Some(check)).await {
                Ok(snapshot) => Ok(snapshot.to_value()),
                Err(Stop::Denied(error)) => Err(LibraryFailure::Denied(error)),
                Err(Stop::Failed(failure)) => {
                    let not_found = [library::Reason::UnknownAgent, library::Reason::UnknownFolder, library::Reason::UnknownFile]
                        .iter()
                        .any(|reason| reason.text() == failure.message);
                    let refused = not_found || library::Reason::all().iter().any(|reason| reason.text() == failure.message);
                    if refused {
                        Err(LibraryFailure::Refused { not_found, message: failure.message })
                    } else {
                        Err(LibraryFailure::Failed(ServiceFailure::Failed(failure.message)))
                    }
                }
            }
        })
    }
}

/// `STORAGE_CAPABILITY`, `STORAGE_ROUTES`.
const CAPABILITY: &str = "storage-v1";
const USAGE_ROUTE: &str = "/v1/storage/usage";
const DELETE_ROUTE: &str = "/v1/storage/delete-file";
const CLEAR_ROUTE: &str = "/v1/storage/clear";
/// `STORAGE_CHANNEL_CAPABILITY`, `STORAGE_CHANNEL_ROUTES.files`.
const CHANNEL_CAPABILITY: &str = "storage-channel-v1";
const CHANNEL_ROUTE: &str = "/v1/storage/channel-files";
const STORAGE_UNSUPPORTED: &str = "Storage is not supported by this server.";
/// `routeToServer` for a payload: the server, then the parsed payload.
fn scoped<T>(params: &Value, parse: impl FnOnce(&Value) -> Result<T, String>) -> Result<(String, T), RpcError> {
    inputs::agent_request(params, parse).map_err(|text| RpcError::from(Failure::plain(text)))
}

/// `remoteChange(serverId, path, body)`: a change on another server, then its cached attachments are forgotten.
async fn remote_change(services: &AppServices, server: &str, path: &str, body: Value) -> Result<Value, RpcError> {
    let servers = services.servers();
    if !servers.supports_capability(server, CAPABILITY).await {
        return Err(RpcError::from(Failure::plain(STORAGE_UNSUPPORTED)));
    }
    let result = servers.request_decoded(server, path, RemoteRequestInit::post(body), parse::decode_change).await;
    servers.forget_cached_attachments(server).await;
    result.map_err(RpcError::from)
}

async fn get_usage(storage: Arc<Storage>, services: AppServices, params: Value) -> Result<Value, RpcError> {
    let (server, input) = scoped(&params, parse::parse_get_usage)?;
    if server == inputs::LOCAL_SERVER_ID {
        return storage.usage.usage(&input).await.map_err(RpcError::from);
    }
    let servers = services.servers();
    let (capability, route, decode, body): (&str, &str, fn(&Value) -> Result<Value, String>, Value) = if input.scope == "channel" {
        let mut body = json!({ "channelId": input.channel_id });
        if let Some(force) = input.force {
            body["force"] = json!(force);
        }
        (CHANNEL_CAPABILITY, CHANNEL_ROUTE, parse::decode_channel_usage, body)
    } else {
        (CAPABILITY, USAGE_ROUTE, parse::decode_usage, input.to_value())
    };
    if !servers.supports_capability(&server, capability).await {
        return Ok(Value::Null);
    }
    let usage = servers.request_decoded(&server, route, RemoteRequestInit::post(body), decode).await?;
    parse::assert_scope(usage, &input).map_err(|text| RpcError::from(Failure::plain(text)))
}

async fn delete_file(storage: Arc<Storage>, services: AppServices, params: Value) -> Result<Value, RpcError> {
    let (server, file_id) = scoped(&params, parse::parse_delete)?;
    if server == inputs::LOCAL_SERVER_ID {
        storage.usage.delete_file(&file_id).await?;
        storage.library.remove_files(&[file_id]);
        return Ok(Value::Null);
    }
    remote_change(&services, &server, DELETE_ROUTE, json!({ "fileId": file_id })).await
}

async fn clear(storage: Arc<Storage>, services: AppServices, params: Value) -> Result<Value, RpcError> {
    let (server, category) = scoped(&params, parse::parse_clear)?;
    if server == inputs::LOCAL_SERVER_ID {
        storage.usage.clear(&category).await?;
        return Ok(Value::Null);
    }
    remote_change(&services, &server, CLEAR_ROUTE, json!({ "category": category })).await
}

fn register(registry: &mut Registry, context: &Context) {
    let shared = storage(context);
    macro_rules! scoped_channel {
        ($name:literal, $handler:ident) => {{
            let (shared, services) = (Arc::clone(&shared), context.services.clone());
            registry.register($name, move |call: Call| $handler(Arc::clone(&shared), services.clone(), call.params));
        }};
    }
    scoped_channel!("storage:get-usage", get_usage);
    scoped_channel!("storage:delete-file", delete_file);
    scoped_channel!("storage:clear", clear);
    library_channels::register(registry, context);
    register_rest(registry, context);
}

fn register_rest(registry: &mut Registry, context: &Context) {
    let data = context.user_data.clone();
    let services = context.services.clone();
    let disk_services = services.clone();
    registry.register(GET_DISK, move |call: Call| get_disk(data.clone(), disk_services.clone(), call.params));
    let (usage, usage_services) = (crate::computer_usage::shared(context), services.clone());
    registry.register(GET_COMPUTER_USAGE, move |call: Call| {
        get_computer_usage(Arc::clone(&usage), usage_services.clone(), call.params)
    });
    let load_services = services.clone();
    registry.register(REMOTE_MACHINE_LOAD, move |call: Call| remote_machine_load(load_services.clone(), call.params));
    let resources_services = services.clone();
    registry.register(REMOTE_MACHINE_RESOURCES, move |call: Call| {
        remote_machine_resources(resources_services.clone(), call.params)
    });
    registry.register(OPEN_LOCATION, move |call: Call| open_location(services.clone(), call.params));
    let admin = super::provider_admin::provider_admin(context);
    let reader = Arc::clone(&admin);
    registry.register(GET_REMOVABLE_RUNTIMES, move |_call: Call| {
        let admin = Arc::clone(&reader);
        async move { Ok::<_, RpcError>(removable(&admin.runtimes().removable_runtimes().await)) }
    });
    registry.register(REMOVE_REMOVABLE_RUNTIMES, move |_call: Call| {
        let admin = Arc::clone(&admin);
        async move {
            let left = admin.runtimes().remove_removable_runtimes().await.map_err(RpcError::from)?;
            Ok::<_, RpcError>(removable(&left))
        }
    });
}

/// `RemovableRuntimes` as the renderer reads it.
fn removable(runtimes: &RemovableRuntimes) -> Value {
    json!({ "bytes": runtimes.bytes, "providers": runtimes.providers })
}

/// `parseOpenStorageLocationInput`, then the agent's `workspacePath` through `shell.openPath`: its error text, if
/// any, is the error of the call.
async fn open_location(services: AppServices, params: Value) -> Result<Value, RpcError> {
    let agent_id = open_location_input(&params).map_err(|text| RpcError::from(Failure::plain(text)))?;
    let agents = services.agents().list_agents().await?;
    let folder = agents
        .iter()
        .find(|agent| agent["id"].as_str() == Some(agent_id.as_str()))
        .and_then(|agent| agent["workspacePath"].as_str())
        .ok_or_else(|| RpcError::from(Failure::plain(AGENT_MISSING.to_owned())))?;
    let error = services.shell().open_path(Path::new(folder)).await?;
    if error.is_empty() { Ok(Value::Null) } else { Err(RpcError::from(Failure::plain(error))) }
}

/// `{ agentId: identifier(...) }`: a non-empty string of at most 128 UTF-16 units.
fn open_location_input(params: &Value) -> Result<String, String> {
    let request = params.as_object().ok_or("Invalid location request.")?;
    match request.get("agentId").and_then(Value::as_str) {
        Some(id) if !id.is_empty() && id.encode_utf16().count() <= inputs::IDENTIFIER => Ok(id.to_owned()),
        _ => Err("Invalid agent.".to_owned()),
    }
}

/// `scopedQueryHandler`: `local` reads the disk of the data folder; another server answers through its
/// `storage-user-files-v1` route, else its `storage-disk-v1` route, else `null`.
async fn get_disk(data: PathBuf, services: AppServices, params: Value) -> Result<Value, RpcError> {
    let server = inputs::agent_scope(&params).map_err(|text| RpcError::from(Failure::plain(text)))?;
    if server == inputs::LOCAL_SERVER_ID {
        return Ok(tokio::task::spawn_blocking(move || disk_space(&data)).await.unwrap_or_else(|_| no_disk()));
    }
    let servers = services.servers();
    let route = if servers.supports_capability(&server, USER_FILES_CAPABILITY).await {
        USER_FILES_ROUTE
    } else if servers.supports_capability(&server, DISK_CAPABILITY).await {
        DISK_ROUTE
    } else {
        return Ok(Value::Null);
    };
    let init = RemoteRequestInit { timeout_ms: Some(REMOTE_MACHINE_LOAD_TIMEOUT_MS), ..RemoteRequestInit::post(json!({})) };
    Ok(servers.request_decoded(&server, route, init, decode_disk).await?)
}

async fn get_computer_usage(
    usage: Arc<crate::computer_usage::ComputerUsage>,
    services: AppServices,
    params: Value,
) -> Result<Value, RpcError> {
    let server = inputs::agent_scope(&params).map_err(|text| RpcError::from(Failure::plain(text)))?;
    if server == inputs::LOCAL_SERVER_ID {
        return Ok(usage.read_for_owner().await);
    }
    let servers = services.servers();
    if !servers.supports_capability(&server, machine_usage::CAPABILITY).await {
        return Ok(Value::Null);
    }
    let init = RemoteRequestInit { timeout_ms: Some(REMOTE_MACHINE_LOAD_TIMEOUT_MS), ..RemoteRequestInit::post(json!({})) };
    Ok(servers.request_decoded(&server, machine_usage::ROUTE, init, decode_computer_usage).await?)
}

pub fn decode_computer_usage(value: &Value) -> Result<Value, String> {
    let codec = codebot_team::wire::route_codec(machine_usage::ROUTE).ok_or("Computer use has no codec.")?;
    codec.decode_response(200, value).map_err(|_| "Invalid computer use.".to_owned())
}

async fn remote_machine_load(services: AppServices, params: Value) -> Result<Value, RpcError> {
    let server = inputs::agent_scope(&params).map_err(|text| RpcError::from(Failure::plain(text)))?;
    let servers = services.servers();
    if server == inputs::LOCAL_SERVER_ID || !servers.supports_capability(&server, MACHINE_LOAD_CAPABILITY).await {
        return Ok(Value::Null);
    }
    let init = RemoteRequestInit { timeout_ms: Some(REMOTE_MACHINE_LOAD_TIMEOUT_MS), ..RemoteRequestInit::post(json!({})) };
    match servers.request_decoded(&server, MACHINE_LOAD_ROUTE, init, decode_machine_load).await {
        Ok(load) => Ok(load),
        Err(error) => {
            tracing::warn!(server_id = %server, error = %error, "The use of another computer could not be read.");
            Err(error.into())
        }
    }
}

/// `getMachineMetrics` of an older host (`machine-resources-v1`, before `machine-load-v1`): its admin metrics route.
async fn remote_machine_resources(services: AppServices, params: Value) -> Result<Value, RpcError> {
    let server = inputs::agent_scope(&params).map_err(|text| RpcError::from(Failure::plain(text)))?;
    let servers = services.servers();
    if server == inputs::LOCAL_SERVER_ID || !servers.supports_capability(&server, MACHINE_RESOURCES_CAPABILITY).await {
        return Ok(Value::Null);
    }
    let init = RemoteRequestInit { timeout_ms: Some(REMOTE_MACHINE_LOAD_TIMEOUT_MS), ..RemoteRequestInit::post(json!({})) };
    match servers.request_decoded(&server, MACHINE_RESOURCES_ROUTE, init, decode_machine_metrics).await {
        Ok(metrics) => Ok(metrics),
        Err(error) => {
            tracing::warn!(server_id = %server, error = %error, "The use of another computer could not be read.");
            Err(error.into())
        }
    }
}

/// `MACHINE_RESOURCES_CODECS` metrics (`machine-resources-v1.ts`): the counts of the disk, the memory and the CPU, the
/// optional GPU percent and `checkedAt`.
pub fn decode_machine_metrics(value: &Value) -> Result<Value, String> {
    const INVALID: &str = "Invalid machine metrics.";
    let metrics = value.as_object().ok_or(INVALID)?;
    let nullable = |field: &str, most: Option<u64>, required: bool| -> Result<Value, String> {
        match metrics.get(field) {
            None if required => Err(INVALID.to_owned()),
            None | Some(Value::Null) => Ok(Value::Null),
            Some(value) => byte_count(value)
                .filter(|count| most.is_none_or(|most| *count <= most))
                .map(Value::from)
                .ok_or_else(|| INVALID.to_owned()),
        }
    };
    let checked_at = metrics.get("checkedAt").and_then(Value::as_str).filter(|text| text.len() <= 64).ok_or(INVALID)?;
    Ok(json!({
        "diskUsedBytes": nullable("diskUsedBytes", None, true)?,
        "diskFreeBytes": nullable("diskFreeBytes", None, true)?,
        "diskTotalBytes": nullable("diskTotalBytes", None, true)?,
        "memoryAvailableBytes": nullable("memoryAvailableBytes", None, true)?,
        "memoryTotalBytes": nullable("memoryTotalBytes", None, true)?,
        "cpuPercent": nullable("cpuPercent", Some(100), true)?,
        "cpuMillicores": metrics.get("cpuMillicores").and_then(byte_count).ok_or(INVALID)?,
        "gpuPercent": nullable("gpuPercent", Some(100), false)?,
        "checkedAt": checked_at,
    }))
    .map(|decoded| with_devices(decoded, metrics))
}

/// The time limit of one reading of another computer (its use and its disk): the My computers page reads again every 10 s, so a reading
/// that the connection lost must not hold the next ones (the WebRTC default is over 10 minutes).
const REMOTE_MACHINE_LOAD_TIMEOUT_MS: u64 = 15_000;

/// `MACHINE_LOAD_CODECS` (`machine-load-v1.ts`): the five numbers of the reading, the percents at most 100.
pub fn decode_machine_load(value: &Value) -> Result<Value, String> {
    const INVALID: &str = "Invalid machine load.";
    let load = value.as_object().ok_or(INVALID)?;
    let nullable = |field: &str, most: Option<u64>| -> Result<Value, String> {
        match load.get(field) {
            None | Some(Value::Null) => Ok(Value::Null),
            Some(value) => byte_count(value)
                .filter(|count| most.is_none_or(|most| *count <= most))
                .map(Value::from)
                .ok_or_else(|| INVALID.to_owned()),
        }
    };
    let cpu_millicores = load.get("cpuMillicores").and_then(byte_count).ok_or(INVALID)?;
    Ok(json!({
        "cpuPercent": nullable("cpuPercent", Some(100))?,
        "cpuMillicores": cpu_millicores,
        "memoryAvailableBytes": nullable("memoryAvailableBytes", None)?,
        "memoryTotalBytes": nullable("memoryTotalBytes", None)?,
        "gpuPercent": nullable("gpuPercent", Some(100))?,
    }))
    .map(|decoded| with_devices(decoded, load))
}

/// At most this many GPUs and drives, and this many characters of a name (`machine_devices.rs` of codebot-os).
const MAX_DEVICES: usize = 16;
const MAX_DEVICE_NAME: usize = 256;

/// The optional `gpus` (`{ name, percent }`) and `disks` (`{ name, mount, freeBytes, totalBytes }`) of a newer host.
/// An older host has none; a list that is not valid is left out, so the single numbers still show.
fn with_devices(mut decoded: Value, source: &serde_json::Map<String, Value>) -> Value {
    let name = |item: &serde_json::Map<String, Value>, field: &str| {
        item.get(field).and_then(Value::as_str).filter(|text| text.chars().count() <= MAX_DEVICE_NAME).map(str::to_owned)
    };
    let list = |field: &str, item: &dyn Fn(&serde_json::Map<String, Value>) -> Option<Value>| {
        let items = source.get(field)?.as_array().filter(|items| items.len() <= MAX_DEVICES)?;
        items.iter().map(|value| value.as_object().and_then(item)).collect::<Option<Vec<Value>>>()
    };
    let gpus = list("gpus", &|gpu| {
        let percent = match gpu.get("percent") {
            None | Some(Value::Null) => Value::Null,
            Some(value) => Value::from(byte_count(value).filter(|percent| *percent <= 100)?),
        };
        Some(json!({ "name": name(gpu, "name")?, "percent": percent }))
    });
    let disks = list("disks", &|disk| {
        let (free, total) = (disk.get("freeBytes").and_then(byte_count)?, disk.get("totalBytes").and_then(byte_count)?);
        if free > total {
            return None;
        }
        Some(json!({ "name": name(disk, "name")?, "mount": name(disk, "mount")?, "freeBytes": free, "totalBytes": total }))
    });
    if let Some(object) = decoded.as_object_mut() {
        if let Some(gpus) = gpus {
            object.insert("gpus".to_owned(), Value::Array(gpus));
        }
        if let Some(disks) = disks {
            object.insert("disks".to_owned(), Value::Array(disks));
        }
    }
    decoded
}

/// `diskSpace(path)` of `src/backend/storage-usage.ts`: `statfs(path)`, `{freeBytes: bavail * bsize, totalBytes:
/// blocks * bsize}`; both `null` when the reading fails. (A number over `Number.MAX_SAFE_INTEGER` makes the whole
/// reading `null` here and only that number in Electron: no disk is that large.)
pub fn disk_space(path: &Path) -> Value {
    match codebot_os::machine::read_disk(path) {
        Some(disk) => json!({ "freeBytes": disk.free_bytes, "totalBytes": disk.total_bytes }),
        None => no_disk(),
    }
}

fn no_disk() -> Value {
    json!({ "freeBytes": null, "totalBytes": null })
}

/// `decodeStorageDisk` (`packages/contracts/src/ipc-storage.ts`), with its texts.
pub fn decode_disk(value: &Value) -> Result<Value, String> {
    let disk = value.as_object().ok_or("Invalid disk space.")?;
    let count = |field: &str, label: &str| -> Result<Value, String> {
        match disk.get(field) {
            Some(Value::Null) => Ok(Value::Null),
            Some(value) => byte_count(value).map(Value::from).ok_or_else(|| format!("Invalid {label}.")),
            None => Err(format!("Invalid {label}.")),
        }
    };
    let mut decoded = Map::new();
    decoded.insert("freeBytes".to_owned(), count("freeBytes", "free space")?);
    decoded.insert("totalBytes".to_owned(), count("totalBytes", "disk size")?);
    if disk.contains_key("userBytes") {
        decoded.insert("userBytes".to_owned(), count("userBytes", "user files")?);
    }
    Ok(Value::Object(decoded))
}

/// `byteCount`: a safe, non-negative integer (`2.0` counts, as in JavaScript).
fn byte_count(value: &Value) -> Option<u64> {
    let number = value.as_f64()?;
    let whole = number.fract() == 0.0 && (0.0..=MAX_SAFE_INTEGER as f64).contains(&number);
    whole.then_some(number as u64)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn removable_runtimes_are_bytes_and_providers() {
        let runtimes = RemovableRuntimes { bytes: 42, providers: vec!["codex", "grok"] };
        assert_eq!(removable(&runtimes), json!({ "bytes": 42, "providers": ["codex", "grok"] }));
    }

    #[test]
    fn the_location_request_is_that_of_the_contract() {
        assert_eq!(open_location_input(&json!({ "agentId": "a1" })), Ok("a1".to_owned()));
        assert_eq!(open_location_input(&json!([])), Err("Invalid location request.".to_owned()));
        assert_eq!(open_location_input(&Value::Null), Err("Invalid location request.".to_owned()));
        assert_eq!(open_location_input(&json!({ "agentId": "" })), Err("Invalid agent.".to_owned()));
        assert_eq!(open_location_input(&json!({ "agentId": 3 })), Err("Invalid agent.".to_owned()));
        assert_eq!(open_location_input(&json!({ "agentId": "x".repeat(129) })), Err("Invalid agent.".to_owned()));
    }

    #[test]
    fn the_disk_of_the_data_folder_has_numbers_and_a_missing_folder_has_none() {
        let folder = tempfile::tempdir().unwrap();
        let disk = disk_space(folder.path());
        let free = disk["freeBytes"].as_u64().expect("free bytes");
        let total = disk["totalBytes"].as_u64().expect("total bytes");
        assert!(free <= total && total > 0, "{disk}");
        assert_eq!(disk_space(&folder.path().join("missing")), no_disk());
    }

    #[test]
    fn the_machine_load_of_another_server_keeps_its_five_numbers() {
        assert_eq!(
            decode_machine_load(&json!({
                "cpuPercent": 12, "cpuMillicores": 960.0, "memoryAvailableBytes": 4, "memoryTotalBytes": 16, "gpuPercent": null, "x": 1
            })),
            Ok(json!({
                "cpuPercent": 12, "cpuMillicores": 960, "memoryAvailableBytes": 4, "memoryTotalBytes": 16, "gpuPercent": null
            }))
        );
        assert!(decode_machine_load(&json!({ "cpuPercent": 101, "cpuMillicores": 1 })).is_err());
        // The lists of a newer host pass; a list that is not valid is left out, the reading stays.
        let lists = decode_machine_load(&json!({
            "cpuMillicores": 1,
            "gpus": [{ "name": "Card A", "percent": 12, "extra": 1 }, { "name": "Card B", "percent": null }],
            "disks": [{ "name": "", "mount": "C:", "freeBytes": 1, "totalBytes": 2 }],
        }))
        .unwrap();
        assert_eq!(lists["gpus"], json!([{ "name": "Card A", "percent": 12 }, { "name": "Card B", "percent": null }]));
        assert_eq!(lists["disks"], json!([{ "name": "", "mount": "C:", "freeBytes": 1, "totalBytes": 2 }]));
        let bad = decode_machine_load(&json!({
            "cpuMillicores": 1,
            "gpus": [{ "name": "Card", "percent": 101 }],
            "disks": [{ "name": "", "mount": "C:", "freeBytes": 3, "totalBytes": 2 }],
        }))
        .unwrap();
        assert!(bad.get("gpus").is_none() && bad.get("disks").is_none());
        assert!(decode_machine_load(&json!({ "cpuMillicores": 1 })).unwrap().get("gpus").is_none());
        assert!(decode_machine_load(&json!({ "cpuPercent": 1 })).is_err());
        assert!(decode_machine_load(&json!([])).is_err());
    }

    #[test]
    fn the_use_of_another_server_is_checked() {
        let part = json!({ "kind": "agent", "share": 10_000, "agents": [{ "id": "a", "name": "A", "avatarSeed": "s:1", "avatarHue": 30 }] });
        let answer = json!({ "cpu": { "parts": [part] }, "memory": null, "memoryTotalBytes": 16 });
        assert_eq!(decode_computer_usage(&answer), Ok(answer.clone()));
        let mut extra = answer.clone();
        extra["cpu"]["parts"][0]["path"] = json!("/work");
        assert_eq!(decode_computer_usage(&extra), Ok(answer));
        assert!(decode_computer_usage(&json!({ "cpu": null })).is_err());
        assert!(decode_computer_usage(&json!({ "cpu": { "parts": [{ "kind": "robot", "share": 1, "agents": [] }] }, "memory": null, "memoryTotalBytes": null })).is_err());
    }

    #[test]
    fn the_metrics_of_an_older_server_keep_their_numbers() {
        let answer = json!({
            "diskUsedBytes": 70, "diskFreeBytes": 30, "diskTotalBytes": 100, "memoryAvailableBytes": 2,
            "memoryTotalBytes": 4, "cpuPercent": 7, "cpuMillicores": 8000, "checkedAt": "2026-12-15T10:00:00.000Z", "x": 1
        });
        assert_eq!(
            decode_machine_metrics(&answer),
            Ok(json!({
                "diskUsedBytes": 70, "diskFreeBytes": 30, "diskTotalBytes": 100, "memoryAvailableBytes": 2,
                "memoryTotalBytes": 4, "cpuPercent": 7, "cpuMillicores": 8000, "gpuPercent": null,
                "checkedAt": "2026-12-15T10:00:00.000Z"
            }))
        );
        let mut gpu = answer.clone();
        gpu["gpuPercent"] = json!(40);
        assert_eq!(decode_machine_metrics(&gpu).unwrap()["gpuPercent"], 40);
        gpu["gpuPercent"] = json!(101);
        assert!(decode_machine_metrics(&gpu).is_err());
        let mut missing = answer.clone();
        missing.as_object_mut().unwrap().remove("diskFreeBytes");
        assert!(decode_machine_metrics(&missing).is_err());
        assert!(decode_machine_metrics(&json!([])).is_err());
    }

    #[test]
    fn the_remote_answer_is_decoded_as_decode_storage_disk_does() {
        assert_eq!(
            decode_disk(&json!({ "freeBytes": 1, "totalBytes": null })),
            Ok(json!({ "freeBytes": 1, "totalBytes": null }))
        );
        assert_eq!(
            decode_disk(&json!({ "freeBytes": 2.0, "totalBytes": 3, "userBytes": null, "other": 1 })),
            Ok(json!({ "freeBytes": 2, "totalBytes": 3, "userBytes": null }))
        );
        assert_eq!(decode_disk(&json!([])), Err("Invalid disk space.".to_owned()));
        assert_eq!(decode_disk(&json!({ "totalBytes": 1 })), Err("Invalid free space.".to_owned()));
        assert_eq!(decode_disk(&json!({ "freeBytes": -1, "totalBytes": 1 })), Err("Invalid free space.".to_owned()));
        assert_eq!(decode_disk(&json!({ "freeBytes": 1, "totalBytes": 1.5 })), Err("Invalid disk size.".to_owned()));
        assert_eq!(
            decode_disk(&json!({ "freeBytes": 1, "totalBytes": 1, "userBytes": 9_007_199_254_740_992_u64 })),
            Err("Invalid user files.".to_owned())
        );
    }
}
