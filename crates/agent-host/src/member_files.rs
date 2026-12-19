use crate::host::AgentHost;
use crate::providers::confinement::make_private_folder;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};

const ATTACHMENTS_FOLDER: &str = "member-agent-attachments";
const TEMPORARY_FOLDER: &str = "member-agent-tmp";

fn is_folder_name(text: &str) -> bool {
    !text.is_empty() && text.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
}

fn own_folder(host: &AgentHost, kind: &str, agent_id: &str) -> Option<PathBuf> {
    is_folder_name(agent_id).then(|| host.user_data().join(kind).join(agent_id))
}

pub fn temporary_folder(host: &AgentHost, agent_id: &str) -> String {
    let folder = own_folder(host, TEMPORARY_FOLDER, agent_id).unwrap_or_else(|| host.user_data().join(TEMPORARY_FOLDER).join("unknown"));
    make_private_folder(&folder);
    folder.display().to_string()
}

pub fn readable_folders(host: &AgentHost, agent_id: &str) -> Vec<String> {
    let Some(attachments) = own_folder(host, ATTACHMENTS_FOLDER, agent_id) else { return Vec::new() };
    make_private_folder(&attachments);
    let keys = host.user_data().join("agent-api-keys");
    [attachments, keys.join(agent_id)].iter().map(|path| path.display().to_string()).collect()
}

pub fn remove(host: &AgentHost, agent_id: &str) {
    for kind in [ATTACHMENTS_FOLDER, TEMPORARY_FOLDER] {
        let Some(folder) = own_folder(host, kind, agent_id) else { continue };
        if let Err(error) = std::fs::remove_dir_all(&folder)
            && error.kind() != std::io::ErrorKind::NotFound
        {
            tracing::warn!(%error, "The private files of a deleted agent were not removed.");
        }
    }
}

fn own_copy(folder: &Path, attachment: &Value) -> Option<String> {
    let source = std::fs::canonicalize(attachment.get("path")?.as_str()?).ok()?;
    let transfer = source.parent()?.file_name()?.to_str().filter(|name| is_folder_name(name))?;
    let target = folder.join(transfer).join(source.file_name()?);
    if !target.exists() {
        make_private_folder(target.parent()?);
        std::fs::copy(&source, &target)
            .inspect_err(|error| tracing::warn!(%error, "A file for the agent of a member was not copied."))
            .ok()?;
    }
    Some(target.display().to_string())
}

pub fn with_own_attachments(host: &AgentHost, context: &Value) -> Value {
    let agent_id = context.pointer("/delivery/recipientAgentId").and_then(Value::as_str).unwrap_or_default();
    let mut context = context.clone();
    if host.member_of_agent(agent_id).is_none() {
        return context;
    }
    let Some(folder) = own_folder(host, ATTACHMENTS_FOLDER, agent_id) else { return context };
    for attachment in context.get_mut("managedAttachments").and_then(Value::as_array_mut).into_iter().flatten() {
        if let Some(path) = own_copy(&folder, attachment) {
            attachment["path"] = json!(path);
        }
    }
    context
}
