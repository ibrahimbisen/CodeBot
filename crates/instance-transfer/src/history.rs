//! The chat history of the transfer (`src/main/instance-transfer-history.ts`): the threads of an agent and the
//! messages of a channel, as parts of at most 200 messages with an index and the files they hold. The reading and
//! writing of the threads and of the channel store is the app's (`AgentService::read_transfer_history`,
//! `import_transfer_history` and `ChannelStorePort`); the archive side is here.
//!
//! The input of `import_transfer_history` (`ImportHistoryThreadInput`) as JSON: `{ agentId, thread: { ...thread,
//! routineId, messages }, files: { [attachmentId]: { path, name, mimeType } }, agentIds, routineIds, runIds }`
//! (the maps as objects, key to id).
use std::collections::HashSet;
use std::path::Path;

use codebot_app_catalog::agent_text::source_text;
use codebot_app_catalog::error::{ChannelError, Outcome};
use codebot_app_catalog::import::archive::{Archive, read_entries};
use codebot_app_services::AgentService;
use serde_json::{Map, Value, json};

use crate::parts::ChannelStorePort;
use crate::zip::ZipEntry;

pub const PART_MESSAGES: usize = 200;
pub const PART_MAX_BYTES: u64 = 64 * 1024 * 1024;
const TITLE_SOURCES: [&str; 3] = ["auto", "agent", "user"];
const ORIGINS: [&str; 2] = ["user", "agent"];
const TASK_TITLE_LIMIT: usize = 120;
const ROUTINE_RUN_EVENT_PREFIX: &str = "routine-run-event:";
const ROUTINE_RUN_STATUSES: [&str; 6] = ["running", "needs-attention", "succeeded", "failed", "interrupted", "cancelled"];
const IDENTIFIER_LIMIT: usize = 256;

/// The agent ids to keys of an export (`agentKeys`).
pub type Keys<'a> = &'a [(String, String)];

fn plain(message: impl Into<String>) -> ChannelError {
    ChannelError::plain(message)
}

fn key_of<'a>(keys: Keys<'a>, id: &str) -> Option<&'a str> {
    keys.iter().find(|(known, _)| known == id).map(|(_, key)| key.as_str())
}

fn lookup<'a>(map: &'a Map<String, Value>, key: &str) -> Option<&'a str> {
    map.get(key).and_then(Value::as_str)
}

fn units(text: &str, end: usize) -> String {
    let all: Vec<u16> = text.encode_utf16().take(end).collect();
    String::from_utf16_lossy(&all)
}

fn bytes_entry(name: String, bytes: Vec<u8>) -> ZipEntry {
    ZipEntry { name, read: Box::new(move || Ok(bytes)), executable: None }
}

/// `jsonPart(value)`: the byte size and the bytes of `JSON.stringify(value)`.
fn json_part(items: &[Value]) -> Vec<u8> {
    codebot_services::js::stringify(&Value::Array(items.to_vec())).into_bytes()
}

/// `messageFiles(message)`: the attachments and the voice recording.
pub fn message_files(message: &Value) -> Vec<&Value> {
    let mut files: Vec<&Value> = message["attachments"].as_array().map(|list| list.iter().collect()).unwrap_or_default();
    if let Some(voice) = message.get("voiceRecording").filter(|voice| !voice.is_null() && voice.as_bool() != Some(false)) {
        files.push(voice);
    }
    files
}

/// `exportedMessage(message, agentKeys)`: without the delivery and the reactions; the sender as its key.
fn exported_message(message: &Value, keys: Keys<'_>) -> Value {
    let mut copy = message.clone();
    let Some(object) = copy.as_object_mut() else { return copy };
    for name in ["delivery", "reaction", "reactions"] {
        object.shift_remove(name);
    }
    let sender = object.shift_remove("senderAgentId");
    if let Some(key) = sender.as_ref().and_then(Value::as_str).and_then(|id| key_of(keys, id)) {
        object.insert("senderAgentId".into(), json!(key));
    }
    copy
}

