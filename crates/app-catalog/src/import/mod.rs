//! Agent import (`src/main/ipc/agent-import-handlers.ts`): an agent export (zip) or a Hermes Agent home folder, here
//! or on a joined host (`agent-import-v1`, `agent-import-v2`, `hermes-import-v1`), and the export skills that the
//! renderer shows (`resources/agent-import/<source>/SKILL.md`).
pub mod archive;
pub mod contract;
pub mod hermes;
pub mod hermes_reader;
pub mod manifest;
pub mod service;
mod uploads;

use std::path::{Path, PathBuf};
use std::sync::Arc;

use codebot_app_services::servers::LOCAL_SERVER_ID;
use codebot_app_services::{AppServices, RemoteRequestInit, ServiceError};
use codebot_bridge::protocol::RpcError;
use codebot_bridge::server::Registry;
use serde_json::{Value, json};

use self::hermes::HermesImportService;
use self::service::{AgentImportService, service_error};
use crate::agent_text::text;
use crate::error::{ChannelError, Outcome};
use crate::node_file::io_error;
use crate::scope;

/// The request channels of `IPC_ENDPOINTS.agentImport`.
pub const METHODS: &[&str] = &[
    "agent-import:choose",
    "agent-import:apply",
    "agent-import:discard",
    "agent-import:read-skill",
    "agent-import:save-skill",
    "agent-import:read-hermes",
    "agent-import:choose-hermes",
    "agent-import:apply-hermes",
    "agent-import:discard-hermes",
];

/// The scoped channels, which route a call for another server themselves.
pub const REMOTE: &[&str] = &[
    "agent-import:choose",
    "agent-import:apply",
    "agent-import:discard",
    "agent-import:read-hermes",
    "agent-import:apply-hermes",
    "agent-import:discard-hermes",
];

const AGENT_IMPORT_CAPABILITY: &str = "agent-import-v1";
const AGENT_IMPORT_V2_CAPABILITY: &str = "agent-import-v2";
const HERMES_IMPORT_CAPABILITY: &str = "hermes-import-v1";
/// `AGENT_IMPORT_UPLOAD_BYTES`.
const UPLOAD_BYTES: u64 = 100 * 1024 * 1024;
/// `AGENT_IMPORT_UPLOAD_TIMEOUT_MS`.
const UPLOAD_TIMEOUT_MS: u64 = 10 * 60_000 + 30_000;

/// The agent import of the app: its services and the folder of the export skills.
pub struct AgentImport {
    services: AppServices,
    import: AgentImportService,
    hermes: HermesImportService,
    export_skills: PathBuf,
}

/// `exportSkillDirectory`: `agent-import` of the app's resources; a development run, the repository's
/// `resources/agent-import` (the resource folder is then `<repository>/.codebot-build`).
pub fn export_skill_directory(resources: Option<&Path>, packaged: bool) -> PathBuf {
    let resources = resources.map(Path::to_path_buf).unwrap_or_default();
    if packaged {
        return resources.join("agent-import");
    }
    let bundled = resources.join("agent-import");
    if bundled.is_dir() {
        return bundled;
    }
    resources.parent().map_or(bundled.clone(), |repository| repository.join("resources").join("agent-import"))
}

fn not_supported(key: &str) -> ChannelError {
    ChannelError::plain(text(key))
}

fn remote_error(error: ServiceError) -> ChannelError {
    service_error(error)
}

/// `dialog.showOpenDialog(...)`: the first path, or none when the dialog was canceled.
fn first_path(answer: &Value) -> Option<PathBuf> {
    if answer.get("canceled").and_then(Value::as_bool) == Some(true) {
        return None;
    }
    let path = answer.get("filePaths")?.as_array()?.first()?.as_str()?;
    (!path.is_empty()).then(|| PathBuf::from(path))
}

impl AgentImport {
    pub fn new(services: AppServices, user_data: PathBuf, export_skills: PathBuf) -> Self {
        Self {
            import: AgentImportService::new(services.clone(), user_data.clone()),
            hermes: HermesImportService::new(services.clone(), user_data),
            services,
            export_skills,
        }
    }

    /// The exports that other computers send to this one.
    pub fn exports(&self) -> &AgentImportService {
        &self.import
    }

    /// `chooseExport()`.
    async fn choose_export(&self) -> Outcome<Option<PathBuf>> {
        let options = json!({
            "title": text("dialog.chooseAgentExport"),
            "properties": ["openFile"],
            "filters": [{ "name": text("dialog.filter.agentExports"), "extensions": ["zip"] }],
        });
        let answer = self.services.shell().show_open_dialog(options).await.map_err(service_error)?;
        Ok(first_path(&answer))
    }

