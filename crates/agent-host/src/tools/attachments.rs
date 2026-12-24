//! `codebot.attach_files_to_response`: `AttachmentGateway.attachFiles` of `src/backend/agent/attachment-gateway.ts`.
//! The files of the agent's workspace, its folders or the shared folder are copied into generated attachments and shown
//! in the chat as one assistant message of the turn. A call that runs again (same thread, turn and call id) answers
//! with the message it made before. A file that the turn already showed is not copied again (`alreadyShown`).
use super::env::Res;
use super::host_env::HostEnv;
use crate::host::AgentHost;
use crate::mailbox::Io;
use crate::mailbox::files::GeneratedSource;
use codebot_runtime::conversation_runtime::Target;
use codebot_runtime::tools::{ToolError, tool_result};
use serde_json::{Map, Value, json};
use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::Arc;

/// `responseAttachmentMessageId(threadId, turnId, callId)`.
pub fn response_attachment_message_id(thread_id: &str, turn_id: &str, call_id: &str) -> String {
    use sha2::{Digest, Sha256};
    let digest: String =
        Sha256::digest(format!("{thread_id}\0{turn_id}\0{call_id}").as_bytes()).iter().map(|b| format!("{b:02x}")).collect();
    format!("agent-attachments:{}", &digest[..32])
}

fn text<'a>(value: &'a Value, key: &str) -> &'a str {
    value.get(key).and_then(Value::as_str).unwrap_or_default()
}

fn realpath(path: &str) -> std::io::Result<String> {
    codebot_bridge::paths::real_path(path).map(|resolved| resolved.display().to_string())
}

/// `sourceFailureReason(error)`.
fn reason(error: &std::io::Error, call: &str) -> String {
    let code = match error.kind() {
        std::io::ErrorKind::NotFound => "ENOENT",
        std::io::ErrorKind::PermissionDenied => "EACCES",
        _ => return error.to_string().trim_end_matches('.').to_string(),
    };
    format!("{code} from {call}")
}

/// `lostBackslashes(path)`.
fn lost_backslashes(path: &str) -> bool {
    let bytes = path.as_bytes();
    let drive = bytes.len() >= 2
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && !matches!(bytes.get(2), Some(b'\\' | b'/'));
    drive || path.chars().any(|character| (character as u32) < 0x20)
}

/// The folders that an agent may attach from: its workspace, the shared folder and its other folders (real paths).
struct Roots {
    workspace: String,
    shared: String,
    folders: Vec<String>,
}

/// Opens a file for reading without following a final symbolic link (`O_NOFOLLOW`; on Windows the reparse point itself).
fn open_no_follow(path: &str) -> std::io::Result<std::fs::File> {
    let mut options = std::fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::custom_flags(&mut options, libc::O_NOFOLLOW);
    // FILE_FLAG_OPEN_REPARSE_POINT: a link swapped in opens as the link, which `same_file` then refuses.
    #[cfg(windows)]
    std::os::windows::fs::OpenOptionsExt::custom_flags(&mut options, 0x0020_0000);
    options.open(path)
}

/// True when the opened file is the one that was checked: same device and inode on Unix. Windows has no stable file id
/// in std: the opened file must not be a reparse point and must have the same size and change time.
fn same_file(opened: &std::fs::Metadata, checked: &std::fs::Metadata) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        opened.dev() == checked.dev() && opened.ino() == checked.ino()
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
        opened.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT == 0
            && opened.len() == checked.len()
            && opened.modified().ok() == checked.modified().ok()
    }
    #[cfg(not(any(unix, windows)))]
    {
        opened.len() == checked.len()
    }
}

fn has_other_names(file: &std::fs::File) -> bool {
    #[cfg(unix)]
    return file.metadata().is_ok_and(|metadata| std::os::unix::fs::MetadataExt::nlink(&metadata) > 1);
    #[cfg(not(unix))]
    {
        let _ = file;
        false
    }
}

