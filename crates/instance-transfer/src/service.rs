//! `InstanceTransferService` (`src/main/instance-transfer-service.ts`) on the shared app services: `summary`,
//! `prepareExport` + `write`, `stage`, `apply`, `discard` and `keepCopiedSettings`.
//!
//! Done: agents (profile, avatar, skills, workspace files, routines with runs, memories and their selection,
//! notification settings), the shared folder, `signedIn` and the settings read (MCP servers, custom providers and
//! agents, sidebar, routine flows), the chat history of the agents, the channels (members, memories, routines with
//! runs, messages with their files), the webhook routines and the shared skills (`history.rs`, `channels.rs`,
//! `webhooks.rs`, `shared_skills.rs`; the app's ports are `parts.rs`). Each of those ports is optional: without it
//! the step is left out.
use std::collections::{HashMap, HashSet};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, PoisonError};

use base64::Engine;
use codebot_app_catalog::agent_text::{source_text, text};
use codebot_app_catalog::error::{ChannelError, Outcome};
use codebot_app_catalog::import::archive::{self, Archive, Entry, Limits, MANIFEST_MAX_BYTES};
use codebot_app_catalog::import::service::{bounded, system_timezone};
use codebot_app_services::{AppServices, AvatarImage, ServiceError};
use serde_json::{Map, Value, json};

use crate::extras::TransferExtras;
use crate::parts::TransferParts;
use crate::channels::{ChannelExport, ChannelImport, export_channels, import_channel, map_run_ids, runs_of, transfer_routine};
use crate::history::{HistoryImport, export_history, import_history};
use crate::members::{export_member_preferences, import_member_preferences};
use crate::shared_skills::{export_shared_skills, import_shared_skills};
use crate::webhooks::{import_webhook_routines, read_webhook_routines};
use crate::copy::{ZIP_TAIL_BYTES, copy_manifest_bytes, copy_tail, zip_directory};
use crate::manifest::{
    INSTANCE_TRANSFER_FORMAT, INSTANCE_TRANSFER_MANIFEST, INSTANCE_TRANSFER_VERSION, SHARED_FOLDER, agent_prefix,
    decode_transfer_manifest,
};
use crate::ports::TransferPreferenceAgents;
use crate::preferences::{apply_preferences, hidden_agent_was_stopped, read_preferences};
use crate::redaction::Redaction;
use crate::runs::decode_runs;
use crate::uploads::Uploads;
use crate::workflows::{WorkflowIds, export_workflows, import_workflows};
use crate::workspace::{FileEntry, is_workspace_skipped, skill_folders, walk, workspace_files};
use crate::zip::{ZipEntry, local_now_ms, write_zip};

/// `INSTANCE_TRANSFER_LIMITS` and the limits of the service.
const ARCHIVE_FILES: usize = 50_000;
const ARCHIVE_BYTES: u64 = 2 * 1024 * 1024 * 1024 - 1;
const AGENTS_LIMIT: usize = 100;
const AGENT_SKILLS: usize = 32;
const ROUTINE_RUNS_PAGE: usize = 100;
const SKILL_STAGING: &str = ".codebot/import-skills";
pub const LOCAL_OWNER: &str = "local";

pub fn archive_limits() -> Limits {
    Limits {
        files: ARCHIVE_FILES,
        bytes: Some((ARCHIVE_BYTES, source_text("error.import.transferTooLarge", &[]))),
        expanded_too_large: source_text("error.import.transferTooLarge", &[]),
        invalid: source_text("error.import.transferNotFile", &[]),
    }
}

fn plain(message: impl Into<String>) -> ChannelError {
    ChannelError::plain(message)
}

pub fn service_error(error: ServiceError) -> ChannelError {
    ChannelError { message: error.message, reference: error.reference }
}

fn field<'a>(value: &'a Value, key: &str) -> &'a str {
    value.get(key).and_then(Value::as_str).unwrap_or_default()
}

async fn blocking<T: Send + 'static>(work: impl FnOnce() -> Outcome<T> + Send + 'static) -> Outcome<T> {
    tokio::task::spawn_blocking(work).await.map_err(|error| plain(error.to_string()))?
}

fn io_failure(error: &std::io::Error) -> ChannelError {
    plain(error.to_string())
}

struct Staged {
    owner: String,
    temporary: bool,
    path: PathBuf,
    fingerprint: String,
    limits: Limits,
    manifest: Value,
    avatars: HashMap<String, AvatarImage>,
    /// `routineIds`: the routine key of the file to the new routine id, filled while the agents are imported.
    routine_ids: Mutex<HashMap<String, String>>,
    /// `runIds`: the run id of the file to the new run id.
    run_ids: Mutex<HashMap<String, String>>,
}

/// The settings of the app that the service reads and writes (`InstanceTransferOptions`).
pub struct InstanceTransferOptions {
    pub services: AppServices,
    pub shared_root: PathBuf,
    pub upload_directory: Option<PathBuf>,
    pub app_version: String,
}

/// `reportUploadProgress({ serverId, sent, total })` (`instance-transfer:upload-progress`).
pub type ReportUploadProgress = std::sync::Arc<dyn Fn(Value) + Send + Sync>;

pub struct InstanceTransfer {
    options: InstanceTransferOptions,
    staged: std::sync::Arc<Mutex<HashMap<String, Staged>>>,
    extras: TransferExtras,
    parts: TransferParts,
    upload_ttl: std::time::Duration,
    upload_progress: Option<ReportUploadProgress>,
    pub(crate) uploads: Uploads,
}

/// `PreparedExport`: the zip entries and the warnings; `write` makes the file.
pub struct PreparedExport {
    entries: Vec<ZipEntry>,
    warnings: Vec<String>,
}

impl PreparedExport {
    pub fn warnings(&self) -> &[String] {
        &self.warnings
    }

    /// `write(path)`: `{ saved, fileName, warnings }`.
    pub async fn write(self, path: &Path) -> Outcome<Value> {
        let target = path.to_owned();
        let Self { entries, mut warnings } = self;
        let gone = blocking(move || {
            write_zip(&target, entries, Box::new(local_now_ms)).map_err(|error| io_failure(&error))
        })
        .await?;
        if gone > 0 {
            warnings.push(source_text("error.import.transferFilesGone", &[("count", &gone.to_string())]));
        }
        let name = path.file_name().map(|name| name.to_string_lossy().into_owned()).unwrap_or_default();
        Ok(json!({ "saved": true, "fileName": name, "warnings": warnings }))
    }
}

struct AgentsAdapter<'a>(&'a AppServices);

#[async_trait::async_trait]
impl TransferPreferenceAgents for AgentsAdapter<'_> {
    async fn update_agent(&self, input: Value) -> crate::ports::Outcome<Value> {
        self.0.agents().update_agent(input, None, false).await.map_err(|error| Some(error.to_string()))
    }
    async fn set_agent_hidden(&self, input: Value) -> crate::ports::Outcome<Value> {
        self.0.agents().set_agent_hidden(input).await.map_err(|error| Some(error.to_string()))
    }
}

fn is_shared_data(name: &str) -> bool {
    let lower = name.to_lowercase();
    ["data", "transfers"].iter().any(|folder| lower == *folder || lower.starts_with(&format!("{folder}/")))
}