    /// `chooseHermesFolder()`.
    async fn choose_hermes_folder(&self) -> Outcome<Option<PathBuf>> {
        let options = json!({
            "title": text("dialog.chooseHermesFolder"),
            "defaultPath": hermes_reader::hermes_root().to_string_lossy(),
            "properties": ["openDirectory", "showHiddenFiles"],
        });
        let answer = self.services.shell().show_open_dialog(options).await.map_err(service_error)?;
        Ok(first_path(&answer))
    }

    async fn require_capability(&self, server_id: &str, capability: &str, refusal: &str) -> Outcome<()> {
        if self.services.servers().supports_capability(server_id, capability).await {
            Ok(())
        } else {
            Err(not_supported(refusal))
        }
    }

    /// `stageRemote(serverId)`: the export is sent to the host (in parts when it can take them).
    async fn stage_remote(&self, server_id: &str) -> Outcome<Value> {
        self.require_capability(server_id, AGENT_IMPORT_CAPABILITY, "error.team.agentImportUnsupported").await?;
        let Some(path) = self.choose_export().await? else { return Ok(Value::Null) };
        let info = std::fs::metadata(&path).map_err(|error| io_error(&error, "stat", Some(&path), None))?;
        if !info.is_file() || info.len() == 0 {
            return Err(ChannelError::plain(text("error.import.chooseZip")));
        }
        let servers = self.services.servers();
        if servers.supports_capability(server_id, AGENT_IMPORT_V2_CAPABILITY).await {
            let path_text = path.to_string_lossy();
            return servers.stage_agent_import_in_parts(server_id, &path_text, info.len()).await.map_err(remote_error);
        }
        if info.len() > UPLOAD_BYTES {
            return Err(ChannelError::plain(text("error.import.remoteZipTooLargeOldHost")));
        }
        let read = path.clone();
        let bytes = tokio::task::spawn_blocking(move || std::fs::read(&read))
            .await
            .map_err(|error| ChannelError::plain(error.to_string()))?
            .map_err(|error| io_error(&error, "open", Some(&path), None))?;
        servers.stage_agent_import(server_id, bytes).await.map_err(remote_error)
    }

    /// The apply of a host, then its result's agents as the host lists them.
    async fn apply_remote(&self, server_id: &str, route: &str, body: Value) -> Outcome<Value> {
        let servers = self.services.servers();
        let init = RemoteRequestInit { timeout_ms: Some(UPLOAD_TIMEOUT_MS), ..RemoteRequestInit::post(body) };
        let result =
            servers.request_decoded(server_id, route, init, contract::decode_remote_result).await.map_err(remote_error)?;
        let agents = servers
            .request_decoded(server_id, "/v1/agents", RemoteRequestInit::default(), contract::decode_agent_summaries)
            .await
            .map_err(remote_error)?;
        Ok(contract::resolve_remote_result(result, &agents))
    }

    async fn discard_remote(&self, server_id: &str, route: &str, token: &str) -> Outcome<Value> {
        let init = RemoteRequestInit::post(json!({ "token": token }));
        self.services.servers().request_decoded(server_id, route, init, |_| Ok(Value::Null)).await.map_err(remote_error)?;
        Ok(Value::Null)
    }

    /// `readFile(join(exportSkillDirectory, source, "SKILL.md"), "utf8")`.
    async fn read_skill(&self, source: &str) -> Outcome<Value> {
        let path = self.export_skills.join(source).join("SKILL.md");
        let read = path.clone();
        let bytes = tokio::task::spawn_blocking(move || std::fs::read(&read))
            .await
            .map_err(|error| ChannelError::plain(error.to_string()))?
            .map_err(|error| io_error(&error, "open", Some(&path), None))?;
        Ok(json!(String::from_utf8_lossy(&bytes)))
    }

    /// `saveSkill(source)`: a copy of the export skill where the person chooses.
    async fn save_skill(&self, source: &str) -> Outcome<Value> {
        #[allow(deprecated)]
        let downloads = std::env::home_dir().unwrap_or_default().join("Downloads");
        let options = json!({
            "title": text("dialog.saveExportSkill"),
            "defaultPath": downloads.join("SKILL.md").to_string_lossy(),
            "filters": [{ "name": "Markdown", "extensions": ["md"] }],
        });
        let answer = self.services.shell().show_save_dialog(options).await.map_err(service_error)?;
        let target = answer.get("filePath").and_then(Value::as_str).filter(|path| !path.is_empty());
        let (Some(target), false) = (target, answer.get("canceled").and_then(Value::as_bool) == Some(true)) else {
            return Ok(json!({ "saved": false }));
        };
        let (from, to) = (self.export_skills.join(source).join("SKILL.md"), PathBuf::from(target));
        tokio::task::spawn_blocking(move || {
            std::fs::copy(&from, &to).map(drop).map_err(|error| io_error(&error, "copyfile", Some(&from), Some(&to)))
        })
        .await
        .map_err(|error| ChannelError::plain(error.to_string()))??;
        Ok(json!({ "saved": true }))
    }