/// `#openSourceEffect(agentId, inputPath, WORKSPACE_OR_SHARED)`.
/// `any_readable` is the `allowAnyReadablePath` scope of a browser upload: a symbolic link and a path outside the
/// agent's folders are fine, and the file must still be a regular file.
fn open_source(
    host: &AgentHost,
    agent: &Value,
    shared_root: &str,
    roots: &Roots,
    input: &str,
    any_readable: bool,
) -> Result<GeneratedSource, String> {
    let agent_id = text(agent, "id");
    let workspace_path = text(agent, "workspacePath");
    let value = input.trim();
    let normalized = value.replace('\\', "/");
    let shared_reference =
        ["~/CodeBot/Shared/", "CodeBot/Shared/", "Shared/"].iter().any(|prefix| normalized.starts_with(prefix));
    let home = host.home().display().to_string();
    let working = crate::engine_routes::workspace::agent_working_directory(host, agent);
    let working = working.as_str().unwrap_or(workspace_path).to_string();
    let candidates: Vec<String> = if Path::new(value).is_absolute() {
        let mut list = vec![value.to_string()];
        list.extend(crate::workspace_files::rebase_legacy_workspace_path(workspace_path, agent_id, value));
        list
    } else if shared_reference {
        vec![crate::workspace_files::shared_path_from_input(shared_root, value)]
    } else {
        let mut list = vec![crate::workspace_files::workspace_path_from_input(workspace_path, agent_id, value, &working, &home)];
        let plain = crate::workspace_files::workspace_path_from_input(workspace_path, agent_id, value, workspace_path, &home);
        if !list.contains(&plain) {
            list.push(plain);
        }
        list.push(crate::workspace_files::shared_path_from_input(shared_root, value));
        list
    };
    let mut reasons: Vec<String> = Vec::new();
    for candidate in candidates {
        match std::fs::symlink_metadata(&candidate) {
            Ok(metadata) if metadata.file_type().is_symlink() && !any_readable => {
                reasons.push("the path is a symbolic link".to_string());
                continue;
            }
            Ok(_) => {}
            Err(error) => {
                reasons.push(reason(&error, "lstat"));
                continue;
            }
        }
        let resolved = match realpath(&candidate) {
            Ok(resolved) => resolved,
            Err(error) => {
                reasons.push(reason(&error, "realpath"));
                continue;
            }
        };
        let inside = std::iter::once(&roots.workspace)
            .chain(std::iter::once(&roots.shared))
            .chain(roots.folders.iter())
            .any(|root| crate::workspace_files::is_within(root, &resolved));
        if !inside && !any_readable {
            reasons.push("the file is outside these folders".to_string());
            continue;
        }
        let authorized = match std::fs::symlink_metadata(&resolved) {
            Ok(metadata) => metadata,
            Err(error) => {
                reasons.push(reason(&error, "lstat"));
                continue;
            }
        };
        if authorized.file_type().is_symlink() || !authorized.is_file() {
            reasons.push("the path is not a regular file".to_string());
            continue;
        }
        let file = match open_no_follow(&resolved) {
            Ok(file) => file,
            Err(error) => {
                reasons.push(reason(&error, "open"));
                continue;
            }
        };
        let opened = match file.metadata() {
            Ok(metadata) => metadata,
            Err(error) => {
                reasons.push(reason(&error, "fstat"));
                continue;
            }
        };
        if !opened.is_file() || !same_file(&opened, &authorized) {
            return Err("The attachment changed while it was being opened.".to_string());
        }
        return Ok(GeneratedSource { path: resolved, file });
    }
    if lost_backslashes(value) {
        reasons.insert(0, "the path lost its backslashes; write it with forward slashes, such as C:/Users/…".to_string());
    }
    let mut unique: Vec<String> = Vec::new();
    for reason in reasons {
        if !unique.contains(&reason) {
            unique.push(reason);
        }
    }
    Err(format!(
        "Attachment files must exist inside this agent's workspace or the CodeBot shared directory. Reason: {}.",
        unique.join("; ")
    ))
}