fn extension(mime: &str) -> &'static str {
    match mime {
        "image/png" => "png",
        "image/jpeg" => "jpg",
        _ => "webp",
    }
}

fn read_file(path: PathBuf) -> Box<dyn FnOnce() -> std::io::Result<Vec<u8>> + Send> {
    Box::new(move || std::fs::read(path))
}

fn file_entries(prefix: &str, files: Vec<FileEntry>, bytes: &mut u64, entries: &mut Vec<ZipEntry>) {
    for file in files {
        *bytes += file.size;
        entries.push(ZipEntry {
            name: format!("{prefix}/{}", file.name),
            read: read_file(file.path),
            executable: Some(file.executable),
        });
    }
}

/// A map of ids as JSON (the history and the channels read it) and back.
fn ids_map(ids: &HashMap<String, String>) -> Map<String, Value> {
    ids.iter().map(|(key, id)| (key.clone(), json!(id))).collect()
}

fn strings_of(map: Map<String, Value>) -> impl Iterator<Item = (String, String)> {
    map.into_iter().filter_map(|(key, value)| value.as_str().map(|id| (key, id.to_owned())))
}

fn transfer_routines(agent: &Value) -> Vec<Value> {
    let mut all = agent["routines"].as_array().cloned().unwrap_or_default();
    all.extend(agent["oneTimeRoutines"].as_array().cloned().unwrap_or_default());
    all
}

impl InstanceTransfer {
    pub fn new(options: InstanceTransferOptions) -> Self {
        Self {
            options,
            staged: std::sync::Arc::new(Mutex::new(HashMap::new())),
            extras: TransferExtras::default(),
            parts: TransferParts::default(),
            upload_ttl: crate::ttl::UPLOAD_TTL,
            upload_progress: None,
            uploads: Uploads::default(),
        }
    }

    /// The server identity, the server preferences and the owner of this server (each is optional).
    pub fn with_extras(mut self, extras: TransferExtras) -> Self {
        self.extras = extras;
        self
    }

    /// The channel store, the shared skills and the webhook routines of the app (each is optional).
    pub fn with_parts(mut self, parts: TransferParts) -> Self {
        self.parts = parts;
        self
    }

    /// Where the progress of an upload in parts goes: the payload of `instance-transfer:upload-progress`.
    pub fn with_upload_progress(mut self, report: ReportUploadProgress) -> Self {
        self.upload_progress = Some(report);
        self
    }

    pub(crate) fn upload_progress(&self, server_id: &str) -> Option<crate::remote_chunks::UploadProgress> {
        let report = std::sync::Arc::clone(self.upload_progress.as_ref()?);
        let server_id = server_id.to_owned();
        Some(std::sync::Arc::new(move |sent, total| report(json!({ "serverId": server_id, "sent": sent, "total": total }))))
    }

    /// The time that an uploaded (temporary) file stays staged; `UPLOAD_TTL_MS` unless a test shortens it.
    pub fn with_upload_ttl(mut self, ttl: std::time::Duration) -> Self {
        self.upload_ttl = ttl;
        self
    }

    pub fn extras(&self) -> &TransferExtras {
        &self.extras
    }

    pub fn services(&self) -> &AppServices {
        &self.options.services
    }

    /// `summary()`.
    pub async fn summary(&self) -> Outcome<Value> {
        let agents = self.services().agents();
        let mut out = Vec::new();
        for agent in agents.list_agents().await.map_err(service_error)? {
            let workspace = PathBuf::from(field(&agent, "workspacePath"));
            let (files, skills) = {
                let workspace = workspace.clone();
                blocking(move || {
                    Ok((
                        workspace_files(&workspace).unwrap_or_default(),
                        skill_folders(&workspace).unwrap_or_default().len(),
                    ))
                })
                .await?
            };
            let id = field(&agent, "id");
            let mut item = Map::new();
            for key in ["id", "name", "title", "avatarSeed", "avatarHue", "avatarUrl"] {
                if let Some(value) = agent.get(key) {
                    item.insert(key.into(), value.clone());
                }
            }
            item.insert("skillCount".into(), json!(skills));
            item.insert("routineCount".into(), json!(agents.list_routines(id).await.map_err(service_error)?.len()));
            item.insert("memoryCount".into(), json!(agents.list_memories(id).await.map_err(service_error)?.len()));
            item.insert("fileCount".into(), json!(files.len()));
            item.insert("fileBytes".into(), json!(files.iter().map(|file| file.size).sum::<u64>()));
            out.push(Value::Object(item));
        }
        Ok(json!({ "agents": out }))
    }

    /// `prepareExport(input, limits)` for the person at this computer.
    pub async fn prepare_export(&self, input: &Value, limits: &Limits) -> Outcome<PreparedExport> {
        self.prepare_export_for(input, limits, None).await
    }