async fn add_message_files(
    agents: &dyn AgentService,
    messages: &[&Value],
    folder: &str,
    files: &mut Vec<Value>,
    seen: &mut HashSet<String>,
    entries: &mut Vec<ZipEntry>,
) -> (u64, usize) {
    let (mut bytes, mut missing) = (0u64, 0usize);
    for attachment in messages.iter().flat_map(|message| message_files(message)) {
        let Some(id) = attachment["id"].as_str() else { continue };
        if !seen.insert(id.to_owned()) {
            continue;
        }
        let Ok(Some(file)) = agents.resolve_transfer_file(id).await else {
            missing += 1;
            continue;
        };
        let path = format!("{folder}{}", files.len() + 1);
        files.push(json!({ "id": id, "path": path, "name": file["name"], "mimeType": file["mimeType"] }));
        bytes += attachment["size"].as_f64().unwrap_or(0.0) as u64;
        let source = file["path"].as_str().unwrap_or_default().to_owned();
        entries.push(ZipEntry { name: path, read: Box::new(move || std::fs::read(source)), executable: None });
    }
    (bytes, missing)
}

fn warn_of(warnings: &mut Vec<String>, key: &str, name: &str, count: usize) {
    if count > 0 {
        warnings.push(source_text(key, &[("name", name), ("count", &count.to_string())]));
    }
}

/// `exportHistory(agents, agentId, prefix, agentKeys, entries)`: the index file of the agent's chats and the bytes
/// they add, or no index when there are no chats.
pub async fn export_history(
    agents: &dyn AgentService,
    (agent_id, name): (&str, &str),
    prefix: &str,
    keys: Keys<'_>,
    entries: &mut Vec<ZipEntry>,
    warnings: &mut Vec<String>,
) -> Outcome<(Option<String>, u64)> {
    let threads = match agents.read_transfer_history(agent_id).await {
        Ok(threads) => threads,
        // The app has not wired the history yet: there are no chats to take.
        Err(error) if error.is_not_ready() => Vec::new(),
        Err(error) => return Err(plain(error.message)),
    };
    if threads.is_empty() {
        return Ok((None, 0));
    }
    let folder = format!("{prefix}history");
    let (mut files, mut seen, mut index_threads, mut bytes) = (Vec::new(), HashSet::new(), Vec::new(), 0u64);
    let mut missing = 0usize;
    for (thread_index, thread) in threads.iter().enumerate() {
        let messages: Vec<Value> = thread["messages"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|message| exported_message(message, keys))
            .collect();
        let refs: Vec<&Value> = messages.iter().collect();
        let (added, lost) = add_message_files(agents, &refs, &format!("{folder}/files/"), &mut files, &mut seen, entries).await;
        bytes += added;
        missing += lost;
        let mut parts = Vec::new();
        for chunk in messages.chunks(PART_MESSAGES) {
            let name = format!("{folder}/chat-{}-{}.json", thread_index + 1, parts.len() + 1);
            let data = json_part(chunk);
            bytes += data.len() as u64;
            parts.push(name.clone());
            entries.push(bytes_entry(name, data));
        }
        let mut item = json!({
            "main": thread["main"], "title": thread["title"], "titleSource": thread["titleSource"],
            "origin": thread["origin"], "archived": thread["archived"], "routineKey": thread["routineId"],
            "parts": parts,
        });
        if thread["preview"].as_str().is_some_and(|preview| !preview.is_empty()) {
            item["preview"] = thread["preview"].clone();
        }
        index_threads.push(item);
    }
    warn_of(warnings, "error.import.transferChatFilesSkipped", name, missing);
    let index = format!("{folder}/index.json");
    let data = codebot_services::js::stringify(&json!({ "threads": index_threads, "files": files })).into_bytes();
    bytes += data.len() as u64;
    entries.push(bytes_entry(index.clone(), data));
    Ok((Some(index), bytes))
}

