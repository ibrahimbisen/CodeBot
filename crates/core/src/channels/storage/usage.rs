//! The storage scan: `src/backend/storage-usage.ts` (`StorageUsageScanner`, `StorageUsageService`) and
//! `src/backend/database/storage-usage-queries.ts`. The mailbox, the agents, the channels and the workflow runs
//! come from the services (`AppServices::agents()`); the conversations and their sizes from `codebot.db`.
use super::parse::UsageInput;
use crate::agent_groups::Failure;
use codebot_app_services::AppServices;
use codebot_db::endpoints::MainDb;
use serde_json::{Map, Value, json};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

const WALK_ENTRY_LIMIT: usize = 100_000;
const CACHE_TTL: Duration = Duration::from_secs(60);
const IDENTIFIER: usize = 128;
/// `STORAGE_LIMITS`.
const FILES: usize = 2_000;
const CONVERSATIONS: usize = 200;
const AGENTS: usize = 500;
const TITLE: usize = 255;

pub const AGENT_MISSING: &str = "The agent does not exist.";
pub const CHANNEL_MISSING: &str = "Channel not found.";
pub const FILE_GONE: &str = "The file does not exist or is already deleted.";

/// `StorageRoots`.
#[derive(Debug, Clone)]
pub struct Roots {
    pub database: PathBuf,
    pub downloads: PathBuf,
    pub caches: Vec<PathBuf>,
    pub logs: Vec<PathBuf>,
    pub runtimes: Option<PathBuf>,
    pub data: PathBuf,
}

impl Roots {
    /// The roots of `application-services.ts` for the app data folder and the folder `CodeBot` of the user.
    pub fn for_app(user_data: &Path, codebot_root: &Path) -> Self {
        Self {
            database: user_data.join("codebot.db"),
            downloads: codebot_root.join("Downloads"),
            caches: ["remote-attachments", "remote-shared-files", "remote-workspace-files"]
                .iter()
                .map(|name| user_data.join(name))
                .collect(),
            logs: ["remote", "update", "providers", "agents", "main"].iter().map(|name| user_data.join("logs").join(name)).collect(),
            runtimes: Some(codebot_provider_admin::admin::runtime_root(user_data)),
            data: user_data.to_path_buf(),
        }
    }
}

type Bytes = u64;

fn utf16_len(text: &str) -> usize {
    text.encode_utf16().count()
}

/// `wireId`.
fn wire_id(value: Option<&str>) -> Value {
    match value {
        Some(id) if !id.is_empty() && utf16_len(id) <= IDENTIFIER => json!(id),
        _ => Value::Null,
    }
}

fn text<'a>(value: &'a Value, key: &str) -> Option<&'a str> {
    value.get(key).and_then(Value::as_str)
}

/// `title.slice(0, STORAGE_LIMITS.title)` by UTF-16 units.
fn cut_title(title: &str) -> String {
    if utf16_len(title) <= TITLE {
        return title.to_owned();
    }
    String::from_utf16_lossy(&title.encode_utf16().take(TITLE).collect::<Vec<_>>())
}

// ---------- the disk walk ----------

/// `fileSize`: the size of a regular file (not a link); 0 for anything else or an error.
pub fn file_size(path: &Path) -> Bytes {
    std::fs::symlink_metadata(path).ok().filter(|info| info.is_file()).map_or(0, |info| info.len())
}

/// `measureTree(root)`: `(bytes, complete)`. A link, a missing folder or a file is 0.
pub fn measure_tree(root: &Path, entry_limit: usize) -> (Bytes, bool) {
    let Ok(start) = std::fs::canonicalize(root) else { return (0, true) };
    if !std::fs::symlink_metadata(&start).is_ok_and(|info| info.is_dir()) {
        return (0, true);
    }
    let mut pending = vec![start];
    let (mut bytes, mut entries) = (0, 0);
    while let Some(directory) = pending.pop() {
        let Ok(children) = std::fs::read_dir(&directory) else { continue };
        let mut files = Vec::new();
        for child in children.flatten() {
            entries += 1;
            if entries > entry_limit {
                return (bytes, false);
            }
            let Ok(kind) = child.file_type() else { continue };
            if kind.is_dir() {
                pending.push(child.path());
            } else if kind.is_file() {
                files.push(child.path());
            }
        }
        bytes += files.iter().map(|file| file_size(file)).sum::<u64>();
    }
    (bytes, true)
}