    /// `prepareExport(input, limits, exporter, { sharedSkills })`: `exporter` is the member who asks (none: this
    /// computer); the owner notification level of the server goes only into a file for the owner.
    pub async fn prepare_export_for(&self, input: &Value, limits: &Limits, exporter: Option<&str>) -> Outcome<PreparedExport> {
        let agents_service = self.services().agents();
        let all = agents_service.list_agents().await.map_err(service_error)?;
        let ids = input["agentIds"].as_array().cloned().unwrap_or_default();
        let mut agents: Vec<Value> = Vec::new();
        for id in &ids {
            match all.iter().find(|agent| agent["id"] == *id) {
                Some(agent) => agents.push(agent.clone()),
                None => return Err(plain(text("error.import.agentNotInExport"))),
            }
        }
        let flag = |name: &str| input[name] == Value::Bool(true);
        let (mut entries, mut warnings, mut bytes): (Vec<ZipEntry>, Vec<String>, u64) = (Vec::new(), Vec::new(), 0);
        let mut keys: Vec<(String, String)> = Vec::new();
        for (index, agent) in agents.iter().enumerate() {
            let id = field(agent, "id");
            let valid = codebot_app_catalog::import::manifest::is_import_key(agent.get("id"));
            keys.push((id.to_owned(), if valid { id.to_owned() } else { format!("agent-{}", index + 1) }));
        }
        let key_of = |id: &str| keys.iter().find(|(known, _)| known == id).map(|(_, key)| key.clone()).unwrap_or_default();
        let mut manifest_agents = Vec::new();
        for agent in &agents {
            let id = field(agent, "id");
            let key = key_of(id);
            let prefix = agent_prefix(&key);
            let mut avatar = Value::Null;
            if let Some(resolved) = agents_service.resolve_avatar(id).await {
                let name = format!("{prefix}avatar.{}", extension(field(&resolved, "mimeType")));
                entries.push(ZipEntry { name: name.clone(), read: read_file(PathBuf::from(field(&resolved, "path"))), executable: None });
                avatar = json!(name);
            }
            let workspace = PathBuf::from(field(agent, "workspacePath"));
            let folders = { let workspace = workspace.clone(); blocking(move || skill_folders(&workspace).map_err(|error| io_failure(&error))).await? };
            if folders.len() > AGENT_SKILLS {
                warnings.push(source_text(
                    "error.import.transferSkillLimit",
                    &[("name", field(agent, "name")), ("limit", &AGENT_SKILLS.to_string()), ("total", &folders.len().to_string())],
                ));
            }
            let mut skills = Vec::new();
            for skill in folders.into_iter().take(AGENT_SKILLS) {
                let folder = format!("{prefix}skills/{}", skill.slug);
                file_entries(&folder, skill.files, &mut bytes, &mut entries);
                skills.push(json!(folder));
            }
            let mut files = Value::Null;
            if flag("includeFiles") {
                let found = { let workspace = workspace.clone(); blocking(move || walk(&workspace, &is_workspace_skipped).map_err(|error| io_failure(&error))).await? };
                if !found.is_empty() {
                    let folder = format!("{prefix}workspace");
                    file_entries(&folder, found, &mut bytes, &mut entries);
                    files = json!(folder);
                }
            }
            let mut routines = Vec::new();
            for routine in agents_service.list_routines(id).await.map_err(service_error)? {
                let mut item = transfer_routine(&routine);
                if flag("includeHistory") {
                    let page = json!({ "agentId": id, "routineId": routine["id"], "limit": ROUTINE_RUNS_PAGE });
                    // `runsOf`: a failed read leaves the runs out.
                    if let Some(runs) = runs_of(agents_service.list_routine_runs(page, true).await) {
                        item["runs"] = runs;
                    }
                }
                routines.push(item);
            }
            let once: Vec<Value> = routines.iter().filter(|routine| routine["schedule"]["kind"] == "once").cloned().collect();
            let selection = agents_service.get_memory_selection(id).await.map_err(service_error)?;
            let selections: HashMap<String, Value> = selection["selections"]
                .as_array()
                .into_iter()
                .flatten()
                .filter(|item| item["userControlled"] == Value::Bool(true))
                .map(|item| (field(item, "memoryId").to_owned(), item["inclusion"].clone()))
                .collect();
            let memories: Vec<Value> = agents_service
                .list_memories(id)
                .await
                .map_err(service_error)?
                .iter()
                .map(|memory| match selections.get(field(memory, "id")).filter(|value| !value.is_null()) {
                    Some(inclusion) => json!({ "text": memory["text"], "inclusion": inclusion }),
                    None => json!({ "text": memory["text"] }),
                })
                .collect();
            let mut item = Map::new();
            item.insert("key".into(), json!(key));
            for name in ["name", "title", "description", "avatarSeed", "avatarHue"] {
                item.insert(name.into(), agent[name].clone());
            }
            for name in ["avatarColor", "chatColor"] {
                if agent.get(name).is_some_and(|value| !value.is_null() && value != "") {
                    item.insert(name.into(), agent[name].clone());
                }
            }
            item.insert("avatar".into(), avatar);
            for name in ["provider", "model", "reasoningEffort", "notifications"] {
                item.insert(name.into(), agent[name].clone());
            }
            if agent.get("busyMessageMode").is_some_and(|value| !value.is_null() && value != "") {
                item.insert("busyMessageMode".into(), agent["busyMessageMode"].clone());
            }
            if agent.get("taskLimit").is_some_and(|value| !value.is_null()) {
                item.insert("taskLimit".into(), agent["taskLimit"].clone());
            }
            item.insert("skills".into(), json!(skills));
            item.insert("files".into(), files);
            item.insert("routines".into(), json!(routines.iter().filter(|routine| routine["schedule"]["kind"] != "once").collect::<Vec<_>>()));
            if !once.is_empty() {
                item.insert("oneTimeRoutines".into(), json!(once));
            }
            item.insert("memories".into(), json!(memories));
            if let Some(port) = &self.parts.agent_preferences {
                item.insert("preferences".into(), read_preferences(agent, port.as_ref()).await);
            }
            if flag("includeHistory") {
                let (index, size) = export_history(agents_service.as_ref(), (id, field(agent, "name")), &prefix, &keys, &mut entries, &mut warnings).await?;
                bytes += size;
                if let Some(index) = index {
                    item.insert("history".into(), json!(index));
                }
            }
            let hooks = read_webhook_routines(self.parts.webhooks.as_deref(), json!({ "kind": "agent", "id": id })).await;
            if !hooks.is_empty() {
                item.insert("webhookRoutines".into(), json!(hooks));
            }
            manifest_agents.push(Value::Object(item));
        }
        // The channels, then the shared folder, the shared skills (TRANSFER-2).
        let with_messages = match input.get("includeChannelMessages") {
            Some(Value::Bool(messages)) => *messages,
            _ => flag("includeHistory"),
        };
        let exported = export_channels(
            &ChannelExport { agents: agents_service.as_ref(), parts: &self.parts, keys: &keys, with_messages },
            &mut entries,
            &mut warnings,
        )
        .await?;
        bytes += exported.bytes;
        let channel_keys = &exported.keys;
        let mut shared = Value::Null;
        if flag("includeFiles") {
            let root = self.options.shared_root.clone();
            let found = blocking(move || walk(&root, &is_shared_data).map_err(|error| io_failure(&error))).await?;
            if !found.is_empty() {
                shared = json!(SHARED_FOLDER);
            }
            file_entries(SHARED_FOLDER, found, &mut bytes, &mut entries);
        }
        let identity = match (&self.extras.server_identity, flag("includeServerPreferences")) {
            (Some(port), true) => crate::identity::export_server_identity(port.as_ref(), &mut entries),
            _ => None,
        };
        bytes += identity.as_ref().map_or(0, |(_, size)| *size);
        let (shared_skills, skills_size) = if flag("includeSettings") {
            let ids: Vec<String> = agents.iter().map(|agent| field(agent, "id").to_owned()).collect();
            export_shared_skills(self.parts.shared_skills.as_deref(), &ids, &mut entries, &mut warnings).await
        } else {
            (Vec::new(), 0)
        };
        bytes += skills_size;
        let settings = if flag("includeSettings") {
            self.read_settings(&keys, channel_keys, &manifest_agents, &mut warnings).await?
        } else {
            Value::Null
        };
        let signed_in = agents_service.signed_in_providers().await.map_err(service_error)?;
        if entries.len() + 1 > limits.files || limits.bytes.as_ref().is_some_and(|(limit, _)| bytes > *limit) {
            return Err(plain(limits.expanded_too_large.clone()));
        }
        let mut manifest = json!({
            "format": INSTANCE_TRANSFER_FORMAT,
            "version": INSTANCE_TRANSFER_VERSION,
            "source": { "appVersion": self.options.app_version, "exportedAt": codebot_app_catalog::js::iso_string(codebot_app_catalog::js::now_ms()).unwrap_or_default() },
            "agents": manifest_agents,
            "settings": settings,
        });
        // The order of the TS file: `sharedSkills` before `shared`, `channels` and `exporter` after `signedIn`.
        if !shared_skills.is_empty() {
            manifest["sharedSkills"] = json!(shared_skills);
        }
        manifest["shared"] = shared;
        manifest["signedIn"] = json!(signed_in);
        if !exported.channels.is_empty() {
            manifest["channels"] = json!(exported.channels);
            manifest["exporter"] = match exporter {
                Some(person) => json!(person),
                None => self.services().host().channel_actor().await.map_err(service_error)?["id"].clone(),
            };
        }
        if let Some((identity, _)) = identity {
            manifest["serverIdentity"] = identity;
        }
        if let (Some(port), true) = (&self.parts.members, flag("includeServerPreferences")) {
            let members = export_member_preferences(port.as_ref(), &keys, channel_keys);
            if !members.is_empty() {
                manifest["memberPreferences"] = Value::Array(members);
            }
        }
        if let (Some(port), true) = (&self.extras.server_preferences, flag("includeServerPreferences")) {
            manifest["serverPreferences"] = crate::server_preferences::read_server_preferences(port.as_ref(), self.extras.is_owner(exporter));
        }
        let manifest_bytes = codebot_services::js::stringify_pretty(&manifest).into_bytes();
        entries.insert(
            0,
            ZipEntry { name: INSTANCE_TRANSFER_MANIFEST.to_owned(), read: Box::new(move || Ok(manifest_bytes)), executable: None },
        );
        Ok(PreparedExport { entries, warnings })
    }