/// `parsed(bytes, decode, fallback)`: the JSON of UTF-8 bytes (a leading byte order mark is dropped, as
/// `TextDecoder` does), or `None`.
fn parsed(bytes: Option<&Vec<u8>>) -> Option<Value> {
    let bytes = bytes?;
    let bytes = bytes.strip_prefix(&[0xef, 0xbb, 0xbf]).unwrap_or(bytes);
    serde_json::from_str(std::str::from_utf8(bytes).ok()?).ok()
}

fn in_folder(path: &Value, folder: &str) -> bool {
    path.as_str().is_some_and(|path| path.starts_with(folder) && !path.contains(".."))
}

fn index_file(item: &Value, in_place: impl Fn(&Value) -> bool) -> Option<Value> {
    let (id, name, mime) = (item["id"].as_str()?, item["name"].as_str()?, item["mimeType"].as_str()?);
    if !item.is_object() || !in_place(&item["path"]) {
        return None;
    }
    Some(json!({ "id": id, "path": item["path"], "name": units(name, 255), "mimeType": units(mime, 255) }))
}

/// `fitAgentTaskTitle(title)`.
fn fit_title(title: &str) -> String {
    if title.encode_utf16().count() > TASK_TITLE_LIMIT {
        format!("{}…", units(title, TASK_TITLE_LIMIT - 1))
    } else {
        title.to_owned()
    }
}

/// `decodeIndexValue(value, folder)`: the threads and files of an index, or `None`.
fn decode_index(value: &Value, folder: &str) -> Option<(Vec<Value>, Vec<Value>)> {
    let (threads, files) = (value.get("threads")?.as_array()?, value.get("files")?.as_array()?);
    if !value.is_object() {
        return None;
    }
    let threads: Vec<Value> = threads
        .iter()
        .filter(|item| item.is_object() && item["parts"].as_array().is_some_and(|parts| parts.iter().all(|part| in_folder(part, folder))))
        .map(|item| {
            let title_source = TITLE_SOURCES.iter().copied().find(|name| item["titleSource"] == *name).unwrap_or("agent");
            let origin = ORIGINS.iter().copied().find(|name| item["origin"] == *name).unwrap_or("user");
            let title = match item["title"].as_str() {
                Some(title) if !codebot_catalog::skills::js_trim(title).is_empty() => fit_title(title),
                _ => codebot_agent_host::texts::text("status.agent.importedChatTitle"),
            };
            let main = item["main"] == Value::Bool(true);
            let mut thread = json!({
                "main": main, "title": title, "titleSource": title_source, "origin": origin,
                "archived": item["archived"] == Value::Bool(true),
                "routineKey": if item["routineKey"].is_string() { item["routineKey"].clone() } else { Value::Null },
                "parts": item["parts"],
            });
            if main && item["preview"].is_string() {
                thread["preview"] = item["preview"].clone();
            }
            thread
        })
        .collect();
    let files = files.iter().filter_map(|item| index_file(item, |path| in_folder(path, folder))).collect();
    let main = threads.iter().position(|thread| thread["main"] == Value::Bool(true));
    let threads = threads
        .into_iter()
        .enumerate()
        .filter(|(number, thread)| thread["main"] != Value::Bool(true) || Some(*number) == main)
        .map(|(_, thread)| thread)
        .collect();
    Some((threads, files))
}

fn decode_part(bytes: Option<&Vec<u8>>, valid: fn(&Value) -> bool) -> Option<(Vec<Value>, usize)> {
    let Some(Value::Array(items)) = parsed(bytes) else { return None };
    let all = items.len();
    let messages: Vec<Value> = items.into_iter().filter(valid).collect();
    let removed = all - messages.len();
    Some((messages, removed))
}

#[cfg(unix)]
fn write_private(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;
    std::fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(path)?.write_all(bytes)
}

#[cfg(not(unix))]
fn write_private(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    use std::io::Write;
    std::fs::OpenOptions::new().write(true).create_new(true).open(path)?.write_all(bytes)
}

