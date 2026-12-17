//! `maintenance` (`IPC_ENDPOINTS.maintenance`), owner CORE3-B. Electron: `src/main/ipc/app-handlers.ts` (the
//! `maintenance` part), `exportCodeBotData` and `exportDiagnostics` of `src/main/maintenance-service.ts`.
//!
//! How to add a channel: `docs/rust-migration/status/tauri-ipc.md`, "How to add a channel".
//!
//! - `maintenance:export-data`: the save dialog (`CodeBot-backup-<date>.zip` in Documents), then a folder
//!   `CodeBot Backup` with `codebot-data.json` (agents without their workspace path, memories, conversations, queues)
//!   and the attachments, zipped (`ditto` on macOS, `Compress-Archive` on Windows, `zip` on Linux, where Electron's
//!   `ditto` does not exist) next to the destination and renamed onto it. No credential file, key, environment value,
//!   cookie, log or workspace file is read. The manifest also goes through `toSecretSafeValue`
//!   (`codebot_runtime::redaction`): a registered secret or a known token shape inside a conversation or a memory
//!   does not leave the computer in the backup.
//! - `maintenance:export-diagnostics`: the save dialog (`CodeBot-diagnostics-<date>.json`), then counts and states
//!   only (agent phase, queue counts, MCP transports, browser counts, resources, update state, trace summary), through
//!   `redactValue` as well.
//!
//! The answer of both is `{ saved }`; a canceled dialog is `{ saved: false }`.
use super::{Context, Group};
use codebot_app_services::{AppServices, ServiceError};
use codebot_bridge::protocol::RpcError;
use codebot_bridge::server::{Call, Registry};
use serde_json::{Map, Value, json};
use std::path::{Component, Path, PathBuf};
use std::time::SystemTime;

pub const EXPORT_DATA: &str = "maintenance:export-data";
pub const EXPORT_DIAGNOSTICS: &str = "maintenance:export-diagnostics";
/// `sourceText("dialog.filter.zipArchive")`, `sourceText("dialog.filter.jsonDocument")`.
const ZIP_ARCHIVE: &str = "ZIP archive";
const JSON_DOCUMENT: &str = "JSON document";
const BACKUP_FOLDER: &str = "CodeBot Backup";
const MANIFEST_FILE: &str = "codebot-data.json";
const PRIVACY: &str =
    "Contains no conversations, URLs, email addresses, tokens, file contents, file paths, or raw error messages.";
/// The delivery states the diagnostics count, in Electron's order.
const DELIVERY_STATES: [&str; 7] = ["queued", "starting", "running", "completed", "failed", "interrupted", "cancelled"];

pub const GROUP: Group = Group {
    name: "maintenance",
    requests: &["maintenance:export-data", "maintenance:export-diagnostics"],
    remote: &[],
    events: &[],
    register,
};

/// What the exports need of the app, besides its services.
#[derive(Clone)]
struct App {
    services: AppServices,
    version: String,
    packaged: bool,
    logs: PathBuf,
}

fn register(registry: &mut Registry, context: &Context) {
    let app = App {
        services: context.services.clone(),
        version: context.app_version.clone().unwrap_or_default(),
        packaged: context.packaged,
        logs: context.user_data.join("logs"),
    };
    let data = app.clone();
    registry.register(EXPORT_DATA, move |_call: Call| export_data(data.clone()));
    registry.register(EXPORT_DIAGNOSTICS, move |_call: Call| export_diagnostics(app.clone()));
}

fn failed(error: impl std::fmt::Display) -> RpcError {
    RpcError::internal(error.to_string())
}

/// `new Date().toISOString().slice(0, 10)`.
fn today() -> String {
    codebot_os::machine::iso_time(SystemTime::now())[..10].to_owned()
}