    /// `readSettings(keys, channelKeys, agents, warnings)`.
    async fn read_settings(
        &self,
        keys: &[(String, String)],
        channel_keys: &[(String, String)],
        agents: &[Value],
        warnings: &mut Vec<String>,
    ) -> Outcome<Value> {
        let service = self.services().agents();
        let layout = service.sidebar_layout().await.map_err(service_error)?;
        let routine_keys: HashSet<String> = agents
            .iter()
            .flat_map(|agent| {
                let mut routines = transfer_routines(agent);
                routines.extend(agent["webhookRoutines"].as_array().cloned().unwrap_or_default());
                routines
            })
            .map(|routine| field(&routine, "key").to_owned())
            .collect();
        let mut links: Vec<Value> = Vec::new();
        for (id, _) in keys {
            for link in service.routine_flow_links(id).await.map_err(service_error)? {
                if !links.iter().any(|known| known["id"] == link["id"]) {
                    links.push(link);
                }
            }
        }
        let mut positions: Vec<Value> = Vec::new();
        for (id, key) in keys {
            for position in service.routine_flow_positions(id).await.unwrap_or_default() {
                if let Some(node_key) = file_position_key(field(&position, "nodeKey"), keys, &routine_keys) {
                    positions.push(json!({ "agentKey": key, "nodeKey": node_key, "x": position["x"], "y": position["y"] }));
                }
            }
        }
        let workflows = match &self.parts.workflows {
            Some(port) => {
                let ids = |keys: &[(String, String)]| -> WorkflowIds { keys.iter().cloned().collect() };
                export_workflows(&port.list().await.map_err(service_error)?, &ids(keys), &ids(channel_keys), warnings)
            }
            None => Vec::new(),
        };
        let mut redact = Redaction::new();
        let strings = |value: &Value| -> Vec<String> {
            value.as_array().into_iter().flatten().filter_map(Value::as_str).map(str::to_owned).collect()
        };
        let mcp: Vec<Value> = service
            .list_mcp_servers()
            .await
            .map_err(service_error)?
            .into_iter()
            .map(|mut server| {
                let name = field(&server, "name").to_owned();
                server["id"] = json!("");
                server["args"] = json!(redact.args(&name, &strings(&server["args"])));
                server["url"] = match server["url"].as_str() {
                    Some(url) => json!(redact.origin(&name, url)),
                    None => server["url"].clone(),
                };
                for list in ["env", "headers"] {
                    server[list] = json!(server[list].as_array().into_iter().flatten().map(|item| json!({ "key": item["key"], "value": "" })).collect::<Vec<_>>());
                }
                server
            })
            .collect();
        let providers: Vec<Value> = service
            .custom_providers()
            .await
            .map_err(service_error)?
            .into_iter()
            .map(|provider| {
                let name = field(&provider, "name").to_owned();
                let mut item = json!({
                    "id": provider["id"], "name": name,
                    "baseUrl": redact.url(&name, field(&provider, "baseUrl")),
                    "models": provider["models"], "needsApiKey": provider["hasApiKey"],
                });
                if provider.get("harness").and_then(Value::as_str).is_some_and(|harness| !harness.is_empty() && harness != "claude") {
                    item["harness"] = provider["harness"].clone();
                }
                item
            })
            .collect();
        let custom_agents: Vec<Value> = service
            .custom_agents()
            .await
            .map_err(service_error)?
            .into_iter()
            .map(|agent| {
                let name = field(&agent, "name").to_owned();
                json!({ "id": agent["id"], "name": name, "command": agent["command"],
                    "args": redact.args(&name, &strings(&agent["args"])), "envNames": agent["envNames"] })
            })
            .collect();
        let order: Vec<String> = {
            let mut order = strings(&layout["agentOrder"]);
            if let Some(assigned) = layout["agentAssignments"].as_object() {
                let extra: Vec<String> = assigned.keys().filter(|id| !order.contains(id)).cloned().collect();
                order.extend(extra);
            }
            order
        };
        let sections: Vec<Value> = layout["sections"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|section| {
                let agent_keys: Vec<String> = order
                    .iter()
                    .filter(|id| layout["agentAssignments"][id.as_str()] == section["id"])
                    .filter_map(|id| keys.iter().find(|(known, _)| known == id).map(|(_, key)| key.clone()))
                    .collect();
                json!({ "name": section["name"], "agentKeys": agent_keys })
            })
            .collect();
        let flows: Vec<Value> = links
            .iter()
            .filter_map(|link| {
                let from = keys.iter().find(|(id, _)| *id == field(link, "fromAgentId"))?.1.clone();
                let to = keys.iter().find(|(id, _)| *id == field(link, "toAgentId"))?.1.clone();
                routine_keys.contains(field(link, "routineId")).then(|| {
                    json!({ "routineKey": link["routineId"], "fromAgentKey": from, "toAgentKey": to, "instruction": link["instruction"] })
                })
            })
            .collect();
        let mut settings = json!({
            "mcpServers": mcp, "customProviders": providers, "customAgents": custom_agents,
            "sidebarSections": sections, "routineFlows": flows, "cleared": redact.cleared(),
        });
        if !workflows.is_empty() {
            settings["workflows"] = Value::Array(workflows);
        }
        if !positions.is_empty() {
            settings["routineFlowPositions"] = Value::Array(positions);
        }
        Ok(settings)
    }

    fn release(&self, owner: &str) {
        let mut staged = self.staged.lock().unwrap_or_else(PoisonError::into_inner);
        let tokens: Vec<String> = staged.iter().filter(|(_, slot)| slot.owner == owner).map(|(token, _)| token.clone()).collect();
        for token in tokens {
            if let Some(slot) = staged.remove(&token) {
                drop_file(&slot);
            }
        }
    }