/// `/\.log(\.\d+)?$/` on an ASCII-digit run.
pub fn is_log_name(name: &str) -> bool {
    if name.ends_with(".log") {
        return true;
    }
    match name.rsplit_once('.') {
        Some((before, digits)) => !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit()) && before.ends_with(".log"),
        None => false,
    }
}

/// `logFiles(directory)`.
pub fn log_files(directory: &Path) -> Vec<PathBuf> {
    let Ok(children) = std::fs::read_dir(directory) else { return Vec::new() };
    children
        .flatten()
        .filter(|child| child.file_type().is_ok_and(|kind| kind.is_file()))
        .filter(|child| child.file_name().to_str().is_some_and(is_log_name))
        .map(|child| child.path())
        .collect()
}

/// `clearStorageCategory`: the log files, or everything inside the cache folders (the folders stay).
pub fn clear_category(roots: &Roots, category: &str) -> Result<(), Failure> {
    let failed = |error: std::io::Error| Failure::plain(error.to_string());
    if category == "logs" {
        for directory in &roots.logs {
            for file in log_files(directory) {
                match std::fs::remove_file(&file) {
                    Err(error) if error.kind() != std::io::ErrorKind::NotFound => return Err(failed(error)),
                    _ => {}
                }
            }
        }
        return Ok(());
    }
    for directory in &roots.caches {
        let Ok(children) = std::fs::read_dir(directory) else { continue };
        for child in children.flatten() {
            let path = child.path();
            let result = match std::fs::symlink_metadata(&path) {
                Ok(info) if info.is_dir() => std::fs::remove_dir_all(&path),
                Ok(_) => std::fs::remove_file(&path),
                Err(error) => Err(error),
            };
            match result {
                Err(error) if error.kind() != std::io::ErrorKind::NotFound => return Err(failed(error)),
                _ => {}
            }
        }
    }
    Ok(())
}

// ---------- the scan ----------

struct Thread {
    id: String,
    agent_id: String,
    title: String,
}

struct Placement {
    thread_id: String,
    message_id: String,
    created_at: String,
}

struct Measured {
    stored: Value,
    placement: Option<Placement>,
    thread_ids: HashSet<String>,
    channel_message_id: Option<String>,
    agent_id: Option<String>,
    bytes: Bytes,
    available: bool,
    modified_at: Option<String>,
}

impl Measured {
    fn path(&self) -> &str {
        text(&self.stored, "path").unwrap_or_default()
    }
}

/// `StorageScan`.
pub struct Scan {
    pub usage: Value,
    pub files: Vec<Value>,
}

fn unique_bytes<'a>(files: impl IntoIterator<Item = &'a Measured>) -> Bytes {
    let mut by_path: HashMap<&str, Bytes> = HashMap::new();
    for file in files {
        by_path.insert(file.path(), file.bytes);
    }
    by_path.values().sum()
}

fn breakdown_row(category: &str, bytes: Bytes) -> Value {
    json!({ "category": category, "bytes": bytes, "removable": category == "caches" || category == "logs" })
}

/// `largestFirst`: the biggest first (stable), cut to the limit; whether rows were cut.
fn largest_first<T>(mut rows: Vec<(Bytes, T)>, limit: usize) -> (Vec<(Bytes, T)>, bool) {
    rows.sort_by(|left, right| right.0.cmp(&left.0));
    let cut = rows.len() > limit;
    rows.truncate(limit);
    (rows, cut)
}

/// The sources of the scan.
#[derive(Clone)]
pub struct Sources {
    pub roots: Roots,
    /// `db:threads.storage.*`: the method and its params.
    pub db: Arc<dyn Fn(&str, Value) -> Result<Value, Failure> + Send + Sync>,
    pub services: AppServices,
}

impl Sources {
    /// The database of the app (`codebot.db`).
    pub fn app_db(db: Arc<MainDb>) -> Arc<dyn Fn(&str, Value) -> Result<Value, Failure> + Send + Sync> {
        Arc::new(move |method, params| {
            db.call("db:init", &json!({})).map_err(|error| Failure::plain(error.message))?;
            db.call(method, &params).map_err(|error| Failure::plain(error.message))
        })
    }
}