fn make_private_directory(path: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(path)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700))?;
    }
    Ok(())
}

async fn extract_message_files(archive: &Archive, files: Vec<Value>, directory: &Path) -> (Map<String, Value>, usize) {
    let wanted = files.len();
    let (archive, directory) = (archive.clone(), directory.to_owned());
    tokio::task::spawn_blocking(move || {
        let (mut extracted, mut skipped) = (Map::new(), 0usize);
        for (number, file) in files.iter().enumerate() {
            let path = file["path"].as_str().unwrap_or_default();
            if archive.get(path).is_none() {
                skipped += 1;
                continue;
            }
            let target = directory.join((number + 1).to_string());
            let written = read_entries(&archive, [path], u64::MAX)
                .ok()
                .and_then(|mut read| read.remove(path))
                .is_some_and(|bytes| write_private(&target, &bytes).is_ok());
            if written {
                extracted.insert(
                    file["id"].as_str().unwrap_or_default().to_owned(),
                    json!({ "path": target.to_string_lossy(), "name": file["name"], "mimeType": file["mimeType"] }),
                );
            } else {
                skipped += 1;
            }
        }
        (extracted, skipped)
    })
    .await
    .unwrap_or_else(|_| (Map::new(), wanted))
}

/// What `importHistory` is given.
pub struct HistoryImport<'a> {
    pub index: &'a str,
    pub agent_id: &'a str,
    pub agent_name: &'a str,
    pub prefix: &'a str,
    pub agent_ids: &'a Map<String, Value>,
    pub routine_ids: &'a Map<String, Value>,
    pub run_ids: &'a Map<String, Value>,
    pub scratch: &'a Path,
    pub reader_id: &'a str,
}

fn io_failure(error: &std::io::Error) -> ChannelError {
    plain(error.to_string())
}

/// `importHistory(archive, agents, input, warnings)`.
pub async fn import_history(
    archive: &Archive,
    agents: &dyn AgentService,
    input: &HistoryImport<'_>,
    warnings: &mut Vec<String>,
) -> Outcome<()> {
    let folder = format!("{}history/", input.prefix);
    let read = read_entries(archive, [input.index], PART_MAX_BYTES)?;
    let Some((threads, files)) = parsed(read.get(input.index)).and_then(|value| decode_index(&value, &folder)) else {
        warnings.push(source_text("error.import.transferHistorySkipped", &[("name", input.agent_name)]));
        return Ok(());
    };
    let directory = input.scratch.join(uuid::Uuid::new_v4().to_string());
    make_private_directory(&directory).map_err(|error| io_failure(&error))?;
    let result = import_threads(archive, agents, input, &threads, files, &directory, warnings).await;
    let _ = std::fs::remove_dir_all(&directory);
    result
}

async fn import_threads(
    archive: &Archive,
    agents: &dyn AgentService,
    input: &HistoryImport<'_>,
    threads: &[Value],
    files: Vec<Value>,
    directory: &Path,
    warnings: &mut Vec<String>,
) -> Outcome<()> {
    let (extracted, skipped) = extract_message_files(archive, files, directory).await;
    let (mut failed, mut damaged, mut removed) = (0usize, 0usize, 0usize);
    for thread in threads {
        let one: Outcome<()> = async {
            let mut messages = Vec::new();
            for part in thread["parts"].as_array().into_iter().flatten().filter_map(Value::as_str) {
                let read = read_entries(archive, [part], PART_MAX_BYTES)?;
                match decode_part(read.get(part), codebot_db::validators::is_conversation_message) {
                    Some((part, unread)) => {
                        messages.extend(part);
                        removed += unread;
                    }
                    None => damaged += 1,
                }
            }
            if messages.is_empty() {
                return Ok(());
            }
            let mut item = thread.clone();
            item["routineId"] = thread["routineKey"].clone();
            item["messages"] = Value::Array(messages);
            let request = json!({
                "agentId": input.agent_id, "thread": item, "files": extracted,
                "agentIds": input.agent_ids, "routineIds": input.routine_ids, "runIds": input.run_ids,
            });
            agents.import_transfer_history(request, input.reader_id).await.map_err(|error| plain(error.message))
        }
        .await;
        if one.is_err() {
            failed += 1;
        }
    }
    warn_of(warnings, "error.import.transferChatsSkipped", input.agent_name, failed);
    warn_of(warnings, "error.import.transferChatPartsSkipped", input.agent_name, damaged);
    warn_of(warnings, "error.import.transferMessagesSkipped", input.agent_name, removed);
    warn_of(warnings, "error.import.transferChatFilesSkipped", input.agent_name, skipped);
    Ok(())
}