    /// `stage(path, owner)`: the preview of a transfer file.
    pub async fn stage(&self, path: &Path, owner: &str, temporary: bool, limits: Limits) -> Outcome<Value> {
        let (read_path, read_limits) = (path.to_owned(), limits.clone());
        let archive = blocking(move || archive::read_archive(&read_path, &read_limits)).await?;
        if !archive.has(INSTANCE_TRANSFER_MANIFEST) {
            return Err(plain(source_text("error.import.transferNotFile", &[])));
        }
        let copy = archive.clone();
        let mut read = blocking(move || archive::read_entries(&copy, [INSTANCE_TRANSFER_MANIFEST], MANIFEST_MAX_BYTES)).await?;
        let manifest_bytes = read.remove(INSTANCE_TRANSFER_MANIFEST).unwrap_or_default();
        let (mut manifest, mut warnings) = decode_transfer_manifest(&manifest_bytes).map_err(plain)?;
        if archive.skipped > 0 {
            warnings.push(source_text("error.import.foldersSkipped", &[("count", &archive.skipped.to_string())]));
        }
        let mut agents = Vec::new();
        for agent in manifest["agents"].as_array().cloned().unwrap_or_default() {
            let missing = agent["skills"].as_array().into_iter().flatten().filter_map(Value::as_str).find(|skill| !archive.has(&format!("{skill}/SKILL.md")));
            if let Some(skill) = missing {
                warnings.push(source_text("error.import.skillFolderMissing", &[("name", field(&agent, "name")), ("skill", skill)]));
            } else {
                agents.push(agent);
            }
        }
        let avatar_names: Vec<String> = agents.iter().filter_map(|agent| agent["avatar"].as_str().map(str::to_owned)).collect();
        let copy = archive.clone();
        let mut avatar_bytes = blocking(move || {
            archive::read_entries(&copy, avatar_names.iter().map(String::as_str), archive::AVATAR_SOURCE_BYTES)
        })
        .await?;
        let mut avatars = HashMap::new();
        for agent in &agents {
            let Some(name) = agent["avatar"].as_str() else { continue };
            match archive::avatar_image(avatar_bytes.remove(name)) {
                Some(image) => {
                    avatars.insert(field(agent, "key").to_owned(), image);
                }
                None => warnings.push(source_text("error.import.avatarSkipped", &[("name", field(agent, "name"))])),
            }
        }
        let existing: HashSet<String> = self
            .services()
            .agents()
            .list_agents()
            .await
            .map_err(service_error)?
            .iter()
            .map(|agent| field(agent, "name").to_lowercase())
            .collect();
        manifest["agents"] = json!(agents);
        let token = uuid::Uuid::new_v4().to_string();
        let preview_agents: Vec<Value> = agents
            .iter()
            .map(|agent| {
                let folder = agent["files"].as_str().map(|folder| format!("{folder}/"));
                let files: Vec<&Entry> = folder
                    .as_deref()
                    .map(|folder| archive.entries().iter().filter(|entry| entry.name.starts_with(folder)).collect())
                    .unwrap_or_default();
                let avatar_url = avatars.get(field(agent, "key")).map_or(Value::Null, |image| {
                    json!(format!("data:{};base64,{}", image.mime_type, base64::engine::general_purpose::STANDARD.encode(&image.bytes)))
                });
                json!({
                    "key": agent["key"], "name": agent["name"], "title": agent["title"], "description": agent["description"],
                    "avatarUrl": avatar_url,
                    "skillCount": agent["skills"].as_array().map_or(0, Vec::len),
                    "routineCount": transfer_routines(agent).len(),
                    "memoryCount": agent["memories"].as_array().map_or(0, Vec::len),
                    "fileCount": files.len(),
                    "fileBytes": files.iter().map(|entry| entry.size).sum::<u64>(),
                    "nameExists": existing.contains(&field(agent, "name").to_lowercase()),
                })
            })
            .collect();
        let preview = json!({
            "token": token, "appVersion": manifest["appVersion"], "exportedAt": manifest["exportedAt"],
            "agents": preview_agents,
            "hasSettings": !manifest["settings"].is_null(),
            "hasServerPreferences": !manifest["serverPreferences"].is_null() || !manifest["serverIdentity"].is_null()
                || manifest["memberPreferences"].as_array().is_some_and(|members| !members.is_empty()),
            "warnings": bounded(&warnings),
        });
        self.release(owner);
        let slot = Staged {
            owner: owner.to_owned(), temporary, path: archive.path.clone(), fingerprint: archive.fingerprint.clone(),
            limits, manifest, avatars, routine_ids: Mutex::new(HashMap::new()), run_ids: Mutex::new(HashMap::new()),
        };
        self.staged.lock().unwrap_or_else(PoisonError::into_inner).insert(token.clone(), slot);
        if temporary {
            self.expire_later(&token);
        }
        Ok(preview)
    }

    /// `setTimeout(() => { if (staged.get(token) === staged) drop(staged) }, UPLOAD_TTL_MS)`: the token is new for
    /// each stage, so a token that is still there is the same staged file.
    fn expire_later(&self, token: &str) {
        let Ok(handle) = tokio::runtime::Handle::try_current() else { return };
        let (staged, token, ttl) = (std::sync::Arc::clone(&self.staged), token.to_owned(), self.upload_ttl);
        handle.spawn(async move {
            tokio::time::sleep(ttl).await;
            let slot = staged.lock().unwrap_or_else(PoisonError::into_inner).remove(&token);
            if let Some(slot) = slot {
                drop_file(&slot);
            }
        });
    }

    /// How many files are staged (the tests and the health check read it).
    pub fn staged_count(&self) -> usize {
        self.staged.lock().unwrap_or_else(PoisonError::into_inner).len()
    }

    pub(crate) fn is_staged(&self, token: &str) -> bool {
        self.staged.lock().unwrap_or_else(PoisonError::into_inner).contains_key(token)
    }

    /// `discard(token, owner)`.
    pub fn discard(&self, token: &str, owner: &str) {
        let mut staged = self.staged.lock().unwrap_or_else(PoisonError::into_inner);
        if staged.get(token).is_some_and(|slot| slot.owner == owner) {
            if let Some(slot) = staged.remove(token) {
                drop_file(&slot);
            }
        }
    }

    /// `apply(input, owner, timezone)`.
    pub async fn apply(&self, input: &Value, owner: &str, timezone: Option<&str>) -> Outcome<Value> {
        self.apply_for(input, owner, timezone, None).await
    }

    /// `apply(input, owner, timezone, actor)`: `actor` gets the channels; without one it is the person at this computer.
    pub async fn apply_for(
        &self,
        input: &Value,
        owner: &str,
        timezone: Option<&str>,
        actor: Option<Value>,
    ) -> Outcome<Value> {
        let token = field(input, "token");
        let staged = {
            let mut slots = self.staged.lock().unwrap_or_else(PoisonError::into_inner);
            match slots.get(token) {
                Some(slot) if slot.owner == owner => slots.remove(token),
                _ => None,
            }
        };
        let Some(staged) = staged else { return Err(plain(text("error.import.exportClosed"))) };
        let fallback = timezone
            .filter(|zone| codebot_catalog::agents::valid_timezone(zone))
            .map_or_else(system_timezone, str::to_owned);
        let result = self.apply_staged(&staged, input, &fallback, actor).await;
        drop_file(&staged);
        result
    }