/// The agent, the shared folder and the folders it may attach from.
fn roots_of(host: &Arc<AgentHost>, agent_id: &str) -> Result<(Value, String, Roots), String> {
    let store = host.store().map_err(|error| error.message)?;
    let agent = Value::Object(store.existing(agent_id).map_err(|error| error.message)?);
    let shared_root = store.shared_root().display().to_string();
    let workspace = realpath(text(&agent, "workspacePath")).map_err(|error| reason(&error, "realpath"))?;
    let hides_files = super::limits::of(host, agent_id)?.is_some_and(|limits| limits.hides_files());
    let shared = if host.member_of_agent(agent_id).is_some() {
        workspace.clone()
    } else if hides_files {
        // The agent of a locked project has no shared folder, only the files that somebody sent.
        realpath(&store.shared_root().join("Transfers").display().to_string()).unwrap_or_else(|_| workspace.clone())
    } else {
        realpath(&shared_root).map_err(|error| reason(&error, "realpath"))?
    };
    let folders = crate::engine_routes::workspace::effective_agent_folders(host, &agent)
        .iter()
        .filter_map(Value::as_str)
        .filter_map(|folder| realpath(folder).ok())
        .collect();
    Ok((agent, shared_root, Roots { workspace, shared, folders }))
}

/// `#openSources(agentId, paths, WORKSPACE_OR_SHARED)`.
pub(super) fn open_sources(host: &Arc<AgentHost>, agent_id: &str, paths: &[String]) -> Result<Vec<GeneratedSource>, String> {
    open_sources_in(host, agent_id, paths, false)
}

/// `#openSources(agentId, paths, scope)`; `any_readable` is the scope of a browser upload.
pub(super) fn open_sources_in(
    host: &Arc<AgentHost>,
    agent_id: &str,
    paths: &[String],
    any_readable: bool,
) -> Result<Vec<GeneratedSource>, String> {
    let (agent, shared_root, roots) = roots_of(host, agent_id)?;
    let of_member = host.member_of_agent(agent_id).is_some();
    let any_readable = any_readable && !of_member;
    let mut sources = Vec::new();
    for path in paths {
        let source = open_source(host, &agent, &shared_root, &roots, path, any_readable)?;
        if any_readable {
            super::limits::readable(host, agent_id, &source.path)?;
        }
        if of_member && has_other_names(&source.file) {
            return Err("The file has more than one name (a hard link). Make a copy of it first.".to_string());
        }
        sources.push(source);
    }
    let unique: HashSet<&str> = sources.iter().map(|source| source.path.as_str()).collect();
    if unique.len() != sources.len() {
        return Err("Duplicate attachment paths are not allowed.".to_string());
    }
    Ok(sources)
}

/// The files that an agent sends to another agent or to a group chat, as the app may open them. The app has no limits,
/// so an agent of a locked project sends copies of the files that it may read. The files of a member's agent are such
/// copies already (`member_tools::check`).
pub(super) async fn sent_files(host: &Arc<AgentHost>, agent_id: &str, paths: Vec<String>) -> Result<Vec<String>, String> {
    if paths.is_empty() || host.member_of_agent(agent_id).is_some() {
        return Ok(paths);
    }
    let (host, agent_id) = (Arc::clone(host), agent_id.to_string());
    tokio::task::spawn_blocking(move || {
        let locked = super::limits::of(&host, &agent_id)?.is_some_and(|limits| limits.hides_files());
        if !locked && paths.iter().all(|path| Path::new(path).is_absolute()) {
            return Ok(paths);
        }
        let sources = open_sources_in(&host, &agent_id, &paths, true)?;
        if locked {
            return super::member_tools::stage(&host, sources);
        }
        Ok(sources.into_iter().map(|source| source.path).collect())
    })
    .await
    .map_err(|error| error.to_string())?
}

/// `#withoutTurnCopies(snapshot, turnId, staged)`: the new attachments and the ones the turn showed already.
async fn without_turn_copies(host: &Arc<AgentHost>, snapshot: &Value, turn_id: &str, staged: Vec<Value>) -> (Vec<Value>, Vec<Value>) {
    let mailbox = host.mailbox();
    let mut shown_by_digest: HashMap<String, Value> = HashMap::new();
    for message in snapshot.get("messages").and_then(Value::as_array).into_iter().flatten() {
        if text(message, "turnId") != turn_id {
            continue;
        }
        for attachment in message.get("attachments").and_then(Value::as_array).into_iter().flatten() {
            if let Some(digest) = mailbox.with(|store| store.attachment_sha256(text(attachment, "id"))) {
                shown_by_digest.entry(digest).or_insert_with(|| attachment.clone());
            }
        }
    }
    let mut attachments = Vec::new();
    let mut shown = Vec::new();
    let mut copies = Vec::new();
    for attachment in staged {
        let digest = mailbox.with(|store| store.attachment_sha256(text(&attachment, "id")));
        match digest.and_then(|digest| shown_by_digest.get(&digest).cloned()) {
            Some(original) => {
                shown.push(original);
                copies.push(text(&attachment, "id").to_string());
            }
            None => attachments.push(attachment),
        }
    }
    if !copies.is_empty() {
        let _ = mailbox.discard_staged_generated_attachments(&copies, Io::Spawn).await;
    }
    (attachments, shown)
}