/// `chooseExportDestinationEffect`: the save dialog over the main window, in Documents; `None` when canceled.
async fn choose_destination(
    services: &AppServices,
    file_name: &str,
    filter: &str,
    extension: &str,
) -> Result<Option<PathBuf>, ServiceError> {
    let shell = services.shell();
    let default_path = shell.documents_folder().map_or_else(|| PathBuf::from(file_name), |folder| folder.join(file_name));
    let options = json!({
        "defaultPath": default_path.to_string_lossy(),
        "filters": [{ "name": filter, "extensions": [extension] }],
        "showsTagField": false,
    });
    let answer = shell.show_save_dialog(options).await?;
    if answer["canceled"] == true {
        return Ok(None);
    }
    Ok(answer["filePath"].as_str().filter(|path| !path.is_empty()).map(PathBuf::from))
}

/// `exportCodeBotData`.
async fn export_data(app: App) -> Result<Value, RpcError> {
    let file_name = format!("CodeBot-backup-{}.zip", today());
    let Some(destination) = choose_destination(&app.services, &file_name, ZIP_ARCHIVE, "zip").await? else {
        return Ok(json!({ "saved": false }));
    };
    let manifest = backup_manifest(&app).await?;
    let attachments = app.services.agents().list_export_attachments().await?;
    tokio::task::spawn_blocking(move || write_backup(&destination, &manifest, &attachments))
        .await
        .map_err(failed)?
        .map_err(failed)?;
    Ok(json!({ "saved": true }))
}

/// The `codebot-data.json` of the backup (`schemaVersion` 4), made secret-safe.
async fn backup_manifest(app: &App) -> Result<Value, ServiceError> {
    let service = app.services.agents();
    let agents = service.list_agents().await?;
    let mut conversations = Vec::with_capacity(agents.len());
    let mut queues = Vec::with_capacity(agents.len());
    let mut memories = Vec::new();
    for agent in &agents {
        let id = agent["id"].as_str().unwrap_or_default();
        conversations.push(service.read_conversation(id).await?);
        queues.push(service.list_queue(id).await?);
    }
    for agent in &agents {
        memories.extend(service.list_memories(agent["id"].as_str().unwrap_or_default()).await?);
    }
    let manifest = json!({
        "schemaVersion": 4,
        "exportedAt": codebot_os::machine::iso_time(SystemTime::now()),
        "application": { "name": "CodeBot", "version": app.version },
        "scope": {
            "includes": ["agent profiles", "agent memories", "conversation snapshots", "queues", "attachments"],
            "excludes": [
                "Codex credentials",
                "OpenCode Go key",
                "custom provider API keys",
                "custom agent environment values",
                "browser cookies",
                "agent workspace files",
            ],
        },
        "agents": agents.iter().map(backup_agent).collect::<Vec<_>>(),
        "memories": memories,
        "conversations": conversations,
        "queues": queues,
    });
    Ok(codebot_runtime::redaction::to_secret_safe_value(&manifest))
}

/// `toBackupAgent`: the summary without `workspacePath`, only the fields Electron copies (a missing one stays missing,
/// as `JSON.stringify` leaves out `undefined`).
fn backup_agent(agent: &Value) -> Value {
    const FIELDS: [&str; 14] = [
        "id",
        "provider",
        "name",
        "title",
        "description",
        "notifications",
        "model",
        "reasoningEffort",
        "threadId",
        "preview",
        "updatedAt",
        "avatarSeed",
        "avatarHue",
        "avatarUrl",
    ];
    present(agent, &FIELDS.map(|field| (field, field)))
}

/// The fields of `from` that are there, renamed and in this order (`JSON.stringify` leaves out `undefined`).
fn present(from: &Value, fields: &[(&str, &str)]) -> Value {
    let mut copy = Map::new();
    for (name, field) in fields {
        if let Some(value) = from.get(field) {
            copy.insert((*name).to_owned(), value.clone());
        }
    }
    Value::Object(copy)
}

/// `JSON.stringify(value, null, 2)` and a line end.
fn pretty(value: &Value) -> Result<String, String> {
    let mut text = serde_json::to_string_pretty(value).map_err(|error| error.to_string())?;
    text.push('\n');
    Ok(text)
}