    async fn apply_staged(&self, staged: &Staged, input: &Value, fallback: &str, actor: Option<Value>) -> Outcome<Value> {
        let keys: Vec<&str> = input["keys"].as_array().into_iter().flatten().filter_map(Value::as_str).collect();
        let selected: Vec<Value> = staged.manifest["agents"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|agent| keys.contains(&field(agent, "key")))
            .cloned()
            .collect();
        if selected.len() != keys.len() {
            return Err(plain(text("error.import.agentNotInExport")));
        }
        let agents = self.services().agents();
        if agents.list_agents().await.map_err(service_error)?.len() + selected.len() > AGENTS_LIMIT {
            return Err(plain(source_text("error.import.serverAgentLimit", &[("limit", &AGENTS_LIMIT.to_string())])));
        }
        let (path, limits) = (staged.path.clone(), staged.limits.clone());
        let archive = blocking(move || archive::read_archive(&path, &limits)).await?;
        if archive.fingerprint != staged.fingerprint {
            return Err(plain(text("error.import.exportChanged")));
        }
        let mut warnings: Vec<String> = Vec::new();
        let settings = if input["includeSettings"] == Value::Bool(true) { Some(&staged.manifest["settings"]).filter(|value| !value.is_null()) } else { None };
        if let Some(settings) = settings {
            crate::settings_apply::apply_providers(agents.as_ref(), settings, &mut warnings).await;
        }
        let (mut imported, mut skipped): (Vec<Value>, Vec<Value>) = (Vec::new(), Vec::new());
        let mut agent_ids: HashMap<String, String> = HashMap::new();
        for agent in &selected {
            match self.import_agent(&archive, staged, agent, &mut warnings, fallback).await {
                Ok(summary) => {
                    agent_ids.insert(field(agent, "key").to_owned(), field(&summary, "id").to_owned());
                    imported.push(summary);
                }
                Err(error) => skipped.push(json!({ "key": agent["key"], "name": agent["name"], "reason": archive::error_text(&error) })),
            }
        }
        let mut channel_ids: HashMap<String, String> = HashMap::new();
        self.import_history_and_channels(&archive, staged, actor, &selected, &agent_ids, fallback, &mut warnings, &mut channel_ids).await?;
        if let (Some(settings), Some(port)) = (settings, &self.parts.workflows) {
            let values = settings["workflows"].as_array().cloned().unwrap_or_default();
            import_workflows(&values, port.as_ref(), &agent_ids, &channel_ids, &mut warnings).await;
        }
        // The order of the TS: history, channels, workflows, then the layout, member preferences, shared skills,
        // the server identity, the server preferences, then the shared folder.
        let partly = text("error.import.transferPartSkipped");
        let optional = |failed: bool, warnings: &mut Vec<String>| {
            if failed && !warnings.contains(&partly) {
                warnings.insert(0, partly.clone());
            }
        };
        if let Some(settings) = settings {
            let routine_ids = staged.routine_ids.lock().unwrap_or_else(PoisonError::into_inner).clone();
            let failed = crate::settings_apply::apply_layout(agents.as_ref(), settings, &agent_ids, &routine_ids, &mut warnings).await.is_err();
            optional(failed, &mut warnings);
        }
        let owner = self.extras.is_owner(Some(&staged.owner));
        let with_server_preferences = input["includeServerPreferences"] == Value::Bool(true);
        if let (true, Some(port)) = (with_server_preferences, &self.parts.members) {
            let members = staged.manifest["memberPreferences"].as_array().cloned().unwrap_or_default();
            import_member_preferences(port.as_ref(), &members, &ids_map(&agent_ids), &ids_map(&channel_ids), owner, &mut warnings).await;
        }
        if input["includeSettings"] == Value::Bool(true) {
            let values: Vec<Value> = staged.manifest["sharedSkills"].as_array().cloned().unwrap_or_default();
            if !values.is_empty() {
                import_shared_skills(self.parts.shared_skills.as_deref(), &archive, &values, &mut warnings).await;
            }
        }
        if let (true, true, Some(port), Some(identity)) =
            (with_server_preferences, owner, &self.extras.server_identity, staged.manifest.get("serverIdentity").filter(|value| !value.is_null()))
        {
            crate::identity::import_server_identity(port.as_ref(), &archive, identity, &mut warnings).await;
        }
        if let (true, Some(port), Some(preferences)) =
            (with_server_preferences, &self.extras.server_preferences, staged.manifest.get("serverPreferences").filter(|value| !value.is_null()))
        {
            crate::server_preferences::apply_server_preferences(port.as_ref(), preferences, owner, &mut warnings).await;
        }
        if let Some(folder) = staged.manifest["shared"].as_str() {
            self.import_shared(&archive, folder, &mut warnings).await?;
        }
        let signed: HashSet<String> = agents.signed_in_providers().await.unwrap_or_default().into_iter().collect();
        let sign_in: Vec<&Value> = staged.manifest["signedIn"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|provider| !provider.as_str().is_some_and(|name| signed.contains(name)))
            .collect();
        Ok(json!({ "agents": imported, "skipped": skipped, "signIn": sign_in, "warnings": bounded(&warnings) }))
    }

    /// The history of the agents, then the channels (`applyStaged`): the scratch folder, the person at this app, the
    /// chats of each agent that came and each channel. A chat part that fails is a warning; a channel that fails is
    /// deleted again with a warning.
    #[allow(clippy::too_many_arguments)]
    async fn import_history_and_channels(
        &self,
        archive: &Archive,
        staged: &Staged,
        actor: Option<Value>,
        selected: &[Value],
        agent_ids: &HashMap<String, String>,
        fallback: &str,
        warnings: &mut Vec<String>,
        channel_ids: &mut HashMap<String, String>,
    ) -> Outcome<()> {
        let channels: Vec<Value> = staged.manifest["channels"].as_array().cloned().unwrap_or_default();
        let wants = |agent: &Value| agent["history"].is_string() && agent_ids.contains_key(field(agent, "key"));
        if channels.is_empty() && !selected.iter().any(wants) {
            return Ok(());
        }
        let actor = match actor {
            Some(actor) => actor,
            None => self.services().host().channel_actor().await.map_err(service_error)?,
        };
        let scratch = self.upload_folder().await.map_or_else(|_| std::env::temp_dir(), Path::to_owned);
        let agents = self.services().agents();
        let agent_map: Map<String, Value> =
            selected.iter().filter_map(|agent| Some((field(agent, "key").to_owned(), json!(agent_ids.get(field(agent, "key"))?)))).collect();
        let mut routine_map = ids_map(&staged.routine_ids.lock().unwrap_or_else(PoisonError::into_inner));
        let mut run_map = ids_map(&staged.run_ids.lock().unwrap_or_else(PoisonError::into_inner));
        for agent in selected.iter().filter(|agent| wants(agent)) {
            let (agent_id, name) = (&agent_ids[field(agent, "key")], field(agent, "name"));
            let prefix = agent_prefix(field(agent, "key"));
            let reader = field(&actor, "id");
            let result = import_history(
                archive,
                agents.as_ref(),
                &HistoryImport {
                    index: field(agent, "history"), agent_id, agent_name: name, prefix: &prefix, agent_ids: &agent_map,
                    routine_ids: &routine_map, run_ids: &run_map, scratch: &scratch, reader_id: reader,
                },
                warnings,
            )
            .await;
            if result.is_err() {
                warnings.push(source_text("error.import.transferHistorySkipped", &[("name", name)]));
            }
        }
        let exporter = staged.manifest["exporter"].as_str();
        let context = ChannelImport {
            agents: agents.as_ref(), parts: &self.parts, archive, agent_ids: &agent_map, exporter, actor: &actor,
            fallback_timezone: fallback, scratch: &scratch,
        };
        for channel in &channels {
            match import_channel(&context, channel, &mut routine_map, &mut run_map, warnings).await {
                Ok(Some(id)) => {
                    channel_ids.insert(field(channel, "key").to_owned(), id);
                }
                Ok(None) => {}
                Err(error) => warnings.push(source_text(
                    "error.import.transferSettingSkipped",
                    &[("name", field(channel, "name")), ("reason", &archive::error_text(&error))],
                )),
            }
        }
        staged.routine_ids.lock().unwrap_or_else(PoisonError::into_inner).extend(strings_of(routine_map));
        staged.run_ids.lock().unwrap_or_else(PoisonError::into_inner).extend(strings_of(run_map));
        Ok(())
    }