impl Sources {
    fn db_call(&self, method: &str, params: Value) -> Result<Value, Failure> {
        (self.db)(method, params)
    }

    fn threads(&self, agent_id: Option<&str>) -> Result<Vec<Thread>, Failure> {
        let params = agent_id.map_or_else(|| json!({}), |id| json!({ "agentId": id }));
        let rows = self.db_call("db:threads.storage.threads", params)?;
        Ok(rows
            .as_array()
            .into_iter()
            .flatten()
            .map(|row| Thread {
                id: text(row, "threadId").unwrap_or_default().to_owned(),
                agent_id: text(row, "agentId").unwrap_or_default().to_owned(),
                title: text(row, "title").unwrap_or_default().to_owned(),
            })
            .collect())
    }

    fn thread_size(&self, thread_id: &str) -> Result<(u64, u64), Failure> {
        let row = self.db_call("db:threads.storage.threadSize", json!({ "threadId": thread_id }))?;
        Ok((row["messageCount"].as_u64().unwrap_or(0), row["bytes"].as_u64().unwrap_or(0)))
    }

    /// `#placements`: the places of the attachments in the messages of `threads`, by attachment id.
    fn placements(&self, threads: &HashMap<&str, &Thread>) -> Result<HashMap<String, Vec<Placement>>, Failure> {
        let mut by_attachment: HashMap<String, Vec<Placement>> = HashMap::new();
        if threads.is_empty() {
            return Ok(by_attachment);
        }
        let mut after = Some(String::new());
        while let Some(cursor) = after {
            let page = self.db_call("db:threads.storage.placementPage", json!({ "afterId": cursor, "limit": 500 }))?;
            for placement in page["placements"].as_array().into_iter().flatten() {
                let thread_id = text(placement, "threadId").unwrap_or_default();
                if !threads.contains_key(thread_id) {
                    continue;
                }
                by_attachment.entry(text(placement, "attachmentId").unwrap_or_default().to_owned()).or_default().push(Placement {
                    thread_id: thread_id.to_owned(),
                    message_id: text(placement, "messageId").unwrap_or_default().to_owned(),
                    created_at: text(placement, "createdAt").unwrap_or_default().to_owned(),
                });
            }
            after = page["nextId"].as_str().map(str::to_owned);
        }
        Ok(by_attachment)
    }

    /// `scan(input)`.
    async fn scan(&self, input: &UsageInput) -> Result<Scan, Failure> {
        let scanned_at = codebot_db::schema::now_iso();
        let service = self.services.agents();
        let agents: Vec<(String, String)> = service
            .list_agents()
            .await?
            .iter()
            .map(|agent| (text(agent, "id").unwrap_or_default().to_owned(), text(agent, "workspacePath").unwrap_or_default().to_owned()))
            .collect();
        let scope_agent = input.agent_id.as_ref().and_then(|id| agents.iter().find(|(agent, _)| agent == id)).cloned();
        if input.scope == "agent" && scope_agent.is_none() {
            return Err(Failure::plain(AGENT_MISSING));
        }
        let channel_files: Option<Vec<Value>> = match (input.scope.as_str(), &input.channel_id) {
            ("channel", Some(channel)) => Some(service.storage_channel_files(channel).await?.ok_or_else(|| Failure::plain(CHANNEL_MISSING))?),
            _ => None,
        };
        let stored_files = service.list_stored_files().await?;
        let workflow_files = if input.scope == "host" { service.storage_workflow_files().await? } else { Vec::new() };

        let this = self.clone();
        let (input, agents, scope_agent) = (input.clone(), agents, scope_agent);
        let scanned = scanned_at.clone();
        tokio::task::spawn_blocking(move || {
            this.scan_blocking(&input, &agents, scope_agent, channel_files, stored_files, workflow_files, &scanned)
        })
        .await
        .map_err(|error| Failure::plain(error.to_string()))?
    }