/// A file only the user can read (`mode: 0o600`).
fn write_private(path: &Path, content: &[u8]) -> std::io::Result<()> {
    use std::io::Write as _;
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    options.open(path)?.write_all(content)
}

/// `mkdir(path, { recursive: true, mode: 0o700 })`.
fn private_folder(path: &Path) -> std::io::Result<()> {
    let mut builder = std::fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
    builder.create(path)
}

/// The relative path of an attachment, when it stays inside the backup folder.
fn inside(relative: &str) -> Option<&Path> {
    let path = Path::new(relative);
    let plain = path.components().all(|part| matches!(part, Component::Normal(_)));
    (plain && !relative.is_empty()).then_some(path)
}

/// The backup folder in a private temporary folder (`mkdtemp(tmpdir(), "codebot-export-")`), zipped next to the
/// destination (`<destination>.<uuid>.tmp.zip`) and renamed onto it. The temporary folder and the candidate go away
/// in every case.
fn write_backup(destination: &Path, manifest: &Value, attachments: &[Value]) -> Result<(), String> {
    let root = std::env::temp_dir().join(format!("codebot-export-{}", uuid::Uuid::new_v4().simple()));
    let mut candidate = destination.as_os_str().to_owned();
    candidate.push(format!(".{}.tmp.zip", uuid::Uuid::new_v4()));
    let candidate = PathBuf::from(candidate);
    let written = private_folder(&root)
        .map_err(|error| error.to_string())
        .and_then(|()| fill_and_zip(&root, &candidate, manifest, attachments))
        .and_then(|()| std::fs::rename(&candidate, destination).map_err(|error| error.to_string()));
    let _ = std::fs::remove_dir_all(&root);
    let _ = std::fs::remove_file(&candidate);
    written
}

fn fill_and_zip(root: &Path, candidate: &Path, manifest: &Value, attachments: &[Value]) -> Result<(), String> {
    let folder = root.join(BACKUP_FOLDER);
    private_folder(&folder).map_err(|error| error.to_string())?;
    write_private(&folder.join(MANIFEST_FILE), pretty(manifest)?.as_bytes()).map_err(|error| error.to_string())?;
    for attachment in attachments {
        let (Some(source), Some(relative)) =
            (attachment["sourcePath"].as_str(), attachment["relativePath"].as_str().and_then(inside))
        else {
            continue;
        };
        let target = folder.join(relative);
        if let Some(parent) = target.parent() {
            private_folder(parent).map_err(|error| error.to_string())?;
        }
        std::fs::copy(source, &target).map_err(|error| error.to_string())?;
    }
    zip_folder(root, &folder, candidate)
}

/// The zip of `folder`, with the folder itself as the top entry, at `archive`.
fn zip_folder(root: &Path, folder: &Path, archive: &Path) -> Result<(), String> {
    let mut command;
    if cfg!(windows) {
        let literal = |path: &Path| path.to_string_lossy().replace('\'', "''");
        command = std::process::Command::new("powershell.exe");
        command.args([
            "-NoProfile",
            "-NonInteractive",
            "-Command",
            &format!(
                "Compress-Archive -LiteralPath '{}' -DestinationPath '{}' -Force",
                literal(folder),
                literal(archive)
            ),
        ]);
    } else if cfg!(target_os = "macos") {
        command = std::process::Command::new("/usr/bin/ditto");
        command.args(["-c", "-k", "--keepParent"]).arg(folder).arg(archive);
    } else {
        command = std::process::Command::new("zip");
        command.current_dir(root).args(["-q", "-r", "-X"]).arg(archive).arg(BACKUP_FOLDER);
    }
    codebot_bridge::process::hide_console(&mut command);
    let output = command.stdin(std::process::Stdio::null()).output().map_err(|error| error.to_string())?;
    if output.status.success() { Ok(()) } else { Err(format!("The archive was not made ({}).", output.status)) }
}