    /// `importShared(archive, folder, warnings)`.
    async fn import_shared(&self, archive: &Archive, folder: &str, warnings: &mut Vec<String>) -> Outcome<()> {
        let prefix = format!("{folder}/");
        let base = self.options.shared_root.clone();
        let files: Vec<(String, Entry)> = archive
            .entries()
            .iter()
            .filter(|entry| entry.name.starts_with(&prefix))
            .map(|entry| (entry.name[prefix.len()..].to_owned(), entry.clone()))
            .filter(|(inner, _)| !archive::is_unsafe_entry(inner) && !is_shared_data(inner))
            .collect();
        if files.is_empty() {
            return Ok(());
        }
        let copy = archive.clone();
        let kept = blocking(move || {
            let mut kept = 0usize;
            for (name, entry) in &files {
                let mut found = Vec::new();
                let one = [(name.clone(), entry.clone())];
                if archive::write_imported_files(&base, &copy, &one, "", &mut found, true).is_err() || !found.is_empty() {
                    kept += 1;
                }
            }
            Ok(kept)
        })
        .await?;
        if kept > 0 {
            warnings.push(source_text("error.import.transferSharedKept", &[("count", &kept.to_string())]));
        }
        Ok(())
    }

    async fn import_agent(
        &self,
        archive: &Archive,
        staged: &Staged,
        source: &Value,
        warnings: &mut Vec<String>,
        fallback: &str,
    ) -> Outcome<Value> {
        let services = self.services();
        let agents = services.agents();
        let skills_service = services.skills();
        let prefix = agent_prefix(field(source, "key"));
        let under = |path: &str| -> Vec<(String, Entry)> {
            let folder = format!("{path}/");
            archive
                .entries()
                .iter()
                .filter(|entry| entry.name.starts_with(&prefix) && entry.name.starts_with(&folder))
                .map(|entry| (entry.name[folder.len()..].to_owned(), entry.clone()))
                .collect()
        };
        let mut skills: Vec<(archive::SkillFiles, String)> = Vec::new();
        for skill in source["skills"].as_array().into_iter().flatten().filter_map(Value::as_str) {
            let (copy, files) = (archive.clone(), under(skill));
            skills.push(blocking(move || archive::read_skill(&copy, &files)).await?);
        }
        let models = agents.list_models().await.map_err(service_error)?;
        let off = agents.providers_off().await.map_err(service_error)?;
        let use_model = models.iter().any(|option| option["provider"] == source["provider"] && option["id"] == source["model"])
            && !off.iter().any(|provider| source["provider"] == *provider);
        let name = field(source, "name");
        if !use_model {
            warnings.push(source_text("error.import.transferModelMissing", &[("name", name), ("model", field(source, "model"))]));
        }
        let seed = field(source, "avatarSeed");
        let seed_ok = !seed.is_empty() && seed.len() <= 128 && seed.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b':' || b == b'-');
        let mut profile = Map::new();
        profile.insert("name".into(), source["name"].clone());
        if source["title"].as_str().is_some_and(|title| !title.is_empty()) {
            profile.insert("title".into(), source["title"].clone());
        }
        profile.insert("description".into(), source["description"].clone());
        profile.insert(
            "avatarSeed".into(),
            if seed_ok { source["avatarSeed"].clone() } else { json!(format!("{}-{}", field(source, "key"), uuid::Uuid::new_v4())) },
        );
        profile.insert("avatarHue".into(), source["avatarHue"].clone());
        if codebot_agent_host::contracts::is_avatar_color(source.get("avatarColor")) {
            profile.insert("avatarColor".into(), source["avatarColor"].clone());
        }
        if use_model {
            for key in ["provider", "model", "reasoningEffort"] {
                profile.insert(key.into(), source[key].clone());
            }
        }
        let created = agents.create_agent_profile(Value::Object(profile)).await.map_err(service_error)?;
        let mut published: Vec<(String, u64)> = Vec::new();
        match self.fill_agent(archive, staged, source, &created, skills, &under, warnings, fallback, &mut published).await {
            Ok(agent) => Ok(agent),
            Err(error) => {
                let _ = agents.delete_agent(field(&created, "id")).await;
                for (id, revision) in published.iter().rev() {
                    let _ = skills_service.library_withdraw(id, *revision).await;
                }
                Err(error)
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    async fn fill_agent(
        &self,
        archive: &Archive,
        staged: &Staged,
        source: &Value,
        created: &Value,
        skills: Vec<(archive::SkillFiles, String)>,
        under: &(dyn Fn(&str) -> Vec<(String, Entry)> + Sync),
        warnings: &mut Vec<String>,
        fallback: &str,
        published: &mut Vec<(String, u64)>,
    ) -> Outcome<Value> {
        let services = self.services();
        let agents = services.agents();
        let skills_service = services.skills();
        let agent_id = field(created, "id").to_owned();
        let workspace = PathBuf::from(field(created, "workspacePath"));
        let name = field(source, "name").to_owned();
        if let Some(folder) = source["files"].as_str() {
            let files: Vec<(String, Entry)> = under(folder).into_iter().filter(|(file, _)| !is_workspace_skipped(file)).collect();
            let (copy, root, owner, mut found) = (archive.clone(), workspace.clone(), name.clone(), Vec::new());
            let written = blocking(move || {
                archive::write_imported_files(&root, &copy, &files, &owner, &mut found, true).map(|()| found)
            })
            .await?;
            warnings.extend(written);
        }
        for (files, slug) in skills {
            let library = skills_service.library_list().await.map_err(service_error)?;
            let current = library.iter().find(|candidate| field(candidate, "slug") == slug).cloned();
            let folder = format!("{SKILL_STAGING}/{slug}");
            let target = folder.split('/').fold(workspace.clone(), |path, part| path.join(part));
            let result: Outcome<()> = async {
                let (root, tree) = (target.clone(), files);
                blocking(move || archive::write_tree(&root, &tree)).await?;
                let revision = match &current {
                    Some(current) => {
                        skills_service
                            .library_revise(&agent_id, field(current, "id"), current["version"].as_u64().unwrap_or_default(), &folder)
                            .await
                    }
                    None => skills_service.library_create(&agent_id, &folder).await,
                }
                .map_err(service_error)?;
                let (id, version) = (field(&revision, "id").to_owned(), revision["version"].as_u64().unwrap_or_default());
                published.push((id.clone(), version));
                skills_service.install_local(&agent_id, &id, version).await.map(drop).map_err(service_error)
            }
            .await;
            let cleanup = target.clone();
            let _ = tokio::task::spawn_blocking(move || std::fs::remove_dir_all(cleanup)).await;
            result?;
        }
        let routines_off = hidden_agent_was_stopped(&source["preferences"]);
        for routine in transfer_routines(source) {
            let zone = field(&routine, "timezone");
            let input = json!({
                "agentId": agent_id, "name": routine["name"], "instruction": routine["instruction"],
                "active": routine["active"] == Value::Bool(true) && !routines_off,
                "timezone": if codebot_catalog::agents::valid_timezone(zone) { zone } else { fallback },
                "schedule": routine["schedule"],
            });
            let mut input = input;
            for key in ["limitPolicy", "missedPolicy", "runIn"] {
                if routine.get(key).is_some_and(|value| !value.is_null()) {
                    input[key] = routine[key].clone();
                }
            }
            match agents.create_routine(input, json!({ "recordConversationEvent": false })).await {
                Ok(made) => {
                    staged.routine_ids.lock().unwrap_or_else(PoisonError::into_inner).insert(field(&routine, "key").to_owned(), field(&made, "id").to_owned());
                    let runs = decode_runs(routine["runs"].as_array().map(Vec::as_slice), false);
                    if !runs.is_empty() {
                        // `importRuns`: a failed import is one warning.
                        match agents.import_routine_runs(&agent_id, field(&made, "id"), runs.clone()).await {
                            Ok(ids) => {
                                let mut mapped = Map::new();
                                map_run_ids(&ids, &runs, &mut mapped);
                                staged.run_ids.lock().unwrap_or_else(PoisonError::into_inner).extend(strings_of(mapped));
                            }
                            Err(_) => warnings.push(source_text("error.import.transferRunsSkipped", &[("name", &name), ("routine", field(&routine, "name"))])),
                        }
                    }
                }
                Err(error) => warnings.push(source_text(
                    "error.import.routineSkipped",
                    &[("name", &name), ("routine", field(&routine, "name")), ("reason", &archive::error_text(&service_error(error)))],
                )),
            }
        }
        let hooks: Vec<Value> = source["webhookRoutines"].as_array().cloned().unwrap_or_default();
        if !hooks.is_empty() {
            let mut mapped = Map::new();
            import_webhook_routines(
                self.parts.webhooks.as_deref(),
                json!({ "kind": "agent", "id": agent_id }),
                &hooks,
                &name,
                &mut mapped,
                warnings,
                fallback,
                routines_off,
            )
            .await;
            staged.routine_ids.lock().unwrap_or_else(PoisonError::into_inner).extend(strings_of(mapped));
        }
        let limit = agents.memory_limit().await.map_err(service_error)? as usize;
        let memories = source["memories"].as_array().cloned().unwrap_or_default();
        if memories.len() > limit {
            warnings.push(source_text("error.import.memoryLimit", &[("name", &name), ("limit", &limit.to_string())]));
        }
        let mut chosen: Vec<(String, Value)> = Vec::new();
        for memory in memories.iter().take(limit) {
            let made = agents.create_memory(json!({ "agentId": agent_id, "text": memory["text"] })).await.map_err(service_error)?;
            if let Some(inclusion) = memory.get("inclusion").filter(|value| !value.is_null()) {
                chosen.push((field(&made, "id").to_owned(), inclusion.clone()));
            }
        }
        agents.initialize_memory_selection(&agent_id).await.map_err(service_error)?;
        if !chosen.is_empty() {
            let selection = agents.get_memory_selection(&agent_id).await.map_err(service_error)?;
            let revision = |id: &str| selection["selections"].as_array().into_iter().flatten().find(|item| field(item, "memoryId") == id).map_or(json!(0), |item| item["revision"].clone());
            let changes: Vec<Value> = chosen.iter().map(|(id, inclusion)| json!({ "memoryId": id, "inclusion": inclusion, "expectedRevision": revision(id) })).collect();
            let _ = agents.set_memory_inclusion(json!({ "agentId": agent_id, "changes": changes })).await;
        }
        if let Some(avatar) = staged.avatars.get(field(source, "key")) {
            agents.set_avatar(&agent_id, Some(avatar.clone())).await.map_err(service_error)?;
        }
        let mut update = json!({ "agentId": agent_id, "notifications": source["notifications"] });
        for key in ["busyMessageMode", "taskLimit"] {
            if source.get(key).is_some_and(|value| !value.is_null()) {
                update[key] = source[key].clone();
            }
        }
        if codebot_agent_host::contracts::is_avatar_color(source.get("chatColor")) {
            update["chatColor"] = source["chatColor"].clone();
        }
        let agent = agents.update_agent(update, None, false).await.map_err(service_error)?;
        let adapter = AgentsAdapter(services);
        let port = self.parts.agent_preferences.as_deref();
        let owner = self.extras.is_owner(Some(&staged.owner));
        apply_preferences(&agent, &source["preferences"], &adapter, port, owner, warnings).await;
        Ok(agent)
    }

    /// `keepCopiedSettings(path)`: the transfer file keeps only what a copy to a joined server needs of its manifest.
    pub async fn keep_copied_settings(&self, path: &Path) -> Outcome<()> {
        let invalid = source_text("error.import.transferNotFile", &[]);
        let target = path.to_owned();
        let limits = archive_limits();
        blocking(move || {
            let archive = archive::read_archive(&target, &limits)?;
            let bytes = archive::read_entries(&archive, [INSTANCE_TRANSFER_MANIFEST], MANIFEST_MAX_BYTES)?
                .remove(INSTANCE_TRANSFER_MANIFEST);
            let Some(copied) = bytes.as_deref().and_then(copy_manifest_bytes) else { return Err(plain(invalid)) };
            let mut file = std::fs::OpenOptions::new().read(true).write(true).open(&target).map_err(|error| io_failure(&error))?;
            let size = file.metadata().map_err(|error| io_failure(&error))?.len();
            let tail_start = size.saturating_sub(ZIP_TAIL_BYTES as u64);
            let mut tail = Vec::new();
            file.seek(SeekFrom::Start(tail_start)).and_then(|_| file.read_to_end(&mut tail)).map_err(|error| io_failure(&error))?;
            let bad = || plain(source_text("error.import.transferNotFile", &[]));
            let (offset, length) = zip_directory(&tail, tail_start).ok_or_else(bad)?;
            let mut directory = vec![0u8; length as usize];
            file.seek(SeekFrom::Start(offset)).and_then(|_| file.read_exact(&mut directory)).map_err(|error| io_failure(&error))?;
            let replacement = copy_tail(&directory, offset, &copied).ok_or_else(bad)?;
            file.seek(SeekFrom::Start(offset)).and_then(|_| file.write_all(&replacement)).map_err(|error| io_failure(&error))?;
            file.set_len(offset + replacement.len() as u64).map_err(|error| io_failure(&error))?;
            Ok(())
        })
        .await
    }

    /// The folder of the files of other computers.
    pub fn upload_directory(&self) -> Option<&Path> {
        self.options.upload_directory.as_deref()
    }
}

fn drop_file(slot: &Staged) {
    if slot.temporary {
        let _ = std::fs::remove_file(&slot.path);
    }
}

fn file_position_key(node_key: &str, keys: &[(String, String)], routine_keys: &HashSet<String>) -> Option<String> {
    let mut pieces = node_key.split(':');
    let (kind, id) = (pieces.next().unwrap_or_default(), pieces.next().unwrap_or_default());
    if id.is_empty() {
        return None;
    }
    match kind {
        "agent" => keys.iter().find(|(known, _)| known == id).map(|(_, key)| format!("agent:{key}")),
        "routine" if routine_keys.contains(id) => Some(node_key.to_owned()),
        _ => None,
    }
}