fn id_and_name(attachment: &Value) -> Value {
    json!({ "id": attachment.get("id"), "name": attachment.get("name") })
}

/// The files of the message `message_id` when the chat has it already.
fn attached_before(snapshot: &Value, message_id: &str) -> Option<Vec<Value>> {
    let messages = snapshot.get("messages").and_then(Value::as_array)?;
    let message = messages.iter().find(|message| text(message, "id") == message_id)?;
    Some(message.get("attachments").and_then(Value::as_array).cloned().unwrap_or_default())
}

/// `#attachedResult(...)`.
async fn attached_result(
    env: &HostEnv,
    agent_id: &str,
    message_id: Option<&str>,
    attachments: &[Value],
    already_shown: &[Value],
    folder: Option<&str>,
) -> Value {
    let mut out = Map::new();
    out.insert("status".into(), json!("attached"));
    if let Some(message_id) = message_id {
        out.insert("messageId".into(), json!(message_id));
    }
    out.insert("attachments".into(), Value::Array(attachments.iter().map(id_and_name).collect()));
    if !already_shown.is_empty() {
        out.insert("alreadyShown".into(), Value::Array(already_shown.to_vec()));
    }
    if let Some(folder) = folder {
        let ids: Vec<String> =
            attachments.iter().chain(already_shown.iter()).map(|attachment| text(attachment, "id").to_string()).collect();
        out.insert("folder".into(), super::library::place_in_folder(env, agent_id, folder, &ids).await);
    }
    tool_result(&Value::Object(out))
}

/// `AttachmentGateway.attachFiles(senderAgentId, params, paths, messageId, folder)`.
pub async fn attach_files(env: &HostEnv, agent_id: &str, params: &Value, paths: &[String], folder: Option<&str>) -> Res<Value> {
    let host = env.host();
    let thread_id = text(params, "threadId");
    let turn_id = text(params, "turnId");
    let message_id = response_attachment_message_id(thread_id, turn_id, text(params, "callId"));
    let public = host.conversation().with(host, |runtime| runtime.public_thread_id(agent_id, thread_id)).map_err(ToolError::Failed)?;
    if let Some(attachments) = attached_before(&env.sender_snapshot(agent_id, &public)?, &message_id) {
        return Ok(attached_result(env, agent_id, Some(&message_id), &attachments, &[], folder).await);
    }

    let opener = Arc::clone(host);
    let owned_agent = agent_id.to_string();
    let owned_paths = paths.to_vec();
    let sources = tokio::task::spawn_blocking(move || open_sources(&opener, &owned_agent, &owned_paths))
        .await
        .map_err(|error| ToolError::Failed(error.to_string()))?
        .map_err(ToolError::Failed)?;
    let staged = host
        .mailbox()
        .stage_generated_attachments(sources, Some(agent_id.to_string()), Some(Some(public.clone())), Io::Spawn)
        .await
        .map_err(|error| ToolError::Failed(error.message))?;
    let current = env.sender_snapshot(agent_id, &public)?;
    let (attachments, shown) = without_turn_copies(host, &current, turn_id, staged).await;
    let already_shown: Vec<Value> = shown.iter().map(id_and_name).collect();
    if attachments.is_empty() {
        return Ok(attached_result(env, agent_id, None, &[], &already_shown, folder).await);
    }
    let ids: Vec<String> = attachments.iter().map(|attachment| text(attachment, "id").to_string()).collect();
    let mut changed = env.sender_snapshot(agent_id, &public)?;
    if let Some(attachments) = attached_before(&changed, &message_id) {
        let _ = host.mailbox().discard_staged_generated_attachments(&ids, Io::Spawn).await;
        return Ok(attached_result(env, agent_id, Some(&message_id), &attachments, &[], folder).await);
    }
    let message = json!({
        "id": message_id,
        "turnId": turn_id,
        "author": "assistant",
        "source": "assistant",
        "text": "",
        "createdAt": codebot_db::schema::now_iso(),
        "status": "completed",
        "itemType": "agent_attachment",
        "attachments": attachments,
    });
    let mut messages: Vec<Value> = changed.get("messages").and_then(Value::as_array).cloned().unwrap_or_default();
    messages.push(message);
    changed["messages"] = Value::Array(codebot_runtime::conversation_order::sort_conversation_messages(&messages));
    let detail = json!({ "turnId": turn_id, "messageId": message_id, "attachmentCount": ids.len() });
    let persisted = host.mailbox().with(|store| {
        store.persist_generated_attachments_with_conversation(&changed, "response.attachments-added", &detail, &ids)
    });
    let saved = match persisted {
        Ok(saved) => saved,
        Err(error) => {
            let _ = host.mailbox().discard_staged_generated_attachments(&ids, Io::Spawn).await;
            return Err(ToolError::Failed(error.message));
        }
    };
    if let Err(error) = env.emit_snapshot(&saved) {
        env.host().emit_error(
            "conversation_publication_failed",
            &crate::host::ReportedError::error(error.message(), None),
            Some(agent_id),
            None,
            None,
        );
    }
    Ok(attached_result(env, agent_id, Some(&message_id), &attachments, &already_shown, folder).await)
}