    /// One agent import channel call, as `agentImportIpcHandlers` answers it.
    pub async fn call(&self, method: &str, params: Value) -> Outcome<Value> {
        match method {
            "agent-import:read-skill" => {
                let source = contract::parse_skill_source(Some(&params))?;
                return self.read_skill(source).await;
            }
            "agent-import:save-skill" => {
                let source = contract::parse_skill_source(Some(&params))?;
                return self.save_skill(source).await;
            }
            "agent-import:choose-hermes" => {
                let Some(folder) = self.choose_hermes_folder().await? else { return Ok(Value::Null) };
                let preview = self.hermes.stage(&hermes_reader::profile_root(&folder)).await?;
                if preview.is_null() {
                    return Err(ChannelError::plain(text("error.import.hermesNoProfiles")));
                }
                return Ok(preview);
            }
            _ => {}
        }
        let (server_id, payload) = scope::parse(&params)?;
        let local = server_id == LOCAL_SERVER_ID;
        match method {
            "agent-import:choose" if local => match self.choose_export().await? {
                Some(path) => self.import.stage(&path).await,
                None => Ok(Value::Null),
            },
            "agent-import:choose" => self.stage_remote(server_id).await,
            "agent-import:apply" => {
                let (token, keys, channel_keys) = contract::parse_apply(payload)?;
                if local {
                    return self.import.apply(&token, &keys, &channel_keys).await;
                }
                self.require_capability(server_id, AGENT_IMPORT_CAPABILITY, "error.team.agentImportUnsupported").await?;
                let body = json!({
                    "token": token,
                    "keys": keys,
                    "channelKeys": channel_keys,
                    "timezone": service::system_timezone(),
                });
                self.apply_remote(server_id, "/v1/agent-import/apply", body).await
            }
            "agent-import:discard" | "agent-import:discard-hermes" => {
                let token = scope::require_string(payload, "token", crate::js::IDENTIFIER_LIMIT)?.to_owned();
                let hermes = method == "agent-import:discard-hermes";
                if local {
                    if hermes { self.hermes.discard(&token) } else { self.import.discard(&token) }
                    return Ok(Value::Null);
                }
                let (capability, refusal, route) = if hermes {
                    (HERMES_IMPORT_CAPABILITY, "error.team.hermesImportUnsupported", "/v1/hermes-import/discard")
                } else {
                    (AGENT_IMPORT_CAPABILITY, "error.team.agentImportUnsupported", "/v1/agent-import/discard")
                };
                self.require_capability(server_id, capability, refusal).await?;
                self.discard_remote(server_id, route, &token).await
            }
            "agent-import:read-hermes" if local => self.hermes.stage(&hermes_reader::hermes_root()).await,
            "agent-import:read-hermes" => {
                self.require_capability(server_id, HERMES_IMPORT_CAPABILITY, "error.team.hermesImportUnsupported").await?;
                let init = RemoteRequestInit::post(json!({}));
                self.services
                    .servers()
                    .request_decoded(server_id, "/v1/hermes-import/read", init, contract::decode_hermes_read)
                    .await
                    .map_err(remote_error)
            }
            "agent-import:apply-hermes" => {
                let (token, choices, body) = contract::parse_apply_hermes(payload)?;
                if local {
                    return self.hermes.apply(&token, &choices).await;
                }
                self.require_capability(server_id, HERMES_IMPORT_CAPABILITY, "error.team.hermesImportUnsupported").await?;
                self.apply_remote(server_id, "/v1/hermes-import/apply", body).await
            }
            _ => Err(ChannelError::plain(format!("Unknown agent import channel {method}."))),
        }
    }
}

/// Registers the channels of [`METHODS`] (`agentImportIpcHandlers`).
pub fn register(registry: &mut Registry, import: &Arc<AgentImport>) {
    for method in METHODS {
        let import = Arc::clone(import);
        registry.register(method, move |request| {
            let import = Arc::clone(&import);
            async move { import.call(&request.method, request.params).await.map_err(RpcError::from) }
        });
    }
}