pub async fn export_channel_messages(
    agents: &dyn AgentService,
    store: &dyn ChannelStorePort,
    (channel_id, name): (&str, &str),
    prefix: &str,
    keys: Keys<'_>,
    entries: &mut Vec<ZipEntry>,
    warnings: &mut Vec<String>,
) -> Outcome<(Vec<String>, Vec<Value>, u64)> {
    let stored = store.messages(channel_id, None).await.map_err(|error| plain(error.message))?;
    let mut messages = Vec::new();
    for mut entry in stored {
        if entry["author"]["kind"] == "agent" {
            let Some(key) = entry["author"]["id"].as_str().and_then(|id| key_of(keys, id)) else { continue };
            entry["author"]["id"] = json!(key);
        }
        let message = exported_message(&entry["message"], keys);
        entry["taskId"] = Value::Null;
        entry["message"] = message;
        messages.push(entry);
    }
    let (mut files, mut seen, mut bytes) = (Vec::new(), HashSet::new(), 0u64);
    let refs: Vec<&Value> = messages.iter().map(|entry| &entry["message"]).collect();
    let (added, missing) = add_message_files(agents, &refs, &format!("{prefix}files/"), &mut files, &mut seen, entries).await;
    bytes += added;
    warn_of(warnings, "error.import.transferChatFilesSkipped", name, missing);
    let mut parts = Vec::new();
    for chunk in messages.chunks(PART_MESSAGES) {
        let name = format!("{prefix}messages-{}.json", parts.len() + 1);
        let data = json_part(chunk);
        bytes += data.len() as u64;
        parts.push(name.clone());
        entries.push(bytes_entry(name, data));
    }
    Ok((parts, files, bytes))
}

/// `decodeChannelFiles(value, prefix)`.
pub fn decode_channel_files(value: &Value, prefix: &str) -> Vec<Value> {
    let folder = format!("{prefix}files/");
    value
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|item| index_file(item, |path| in_folder(path, &folder)))
        .collect()
}

/// `routineRunConversationEventItemType(status, routineId, runId)` and its parse.
fn parse_event_item_type(item_type: &str) -> Option<(String, String, String)> {
    let rest = item_type.strip_prefix(ROUTINE_RUN_EVENT_PREFIX)?;
    let parts: Vec<&str> = rest.split(':').collect();
    let [status, routine, run] = parts[..] else { return None };
    let identifier = |text: &str| !text.is_empty() && text.encode_utf16().count() <= IDENTIFIER_LIMIT;
    (ROUTINE_RUN_STATUSES.contains(&status) && identifier(routine) && identifier(run))
        .then(|| (status.to_owned(), routine.to_owned(), run.to_owned()))
}