/// `ANSWER_FILE_BYTES`: a file named in an answer is attached only up to this size.
const ANSWER_FILE_BYTES: u64 = 25 * 1024 * 1024;
/// `MAX_ANSWER_FILES` (`INPUT_LIMITS.attachments`).
const MAX_ANSWER_FILES: usize = 10;

/// `basename(path)` of node:path (POSIX): the last part, trailing slashes ignored.
fn basename(path: &str) -> &str {
    path.trim_end_matches('/').rsplit('/').next().unwrap_or_default()
}

fn turn_of(message: &Value) -> Option<&str> {
    message.get("turnId").and_then(Value::as_str)
}

/// The sources of the answer's files (the loop of `attachAnswerFiles`): a file that cannot be opened, is too big or is
/// named twice is left out, as is a file whose name the turn attached already.
fn open_answer_sources(host: &Arc<AgentHost>, agent_id: &str, paths: &[String], attached: &HashSet<String>) -> Vec<GeneratedSource> {
    let Ok((agent, shared_root, roots)) = roots_of(host, agent_id) else { return Vec::new() };
    let mut sources: Vec<GeneratedSource> = Vec::new();
    for path in paths {
        if sources.len() == MAX_ANSWER_FILES {
            break;
        }
        if attached.contains(basename(path)) {
            continue;
        }
        let Ok(source) = open_source(host, &agent, &shared_root, &roots, path, false) else { continue };
        let fits = source.file.metadata().is_ok_and(|metadata| metadata.len() <= ANSWER_FILE_BYTES);
        if fits && !sources.iter().any(|kept| kept.path == source.path) {
            sources.push(source);
        }
    }
    sources
}

fn messages_mut(snapshot: &mut Value) -> Option<&mut Vec<Value>> {
    snapshot.get_mut("messages").and_then(Value::as_array_mut)
}