    #[allow(clippy::too_many_arguments)]
    fn scan_blocking(
        &self,
        input: &UsageInput,
        agents: &[(String, String)],
        scope_agent: Option<(String, String)>,
        channel_files: Option<Vec<Value>>,
        stored_files: Vec<Value>,
        workflow_files: Vec<Value>,
        scanned_at: &str,
    ) -> Result<Scan, Failure> {
        let mut threads = if channel_files.is_some() { Vec::new() } else { self.threads(input.agent_id.as_deref())? };
        if input.scope == "conversation" {
            threads.retain(|thread| Some(&thread.id) == input.conversation_id.as_ref());
        }
        let thread_by_id: HashMap<&str, &Thread> = threads.iter().map(|thread| (thread.id.as_str(), thread)).collect();
        let placements = self.placements(&thread_by_id)?;
        let channel_message: HashMap<String, String> = channel_files
            .iter()
            .flatten()
            .map(|entry| (text(entry, "attachmentId").unwrap_or_default().to_owned(), text(entry, "messageId").unwrap_or_default().to_owned()))
            .collect();
        let files = measure_files(input, &stored_files, placements, &thread_by_id, &channel_message);
        let mut thread_sizes: HashMap<String, (u64, u64)> = HashMap::new();
        for thread in &threads {
            thread_sizes.insert(thread.id.clone(), self.thread_size(&thread.id)?);
        }
        let mut files_by_thread: HashMap<&str, Vec<&Measured>> = HashMap::new();
        for file in &files {
            for thread_id in &file.thread_ids {
                files_by_thread.entry(thread_id.as_str()).or_default().push(file);
            }
        }
        let conversation_rows: Vec<(Bytes, Value)> = threads
            .iter()
            .filter_map(|thread| conversation_row(thread, &thread_sizes, files_by_thread.get(thread.id.as_str()).map_or(&[][..], Vec::as_slice)))
            .collect();
        let (conversations, conversations_cut) = largest_first(conversation_rows, CONVERSATIONS);
        let owners: HashMap<&str, &Value> =
            workflow_files.iter().map(|owner| (text(owner, "attachmentId").unwrap_or_default(), owner)).collect();
        let all_rows: Vec<(Bytes, Value)> =
            files.iter().map(|file| (file.bytes, file_row(file, &thread_by_id, &owners, scanned_at))).collect();
        let (mut all_rows, _) = largest_first(all_rows, usize::MAX);
        let shown_rows: Vec<Value> = all_rows.iter().take(FILES).map(|(_, row)| row.clone()).collect();
        let mut truncated = conversations_cut || all_rows.len() > FILES;
        let sum = |source: &str| unique_bytes(files.iter().filter(|file| text(&file.stored, "source") == Some(source)));
        let chat_bytes: u64 = thread_sizes.values().map(|size| size.1).sum();
        let roots = &self.roots_ref();
        let (breakdown, agent_rows) = if input.scope == "host" {
            let mut complete = true;
            let mut measure = |path: &Path| {
                let (bytes, whole) = measure_tree(path, WALK_ENTRY_LIMIT);
                complete &= whole;
                bytes
            };
            let mut by_workspace: Vec<(String, Bytes)> = Vec::new();
            for (_, path) in agents {
                if !by_workspace.iter().any(|(seen, _)| seen == path) {
                    by_workspace.push((path.clone(), measure(Path::new(path))));
                }
            }
            let caches: u64 = roots.caches.iter().map(|path| measure(path)).sum();
            let logs: u64 = roots.logs.iter().flat_map(|directory| log_files(directory)).map(|file| file_size(&file)).sum();
            let downloads = measure(&roots.downloads);
            let runtimes = roots.runtimes.as_ref().map_or(0, |path| measure(path));
            truncated |= !complete;
            let database: u64 = [
                roots.database.clone(),
                PathBuf::from(format!("{}-wal", roots.database.display())),
                PathBuf::from(format!("{}-shm", roots.database.display())),
            ]
            .iter()
            .map(|path| file_size(path))
            .sum();
            let breakdown = vec![
                breakdown_row("workspaces", by_workspace.iter().map(|(_, bytes)| bytes).sum()),
                breakdown_row("attachments", sum("attachment")),
                breakdown_row("generated", sum("generated")),
                breakdown_row("chats", database),
                breakdown_row("downloads", downloads),
                breakdown_row("caches", caches),
                breakdown_row("runtimes", runtimes),
                breakdown_row("logs", logs),
            ];
            let rows: Vec<(Bytes, Value)> = agents
                .iter()
                .filter_map(|(id, path)| {
                    wire_id(Some(id)).as_str()?;
                    let workspace = by_workspace.iter().find(|(seen, _)| seen == path).map_or(0, |(_, bytes)| *bytes);
                    Some(agent_row(id, workspace, &files, &threads, &thread_sizes))
                })
                .collect();
            let (rows, cut) = largest_first(rows, AGENTS);
            truncated |= cut;
            (breakdown, rows.into_iter().map(|(_, row)| row).collect())
        } else if let (true, Some((id, path))) = (input.scope == "agent", scope_agent.as_ref()) {
            let (bytes, whole) = measure_tree(Path::new(path), WALK_ENTRY_LIMIT);
            truncated |= !whole;
            let breakdown = vec![
                breakdown_row("workspaces", bytes),
                breakdown_row("attachments", sum("attachment")),
                breakdown_row("generated", sum("generated")),
                breakdown_row("chats", chat_bytes),
            ];
            (breakdown, vec![agent_row(id, bytes, &files, &threads, &thread_sizes).1])
        } else {
            (
                vec![breakdown_row("attachments", sum("attachment")), breakdown_row("generated", sum("generated")), breakdown_row("chats", chat_bytes)],
                Vec::new(),
            )
        };
        let free = super::disk_space(&roots.data)["freeBytes"].clone();
        let mut usage = json!({
            "scope": input.scope,
            "agentId": input.agent_id,
            "conversationId": input.conversation_id,
            "scannedAt": scanned_at,
            "freeBytes": free,
            "breakdown": breakdown,
            "agents": agent_rows,
            "conversations": conversations.into_iter().map(|(_, row)| row).collect::<Vec<_>>(),
            "files": shown_rows,
            "truncated": truncated,
        });
        if let Some(channel) = &input.channel_id {
            usage["channelId"] = json!(channel);
        }
        let files = if input.scope == "host" { all_rows.drain(..).map(|(_, row)| row).collect() } else { usage["files"].as_array().cloned().unwrap_or_default() };
        Ok(Scan { usage, files })
    }