/// `withRoutineCopies(message, routineIds, runIds)`: the routine of a message and of its run event as the copies.
pub fn with_routine_copies(
    message: Value,
    routine_ids: &Map<String, Value>,
    run_ids: &Map<String, Value>,
) -> Outcome<Value> {
    let mut message = message;
    let Some(object) = message.as_object_mut() else { return Ok(message) };
    let routine = object.shift_remove("routine").filter(|routine| !routine.is_null());
    let event = object.get("itemType").and_then(Value::as_str).and_then(parse_event_item_type);
    if let Some(mut routine) = routine {
        if let Some(copy) = routine["routineId"].as_str().and_then(|id| lookup(routine_ids, id)) {
            let run = routine["runId"].as_str().and_then(|id| lookup(run_ids, id)).map(str::to_owned);
            routine["routineId"] = json!(copy);
            if let Some(run) = run {
                routine["runId"] = json!(run);
            }
            object.insert("routine".into(), routine);
        }
    }
    if let Some((status, routine, run)) = event {
        if let Some(copy) = lookup(routine_ids, &routine) {
            let run = lookup(run_ids, &run).unwrap_or(&run).to_owned();
            let item_type = format!("{ROUTINE_RUN_EVENT_PREFIX}{status}:{copy}:{run}");
            if item_type.encode_utf16().count() > IDENTIFIER_LIMIT {
                return Err(plain("The routine run event item type is too long."));
            }
            object.insert("itemType".into(), json!(item_type));
        }
    }
    Ok(message)
}

/// `ImportChannelInput`.
pub struct ChannelMessagesImport<'a> {
    pub channel_id: &'a str,
    pub channel_name: &'a str,
    pub parts: &'a [String],
    pub files: Vec<Value>,
    pub prefix: &'a str,
    pub agent_ids: &'a Map<String, Value>,
    pub routine_ids: &'a Map<String, Value>,
    pub run_ids: &'a Map<String, Value>,
    pub exporter: Option<&'a str>,
    pub actor: &'a Value,
    pub file_owner: Option<&'a str>,
    pub scratch: &'a Path,
}

/// `withMessageFiles(message, copies)`.
fn with_message_files(message: &Value, copies: &Map<String, Value>) -> Value {
    if copies.is_empty() {
        return message.clone();
    }
    let swap = |file: &Value| file["id"].as_str().and_then(|id| copies.get(id)).cloned().unwrap_or_else(|| file.clone());
    let mut copy = message.clone();
    if let Some(list) = copy.get_mut("attachments").and_then(Value::as_array_mut) {
        *list = list.iter().map(swap).collect();
    }
    if let Some(voice) = copy.get("voiceRecording").filter(|voice| !voice.is_null() && voice.as_bool() != Some(false)).map(swap) {
        copy["voiceRecording"] = voice;
    }
    copy
}

pub async fn import_channel_messages(
    archive: &Archive,
    store: &dyn ChannelStorePort,
    input: ChannelMessagesImport<'_>,
    warnings: &mut Vec<String>,
) -> Outcome<()> {
    let directory = input.scratch.join(uuid::Uuid::new_v4().to_string());
    make_private_directory(&directory).map_err(|error| io_failure(&error))?;
    let result = import_channel_parts(archive, store, &input, &directory, warnings).await;
    let _ = std::fs::remove_dir_all(&directory);
    result
}

