//! `codebot.attach_files_to_response`: `AttachmentGateway.attachFiles` of `src/backend/agent/attachment-gateway.ts`.
//! The files of the agent's workspace, its folders or the shared folder are copied into generated attachments and shown
//! in the chat as one assistant message of the turn. A call that runs again (same thread, turn and call id) answers
//! with the message it made before. A file that the turn already showed is not copied again (`alreadyShown`).
use super::env::Res;
use super::host_env::HostEnv;
use crate::host::AgentHost;
use crate::mailbox::Io;
use crate::mailbox::files::GeneratedSource;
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
    std::fs::canonicalize(path).map(|resolved| resolved.display().to_string())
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

/// `#openSourceEffect(agentId, inputPath, WORKSPACE_OR_SHARED)`.
fn open_source(host: &AgentHost, agent: &Value, shared_root: &str, roots: &Roots, input: &str) -> Result<GeneratedSource, String> {
    use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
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
            Ok(metadata) if metadata.file_type().is_symlink() => {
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
        if !inside {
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
        let file = match std::fs::OpenOptions::new().read(true).custom_flags(libc::O_NOFOLLOW).open(&resolved) {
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
        if !opened.is_file() || opened.dev() != authorized.dev() || opened.ino() != authorized.ino() {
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

/// `#openSources(agentId, paths, WORKSPACE_OR_SHARED)`.
fn open_sources(host: &Arc<AgentHost>, agent_id: &str, paths: &[String]) -> Result<Vec<GeneratedSource>, String> {
    let store = host.store().map_err(|error| error.message)?;
    let agent = Value::Object(store.existing(agent_id).map_err(|error| error.message)?);
    let shared_root = store.shared_root().display().to_string();
    let workspace = realpath(text(&agent, "workspacePath")).map_err(|error| reason(&error, "realpath"))?;
    let shared = realpath(&shared_root).map_err(|error| reason(&error, "realpath"))?;
    let folders = crate::engine_routes::workspace::effective_agent_folders(host, &agent)
        .iter()
        .filter_map(Value::as_str)
        .filter_map(|folder| realpath(folder).ok())
        .collect();
    let roots = Roots { workspace, shared, folders };
    let mut sources = Vec::new();
    for path in paths {
        sources.push(open_source(host, &agent, &shared_root, &roots, path)?);
    }
    let unique: HashSet<&str> = sources.iter().map(|source| source.path.as_str()).collect();
    if unique.len() != sources.len() {
        return Err("Duplicate attachment paths are not allowed.".to_string());
    }
    Ok(sources)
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
    let snapshot = env.sender_snapshot(agent_id, &public)?;
    if let Some(existing) = snapshot
        .get("messages")
        .and_then(Value::as_array)
        .and_then(|messages| messages.iter().find(|message| text(message, "id") == message_id))
    {
        let attachments: Vec<Value> = existing.get("attachments").and_then(Value::as_array).cloned().unwrap_or_default();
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
    let (attachments, shown) = without_turn_copies(host, &snapshot, turn_id, staged).await;
    let already_shown: Vec<Value> = shown.iter().map(id_and_name).collect();
    if attachments.is_empty() {
        return Ok(attached_result(env, agent_id, None, &[], &already_shown, folder).await);
    }
    let ids: Vec<String> = attachments.iter().map(|attachment| text(attachment, "id").to_string()).collect();
    let mut changed = snapshot.clone();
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