/// `AttachmentGateway.attachAnswerFiles(agentId, snapshot, answer, paths)` (the `hooks.attachAnswerFiles` port of the
/// turn engine): the files that the final answer names (in the workspace, the agent's folders or the shared folder)
/// become generated attachments of the answer message `answer_id` of the live snapshot at `target`.
pub async fn attach_answer_files(
    host: &Arc<AgentHost>,
    agent_id: &str,
    target: &Target,
    answer_id: &str,
    paths: Vec<String>,
) -> Result<(), String> {
    let live = |host: &Arc<AgentHost>| -> Result<Option<Value>, String> {
        host.conversation().with(host, |runtime| runtime.edit_snapshot(target, |live| live.clone()))
    };
    let Some(snapshot) = live(host)? else { return Ok(()) };
    let messages: Vec<Value> = snapshot.get("messages").and_then(Value::as_array).cloned().unwrap_or_default();
    let Some(answer) = messages.iter().find(|message| text(message, "id") == answer_id) else { return Ok(()) };
    let turn_id = turn_of(answer).map(str::to_string);
    let attached: HashSet<String> = messages
        .iter()
        .filter(|message| turn_of(message) == turn_id.as_deref())
        .flat_map(|message| message.get("attachments").and_then(Value::as_array).cloned().unwrap_or_default())
        .map(|attachment| text(&attachment, "name").to_string())
        .collect();
    let opener = Arc::clone(host);
    let owner = agent_id.to_string();
    let sources = tokio::task::spawn_blocking(move || open_answer_sources(&opener, &owner, &paths, &attached))
        .await
        .map_err(|error| error.to_string())?;
    if sources.is_empty() {
        return Ok(());
    }
    let thread_id = snapshot.get("threadId").and_then(Value::as_str).map(str::to_string);
    let staged = host
        .mailbox()
        .stage_generated_attachments(sources, Some(agent_id.to_string()), Some(thread_id), Io::Spawn)
        .await
        .map_err(|error| error.message)?;
    let current = live(host)?.unwrap_or_else(|| snapshot.clone());
    let attachments = match turn_id.as_deref() {
        Some(turn) => without_turn_copies(host, &current, turn, staged).await.0,
        None => staged,
    };
    if attachments.is_empty() {
        return Ok(());
    }
    let ids: Vec<String> = attachments.iter().map(|attachment| text(attachment, "id").to_string()).collect();
    // The live snapshot as it is now (other work may have changed it while the files were copied).
    let add = |snapshot: &mut Value| -> bool {
        let Some(message) = messages_mut(snapshot).and_then(|list| list.iter_mut().find(|m| text(m, "id") == answer_id)) else {
            return false;
        };
        let mut list: Vec<Value> = message.get("attachments").and_then(Value::as_array).cloned().unwrap_or_default();
        list.extend(attachments.iter().cloned());
        message["attachments"] = Value::Array(list);
        true
    };
    let mut changed = match live(host)? {
        Some(current) => current,
        None => snapshot,
    };
    if !add(&mut changed) {
        let _ = host.mailbox().discard_staged_generated_attachments(&ids, Io::Spawn).await;
        return Ok(());
    }
    let detail = json!({ "turnId": turn_id, "messageId": answer_id, "attachmentCount": ids.len() });
    let persisted = host.mailbox().with(|store| {
        store.persist_generated_attachments_with_conversation(&changed, "response.path-attachments-added", &detail, &ids)
    });
    let saved = match persisted {
        Ok(saved) => saved,
        Err(error) => {
            let _ = host.mailbox().discard_staged_generated_attachments(&ids, Io::Spawn).await;
            return Err(error.message);
        }
    };
    let revision = saved.get("revision").cloned().unwrap_or(Value::Null);
    host.conversation().with(host, |runtime| {
        runtime.edit_snapshot(target, |live| {
            add(live);
            live["revision"] = revision;
        })
    })?;
    Ok(())
}

/// The `hooks.attachAnswerFiles` port of the turn engine (`attachments.attachAnswerFiles` of agent-service.ts).
pub fn register_ports(host: &Arc<AgentHost>, scope: &'static str) {
    use crate::ports::Answer;
    let weak = Arc::downgrade(host);
    host.ports().answer_async(scope, "hooks.attachAnswerFiles", move |request| {
        let Some(host) = weak.upgrade() else { return Answer::Now(Err("The agent service has stopped.".into())) };
        let agent_id = match request.str_arg(0) {
            Ok(agent_id) => agent_id.to_string(),
            Err(error) => return Answer::Now(Err(error)),
        };
        let target = match request.live_target(1).cloned() {
            Some(target) => target,
            None => {
                let thread_id = request.arg(1).get("threadId").and_then(Value::as_str).map(str::to_string);
                match request.live_snapshot(&agent_id, thread_id.as_deref()) {
                    Ok(Some((target, _))) => target,
                    Ok(None) => return Answer::Now(Ok(Value::Null)),
                    Err(error) => return Answer::Now(Err(error)),
                }
            }
        };
        let answer_id = text(request.arg(2), "id").to_string();
        let paths: Vec<String> =
            request.arg(3).as_array().into_iter().flatten().filter_map(Value::as_str).map(str::to_string).collect();
        Answer::Later(Box::pin(async move {
            attach_answer_files(&host, &agent_id, &target, &answer_id, paths).await.map(|()| Value::Null)
        }))
    });
}