async fn import_channel_parts(
    archive: &Archive,
    store: &dyn ChannelStorePort,
    input: &ChannelMessagesImport<'_>,
    directory: &Path,
    warnings: &mut Vec<String>,
) -> Outcome<()> {
    let own: Vec<Value> = input.files.iter().filter(|file| file["path"].as_str().is_some_and(|path| path.starts_with(input.prefix))).cloned().collect();
    let (files, skipped) = extract_message_files(archive, own, directory).await;
    let (mut damaged, mut removed) = (0usize, 0usize);
    let mut threads: Map<String, Value> = Map::new();
    let mut ids: Map<String, Value> = Map::new();
    for part in input.parts {
        if !part.starts_with(input.prefix) || part.contains("..") {
            continue;
        }
        let read = read_entries(archive, [part.as_str()], PART_MAX_BYTES)?;
        let valid = codebot_agent_host::channels::contract::is_channel_message;
        let Some((entries, unread)) = decode_part(read.get(part.as_str()), valid) else {
            damaged += 1;
            continue;
        };
        removed += unread;
        let mut batch: Vec<Value> = Vec::new();
        for entry in entries {
            let mut author = entry["author"].clone();
            if author["kind"] == "agent" {
                let Some(agent_id) = author["id"].as_str().and_then(|key| lookup(input.agent_ids, key)) else { continue };
                author["id"] = json!(agent_id);
            } else if author["kind"] == "member" && input.exporter.is_some() && author["id"].as_str() == input.exporter {
                author = json!({ "kind": "member", "id": input.actor["id"], "name": input.actor["name"] });
            }
            let id = uuid::Uuid::new_v4().to_string();
            ids.insert(entry["id"].as_str().unwrap_or_default().to_owned(), json!(id));
            let mut message = entry["message"].clone();
            if let Some(object) = message.as_object_mut() {
                for name in ["delivery", "reaction", "reactions", "exchange"] {
                    object.shift_remove(name);
                }
            }
            let sender = message["senderAgentId"].as_str().and_then(|key| lookup(input.agent_ids, key)).map(str::to_owned);
            let reply = message["replyToMessageId"].as_str().and_then(|old| lookup(&ids, old)).map(str::to_owned);
            let mut rest = with_routine_copies(message, input.routine_ids, input.run_ids)?;
            if let Some(object) = rest.as_object_mut() {
                object.shift_remove("senderAgentId");
                object.shift_remove("replyToMessageId");
                object.insert("id".into(), json!(id));
                if let Some(status) = object.get("status").cloned() {
                    object.insert("status".into(), if status == "streaming" { json!("interrupted") } else { status });
                }
                if let Some(sender) = sender {
                    object.insert("senderAgentId".into(), json!(sender));
                }
                if let Some(reply) = reply {
                    object.insert("replyToMessageId".into(), json!(reply));
                }
            }
            batch.push(json!({
                "id": id, "channelId": input.channel_id, "sequence": 0, "author": author, "taskId": null,
                "superseded": entry["superseded"], "message": rest,
            }));
        }
        if batch.is_empty() {
            continue;
        }
        let mut staged: Vec<String> = Vec::new();
        let written: Outcome<()> = async {
            let mut copies = Map::new();
            for entry in &batch {
                let owner = if entry["author"]["kind"] == "agent" { entry["author"]["id"].as_str() } else { input.file_owner };
                let Some(owner) = owner else { continue };
                for attachment in message_files(&entry["message"]) {
                    let Some(attachment_id) = attachment["id"].as_str() else { continue };
                    let Some(file) = files.get(attachment_id) else { continue };
                    if copies.contains_key(attachment_id) {
                        continue;
                    }
                    let thread = match threads.get(owner).and_then(Value::as_str) {
                        Some(known) => known.to_owned(),
                        None => {
                            let found = store.context_thread(input.channel_id, owner).await.map_err(|error| plain(error.message))?;
                            threads.insert(owner.to_owned(), json!(found));
                            found
                        }
                    };
                    let mut request = file.clone();
                    request["sourcePath"] = file["path"].clone();
                    request["ownerAgentId"] = json!(owner);
                    request["ownerThreadId"] = json!(thread);
                    let copy = store.stage_generated_copy(request).await.map_err(|error| plain(error.message))?;
                    staged.push(copy["id"].as_str().unwrap_or_default().to_owned());
                    copies.insert(attachment_id.to_owned(), copy);
                }
            }
            let messages: Vec<Value> = batch
                .iter()
                .map(|entry| {
                    let mut written = entry.clone();
                    written["message"] = with_message_files(&entry["message"], &copies);
                    written
                })
                .collect();
            store.persist_messages(input.channel_id, &staged, messages).await.map_err(|error| plain(error.message))
        }
        .await;
        if let Err(error) = written {
            store.discard_staged(&staged).await;
            return Err(error);
        }
    }
    warn_of(warnings, "error.import.transferChatPartsSkipped", input.channel_name, damaged);
    warn_of(warnings, "error.import.transferMessagesSkipped", input.channel_name, removed);
    warn_of(warnings, "error.import.transferChatFilesSkipped", input.channel_name, skipped);
    Ok(())
}