/// `exportDiagnostics`.
async fn export_diagnostics(app: App) -> Result<Value, RpcError> {
    let file_name = format!("CodeBot-diagnostics-{}.json", today());
    let Some(destination) = choose_destination(&app.services, &file_name, JSON_DOCUMENT, "json").await? else {
        return Ok(json!({ "saved": false }));
    };
    let content = pretty(&diagnostics(&app).await?).map_err(failed)?;
    tokio::task::spawn_blocking(move || write_private(&destination, content.as_bytes()))
        .await
        .map_err(failed)?
        .map_err(failed)?;
    Ok(json!({ "saved": true }))
}

/// The queue counts of one agent: `{ agentId, deliveries: { <state>: count } }`.
fn queue_counts(agent_id: &str, queue: &Value) -> Value {
    let deliveries = queue["deliveries"].as_array().map(Vec::as_slice).unwrap_or_default();
    let mut counts = Map::new();
    for state in DELIVERY_STATES {
        counts.insert(state.to_owned(), deliveries.iter().filter(|delivery| delivery["status"] == state).count().into());
    }
    json!({ "agentId": agent_id, "deliveries": counts })
}

/// Insert `value` under `name` when it is there.
fn put(object: &mut Value, name: &str, value: Option<&Value>) {
    if let (Some(value), Some(object)) = (value, object.as_object_mut()) {
        object.insert(name.to_owned(), value.clone());
    }
}

/// The diagnostics file (`schemaVersion` 4): counts and states, no conversations, URLs, addresses, tokens, file
/// contents, paths or raw error messages.
async fn diagnostics(app: &App) -> Result<Value, ServiceError> {
    let service = app.services.agents();
    let shell = app.services.shell();
    let status = service.get_status().await?;
    let agents = service.list_agents().await?;
    let mut queues = Vec::with_capacity(agents.len());
    for agent in &agents {
        let id = agent["id"].as_str().unwrap_or_default();
        queues.push(queue_counts(id, &service.list_queue(id).await?));
    }
    let mut agent = present(&status, &[("phase", "phase"), ("cliVersion", "cliVersion")]);
    put(&mut agent, "authentication", status.get("auth").and_then(|auth| auth.get("kind")));
    put(&mut agent, "capabilities", status.get("capabilities"));
    put(&mut agent, "fullAccess", status.get("fullAccess"));
    agent["agentCount"] = agents.len().into();
    agent["queues"] = queues.into();
    let servers = service.list_mcp_servers().await?;
    let server_rows: Vec<Value> = servers
        .iter()
        .map(|server| present(server, &[("mcpServerId", "id"), ("transport", "transport"), ("enabled", "enabled")]))
        .collect();
    let update = shell.update_status().await?;
    let mut update_part = present(
        &update,
        &[
            ("phase", "phase"),
            ("currentVersion", "currentVersion"),
            ("availableVersion", "availableVersion"),
            ("progress", "progress"),
            ("checkedAt", "checkedAt"),
            ("errorCode", "errorCode"),
        ],
    );
    update_part["history"] = shell.update_diagnostics().await?;
    let control = shell.browser_control_state().await?;
    let diagnostics = json!({
        "schemaVersion": 4,
        "generatedAt": codebot_os::machine::iso_time(SystemTime::now()),
        "application": application(app),
        "agent": agent,
        "mcpServers": {
            "count": servers.len(),
            "enabledCount": servers.iter().filter(|server| server["enabled"] == true).count(),
            "servers": server_rows,
        },
        "browser": {
            "tabCount": shell.list_browser_tabs().await?.len(),
            "activeControlCount": control["sessions"].as_array().map_or(0, Vec::len),
        },
        "resources": shell.resource_diagnostics().await?,
        "update": update_part,
        "trace": summarize_trace(&app.logs),
        "privacy": PRIVACY,
    });
    Ok(codebot_runtime::redaction::redact_value(&diagnostics))
}