    fn roots_ref(&self) -> &Roots {
        &self.roots
    }
}

/// `#measureFiles`.
fn measure_files(
    input: &UsageInput,
    stored_files: &[Value],
    mut placements: HashMap<String, Vec<Placement>>,
    thread_by_id: &HashMap<&str, &Thread>,
    channel_message: &HashMap<String, String>,
) -> Vec<Measured> {
    let mut seen = HashSet::new();
    let mut measured = Vec::new();
    for stored in stored_files {
        let id = stored["attachment"]["id"].as_str().unwrap_or_default().to_owned();
        if seen.contains(&id) {
            continue;
        }
        let mut shown = placements.remove(&id).unwrap_or_default();
        shown.sort_by(|left, right| left.created_at.cmp(&right.created_at));
        let in_scope = input.scope == "host"
            || !shown.is_empty()
            || (input.scope == "agent" && stored.get("agentId").and_then(Value::as_str) == input.agent_id.as_deref() && input.agent_id.is_some())
            || channel_message.contains_key(&id);
        if !in_scope {
            continue;
        }
        seen.insert(id.clone());
        let thread_ids: HashSet<String> = shown.iter().map(|entry| entry.thread_id.clone()).collect();
        let placement_agent = shown.first().and_then(|first| thread_by_id.get(first.thread_id.as_str())).map(|thread| thread.agent_id.clone());
        let stored_agent = text(stored, "agentId").map(str::to_owned);
        let agent_id = if input.scope == "agent" { input.agent_id.clone() } else { placement_agent.or(stored_agent) };
        let info = std::fs::symlink_metadata(text(stored, "path").unwrap_or_default()).ok().filter(|info| info.is_file());
        measured.push(Measured {
            stored: stored.clone(),
            placement: shown.into_iter().next(),
            thread_ids,
            channel_message_id: channel_message.get(&id).cloned(),
            agent_id,
            bytes: info.as_ref().map_or(0, |info| info.len()),
            available: info.is_some(),
            modified_at: info.as_ref().and_then(|info| info.modified().ok()).map(|time| {
                let millis = time.duration_since(std::time::UNIX_EPOCH).map_or_else(|before| -(before.duration().as_millis() as i64), |after| after.as_millis() as i64);
                codebot_db::schema::iso_from_millis(millis)
            }),
        });
    }
    measured
}