/// `applicationDiagnostics()`: the app's version, packaging and the system. Electron's `electron`, `chromium` and
/// `node` versions have no counterpart here.
fn application(app: &App) -> Value {
    json!({
        "version": app.version,
        "packaged": app.packaged,
        "platform": node_platform(),
        "architecture": node_arch(),
        "osRelease": os_release(),
    })
}

/// `process.platform`.
fn node_platform() -> &'static str {
    match std::env::consts::OS {
        "macos" => "darwin",
        "windows" => "win32",
        other => other,
    }
}

/// `os.arch()`.
fn node_arch() -> &'static str {
    match std::env::consts::ARCH {
        "x86_64" => "x64",
        "aarch64" => "arm64",
        "x86" => "ia32",
        other => other,
    }
}

/// `os.release()`: the kernel release (`uname -r`); `null` on Windows here.
fn os_release() -> Option<String> {
    if cfg!(windows) {
        return None;
    }
    let output = std::process::Command::new("uname").arg("-r").output().ok()?;
    let text = String::from_utf8(output.stdout).ok()?;
    let release = text.trim();
    (output.status.success() && !release.is_empty()).then(|| release.to_owned())
}

/// `TraceFile.summarize` of `<data>/logs/trace.ndjson` (and its `.1`): per kind and name, the count, the outcomes,
/// the 95th percentile and the longest time, in `localeCompare` order of kind, then name.
pub fn summarize_trace(logs: &Path) -> Value {
    let text: String = ["trace.ndjson.1", "trace.ndjson"]
        .iter()
        .map(|name| std::fs::read_to_string(logs.join(name)).unwrap_or_default())
        .collect();
    let mut groups: Vec<(String, String, Vec<f64>, Map<String, Value>)> = Vec::new();
    for line in text.split('\n') {
        let Ok(Value::Object(span)) = serde_json::from_str::<Value>(line) else { continue };
        let (Some(kind), Some(name), Some(duration), Some(outcome)) = (
            span.get("kind").and_then(Value::as_str),
            span.get("name").and_then(Value::as_str),
            span.get("durationMs").and_then(Value::as_f64),
            span.get("outcome").and_then(Value::as_str),
        ) else {
            continue;
        };
        if !["ipc", "turn", "crash", "connect", "exit"].contains(&kind) {
            continue;
        }
        let index = if let Some(index) = groups.iter().position(|group| group.0 == kind && group.1 == name) {
            index
        } else {
            groups.push((kind.to_owned(), name.to_owned(), Vec::new(), Map::new()));
            groups.len() - 1
        };
        let group = &mut groups[index];
        group.2.push(duration);
        let count = group.3.get(outcome).and_then(Value::as_u64).unwrap_or(0) + 1;
        group.3.insert(outcome.to_owned(), count.into());
    }
    let order = |left: &str, right: &str| left.to_lowercase().cmp(&right.to_lowercase()).then_with(|| right.cmp(left));
    groups.sort_by(|left, right| order(&left.0, &right.0).then_with(|| order(&left.1, &right.1)));
    Value::Array(
        groups
            .into_iter()
            .map(|(kind, name, mut durations, outcomes)| {
                durations.sort_by(f64::total_cmp);
                #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss, clippy::cast_precision_loss)]
                let p95 = durations[(durations.len() - 1).min((durations.len() as f64 * 0.95).floor() as usize)];
                json!({
                    "kind": kind,
                    "name": name,
                    "count": durations.len(),
                    "outcomes": outcomes,
                    "p95Ms": js_number(p95),
                    "maxMs": js_number(durations[durations.len() - 1]),
                })
            })
            .collect(),
    )
}

/// A number as JavaScript writes it: whole numbers without a fraction.
fn js_number(value: f64) -> Value {
    if value.fract() == 0.0 && value.abs() < 9.007_199_254_740_992e15 {
        #[allow(clippy::cast_possible_truncation)]
        Value::from(value as i64)
    } else {
        Value::from(value)
    }
}

#[cfg(test)]
mod tests;