/// `#fileRow`.
fn file_row(file: &Measured, threads: &HashMap<&str, &Thread>, owners: &HashMap<&str, &Value>, scanned_at: &str) -> Value {
    let thread = file.placement.as_ref().and_then(|placement| threads.get(placement.thread_id.as_str()));
    let conversation_id = wire_id(thread.map(|thread| thread.id.as_str()));
    let message_id = if conversation_id.is_null() {
        wire_id(file.channel_message_id.as_deref())
    } else {
        wire_id(file.placement.as_ref().map(|placement| placement.message_id.as_str()))
    };
    let source = text(&file.stored, "source").unwrap_or_default();
    let attachment_id = file.stored["attachment"]["id"].as_str().unwrap_or_default();
    let owner = if source == "generated" { owners.get(attachment_id) } else { None };
    let created_at = file
        .stored
        .get("createdAt")
        .filter(|value| !value.is_null())
        .cloned()
        .or_else(|| file.placement.as_ref().map(|placement| json!(placement.created_at)))
        .or_else(|| owner.and_then(|owner| owner.get("createdAt")).filter(|value| !value.is_null()).cloned())
        .or_else(|| file.modified_at.as_ref().map(|modified| json!(modified)))
        .unwrap_or_else(|| json!(scanned_at));
    let mut row: Map<String, Value> = file.stored["attachment"].as_object().cloned().unwrap_or_default();
    row.insert("source".into(), json!(source));
    row.insert("agentId".into(), wire_id(file.agent_id.as_deref()));
    row.insert(
        "conversation".into(),
        match (thread, conversation_id.is_null()) {
            (Some(thread), false) => json!({ "id": conversation_id, "title": cut_title(&thread.title) }),
            _ => Value::Null,
        },
    );
    row.insert("messageId".into(), message_id);
    row.insert("createdAt".into(), created_at);
    row.insert("status".into(), json!(if file.available { "available" } else { "missing" }));
    row.insert("deletable".into(), json!(true));
    if let Some(workflow) = owner.and_then(|owner| owner.get("workflow")) {
        row.insert("workflow".into(), workflow.clone());
    }
    Value::Object(row)
}

fn conversation_row(thread: &Thread, sizes: &HashMap<String, (u64, u64)>, shown: &[&Measured]) -> Option<(Bytes, Value)> {
    let id = wire_id(Some(&thread.id));
    let agent_id = wire_id(Some(&thread.agent_id));
    if id.is_null() || agent_id.is_null() {
        return None;
    }
    let (messages, bytes) = sizes.get(&thread.id).copied().unwrap_or((0, 0));
    let total = bytes + unique_bytes(shown.iter().copied());
    Some((
        total,
        json!({ "id": id, "title": cut_title(&thread.title), "agentId": agent_id, "bytes": total, "fileCount": shown.len(), "messageCount": messages }),
    ))
}

fn agent_row(agent_id: &str, workspace: Bytes, files: &[Measured], threads: &[Thread], sizes: &HashMap<String, (u64, u64)>) -> (Bytes, Value) {
    let chats: Vec<&Thread> = threads.iter().filter(|thread| thread.agent_id == agent_id).collect();
    let owned: Vec<&Measured> = files
        .iter()
        .filter(|file| {
            if file.thread_ids.is_empty() {
                file.agent_id.as_deref() == Some(agent_id)
            } else {
                chats.iter().any(|thread| file.thread_ids.contains(&thread.id))
            }
        })
        .collect();
    let chat_bytes: u64 = chats.iter().map(|thread| sizes.get(&thread.id).map_or(0, |size| size.1)).sum();
    let bytes = workspace + unique_bytes(owned.iter().copied()) + chat_bytes;
    (bytes, json!({ "agentId": agent_id, "bytes": bytes, "fileCount": owned.len(), "conversationCount": chats.len() }))
}

// ---------- the service ----------

fn scope_key(input: &UsageInput) -> String {
    json!([input.scope, input.agent_id, input.conversation_id, input.channel_id]).to_string()
}

struct Cached {
    at: Instant,
    stored_files: usize,
    scan: Arc<Scan>,
}

#[derive(Default)]
struct State {
    cache: HashMap<String, Cached>,
    generation: u64,
}

/// `StorageUsageService`.
pub struct Service {
    sources: Sources,
    state: Mutex<State>,
    gate: tokio::sync::Mutex<()>,
    library_files: Box<dyn Fn() -> HashSet<String> + Send + Sync>,
}

impl Service {
    pub fn new(sources: Sources, library_files: impl Fn() -> HashSet<String> + Send + Sync + 'static) -> Self {
        Self { sources, state: Mutex::new(State::default()), gate: tokio::sync::Mutex::new(()), library_files: Box::new(library_files) }
    }

    fn state(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// `#scan(input)`: the scan of the last minute, else a new one (one at a time). A new or deleted file ends the
    /// minute.
    async fn cached_scan(&self, input: &UsageInput) -> Result<Arc<Scan>, Failure> {
        let _turn = self.gate.lock().await;
        let key = scope_key(input);
        let stored_files = self.sources.services.agents().list_stored_files().await?.len();
        if input.force != Some(true)
            && let Some(cached) = self.state().cache.get(&key)
            && cached.at.elapsed() < CACHE_TTL
            && cached.stored_files == stored_files
        {
            return Ok(Arc::clone(&cached.scan));
        }
        let generation = self.state().generation;
        let scan = Arc::new(self.sources.scan(input).await?);
        let mut state = self.state();
        if state.generation == generation {
            state.cache.insert(key, Cached { at: Instant::now(), stored_files, scan: Arc::clone(&scan) });
        }
        Ok(scan)
    }

    /// `usage(input)`: the files of the Library first.
    pub async fn usage(&self, input: &UsageInput) -> Result<Value, Failure> {
        let scan = self.cached_scan(input).await?;
        let library = (self.library_files)();
        if library.is_empty() {
            return Ok(scan.usage.clone());
        }
        let mut usage = scan.usage.clone();
        usage["files"] = Value::Array(library_files_first(&scan.files, &library));
        Ok(usage)
    }

    /// `usage(input, visibleFile)`: only the file rows that pass the filter, the Library files first.
    pub async fn usage_visible(&self, input: &UsageInput, visible: &(dyn Fn(&Value) -> bool + Send + Sync)) -> Result<Value, Failure> {
        let scan = self.cached_scan(input).await?;
        let library = (self.library_files)();
        let files: Vec<Value> = scan.files.iter().filter(|file| visible(file)).cloned().collect();
        let mut usage = scan.usage.clone();
        usage["files"] = Value::Array(library_files_first(&files, &library));
        Ok(usage)
    }

    /// `hostFiles()`: `(scannedAt, every file of the host)`.
    pub async fn host_files(&self) -> Result<(String, Vec<Value>), Failure> {
        let scan = self.cached_scan(&UsageInput { scope: "host".into(), agent_id: None, conversation_id: None, channel_id: None, force: None }).await?;
        Ok((scan.usage["scannedAt"].as_str().unwrap_or_default().to_owned(), scan.files.clone()))
    }

    /// `deleteFile(fileId)`.
    pub async fn delete_file(&self, file_id: &str) -> Result<(), Failure> {
        let agents = self.sources.services.agents();
        let known = agents.list_stored_files().await?.iter().any(|file| file["attachment"]["id"].as_str() == Some(file_id));
        if !known {
            return Err(Failure::plain(FILE_GONE));
        }
        let result = agents.delete_stored_file(file_id).await;
        self.invalidate();
        Ok(result?)
    }

    /// `clear(category)`.
    pub async fn clear(&self, category: &str) -> Result<(), Failure> {
        let roots = self.sources.roots.clone();
        let category = category.to_owned();
        let result = tokio::task::spawn_blocking(move || clear_category(&roots, &category))
            .await
            .map_err(|error| Failure::plain(error.to_string()));
        self.invalidate();
        result?
    }

    /// `invalidate()`.
    pub fn invalidate(&self) {
        let mut state = self.state();
        state.generation += 1;
        state.cache.clear();
    }
}

/// `libraryFilesFirst`.
fn library_files_first(rows: &[Value], library: &HashSet<String>) -> Vec<Value> {
    let in_library = |row: &Value| row["id"].as_str().is_some_and(|id| library.contains(id));
    let kept: HashSet<usize> = rows.iter().enumerate().filter(|(_, row)| in_library(row)).map(|(index, _)| index).take(FILES).collect();
    let mut room = FILES - kept.len();
    let mut out = Vec::new();
    for (index, row) in rows.iter().enumerate() {
        if kept.contains(&index) {
            out.push(row.clone());
        } else if !in_library(row) && room > 0 {
            room -= 1;
            out.push(row.clone());
        }
    }
    out
}
