//! `AttachmentFiles` (`src/backend/attachment-files.ts`): the files of the mailbox. Drafts are in
//! `<userData>/attachment-drafts/<id>/<name>`; the files of a sent message in `<shared>/Transfers/<transferId>/` with a
//! `.codebot-transfer.json` manifest (copied to `.tmp-<transferId>` first, then renamed); generated files in
//! `<shared>/Transfers/generated/<id>/`.
//!
//! Every function blocks: the store calls them from a blocking thread, or inline in a port call. A failure is the
//! error that TypeScript throws: Node's text of a failed file call (`ENOENT: no such file or directory, stat '<path>'`)
//! or the app text.
use super::names::{
    attachment_metadata, attachment_record, is_supported_attachment_name, node_basename, safe_archive_segment,
    sanitize_name, unique_name,
};
use crate::error::AgentError;
use crate::files::{make_private_folder, node_error, random_uuid};
use crate::texts::{Param, text, text_with};
use codebot_runtime::js_text::utf16_len;
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use std::collections::HashSet;
use std::io::{self, Read, Write};
use std::path::{Component, Path, PathBuf};

/// `INPUT_LIMITS.attachments`.
pub const MAX_ATTACHMENTS: usize = 10;
/// `INPUT_LIMITS.draftAttachments`.
pub const MAX_DRAFT_ATTACHMENTS: usize = 50;
/// `ATTACHMENT_LIMITS.fileBytes`.
pub const MAX_FILE_BYTES: u64 = 100 * 1024 * 1024;
/// `ATTACHMENT_LIMITS.totalBytes`.
pub const MAX_TOTAL_BYTES: u64 = 250 * 1024 * 1024;
const PATH_LIMIT: usize = 4_096;
const ATTACHMENT_NAME_LIMIT: usize = 255;
const MIME_TYPE_LIMIT: usize = 255;
const TRANSFER_MANIFEST_FILE: &str = ".codebot-transfer.json";
const UNFINISHED_TRANSFER_PREFIX: &str = ".tmp-";
const GENERATED_FOLDER: &str = "generated";
const HELD_TRANSFER_WAITS_MS: [u64; 7] = [10, 50, 100, 250, 500, 1000, 1000];
const HEIF_HEADER_BYTES: usize = 64;
const HEIF_BRANDS: [&[u8; 4]; 9] = [b"heic", b"heix", b"heim", b"heis", b"hevc", b"hevx", b"mif1", b"mif2", b"msf1"];

pub type FileResult<T> = Result<T, AgentError>;

/// Pasted file data (`AttachmentDataInput`).
#[derive(Debug, Clone, PartialEq)]
pub struct AttachmentData {
    pub name: String,
    pub mime_type: String,
    pub bytes: Vec<u8>,
}

/// A generated file to store (`storeGenerated` input): exactly one of `source_path` and `bytes`.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct GeneratedInput {
    pub source_path: Option<String>,
    pub bytes: Option<Vec<u8>>,
    /// `"video"` for a generated video (its own size text), else an image.
    pub kind: Option<String>,
    pub name: Option<String>,
    pub mime_type: Option<String>,
    pub owner_agent_id: Option<String>,
    /// `Some(None)`: `ownerThreadId: null`.
    pub owner_thread_id: Option<Option<String>>,
}

/// An opened generated file (`GeneratedAttachmentSource`).
#[derive(Debug)]
pub struct GeneratedSource {
    pub path: String,
    pub file: std::fs::File,
}

/// The resolved file of an attachment (`{ path, mimeType, name }`).
#[derive(Debug, Clone, PartialEq)]
pub struct ResolvedFile {
    pub path: String,
    pub mime_type: String,
    pub name: String,
}

impl ResolvedFile {
    pub fn to_value(&self) -> Value {
        json!({ "path": self.path, "mimeType": self.mime_type, "name": self.name })
    }
}

fn failure(error: io::Error) -> AgentError {
    AgentError::new(error.to_string())
}

fn io(error: io::Error, call: &str, path: &Path) -> AgentError {
    failure(node_error(error, call, Some(path), None))
}

fn io2(error: io::Error, call: &str, path: &Path, target: &Path) -> AgentError {
    failure(node_error(error, call, Some(path), Some(target)))
}

fn shown(path: &Path) -> String {
    path.display().to_string()
}

/// `rm(path, { recursive: true, force: true })`.
pub fn rm(path: &Path) -> FileResult<()> {
    let metadata = match std::fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(io(error, "lstat", path)),
    };
    let removed = if metadata.is_dir() { std::fs::remove_dir_all(path) } else { std::fs::remove_file(path) };
    match removed {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(io(error, "rm", path)),
    }
}

fn remove_folder_with_manifest_only(folder: &Path) {
    let Ok(entries) = std::fs::read_dir(folder) else { return };
    let names: Vec<_> = entries.map(|entry| entry.map(|entry| entry.file_name())).collect();
    if !names.iter().all(|name| name.as_ref().is_ok_and(|name| name == TRANSFER_MANIFEST_FILE)) {
        return;
    }
    if rm(&folder.join(TRANSFER_MANIFEST_FILE)).is_ok() {
        let _ = std::fs::remove_dir(folder);
    }
}

fn mkdir(path: &Path) -> FileResult<()> {
    make_private_folder(path).map_err(failure)
}

fn stat(path: &Path) -> FileResult<std::fs::Metadata> {
    std::fs::metadata(path).map_err(|error| io(error, "stat", path))
}

fn realpath(path: &Path) -> FileResult<PathBuf> {
    std::fs::canonicalize(path).map_err(|error| io(error, "realpath", path))
}

/// `copyFile(source, target)` (`exclusive`: `COPYFILE_EXCL`).
fn copy_file(source: &Path, target: &Path, exclusive: bool) -> FileResult<()> {
    if exclusive && std::fs::symlink_metadata(target).is_ok() {
        return Err(io2(io::Error::from_raw_os_error(17), "copyfile", source, target));
    }
    std::fs::copy(source, target).map(|_| ()).map_err(|error| io2(error, "copyfile", source, target))
}

/// `writeFile(path, bytes, { mode: 0o600 })`.
fn write_file(path: &Path, bytes: &[u8]) -> FileResult<()> {
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.open(path).map_err(|error| io(error, "open", path))?;
    file.write_all(bytes).map_err(|error| failure(node_error(error, "write", None, None)))
}

/// `sha256File(path)`: the hex digest of the file's bytes.
pub fn sha256_file(path: &Path) -> FileResult<String> {
    let mut file = std::fs::File::open(path).map_err(|error| io(error, "open", path))?;
    let mut hash = Sha256::new();
    let mut buffer = vec![0u8; 64 * 1024];
    loop {
        let read = file.read(&mut buffer).map_err(|error| failure(node_error(error, "read", None, None)))?;
        if read == 0 {
            break;
        }
        hash.update(&buffer[..read]);
    }
    Ok(hex(&hash.finalize()))
}

fn sha256_bytes(bytes: &[u8]) -> String {
    hex(&Sha256::digest(bytes))
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// Node's `path.normalize` for an absolute posix path (`.` and `..` resolved, no trailing slash).
fn normalized(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for component in path.components() {
        match component {
            Component::ParentDir => {
                if out.parent().is_some() {
                    out.pop();
                }
            }
            Component::CurDir => {}
            other => out.push(other.as_os_str()),
        }
    }
    out
}

/// Node's `path.relative(from, to)` for absolute paths.
pub fn node_relative(from: &Path, to: &Path) -> String {
    let from = normalized(from);
    let to = normalized(to);
    let from_parts: Vec<_> = from.components().collect();
    let to_parts: Vec<_> = to.components().collect();
    let common = from_parts.iter().zip(to_parts.iter()).take_while(|(a, b)| a == b).count();
    let mut parts: Vec<String> = vec!["..".to_string(); from_parts.len() - common];
    parts.extend(to_parts[common..].iter().map(|part| part.as_os_str().to_string_lossy().into_owned()));
    parts.join("/")
}

/// `isWithin(root, candidate)` (`workspace-paths.ts`).
pub fn is_within(root: &Path, candidate: &Path) -> bool {
    let relative = node_relative(root, candidate);
    !relative.is_empty() && relative != ".." && !relative.starts_with("../") && !relative.starts_with('/')
}

/// `heifSafeMimeType(name, header, mimeType)`: a HEIF picture is not sent as an image.
fn heif_safe_mime_type(name: &str, header: &[u8], mime_type: Option<&str>) -> Option<String> {
    if attachment_metadata(name, mime_type).kind == "image" && is_heif_image(header) {
        Some("application/octet-stream".to_string())
    } else {
        mime_type.map(str::to_string)
    }
}

fn is_heif_image(header: &[u8]) -> bool {
    let bytes = &header[..header.len().min(HEIF_HEADER_BYTES)];
    if bytes.len() < 12 || &bytes[4..8] != b"ftyp" {
        return false;
    }
    let end = (u32::from_be_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]) as usize).min(bytes.len());
    let mut brands: Vec<&[u8]> = Vec::new();
    let mut offset = 8;
    while offset + 4 <= end {
        brands.push(&bytes[offset..offset + 4]);
        offset += if offset == 8 { 8 } else { 4 };
    }
    !brands.iter().any(|brand| *brand == b"avif" || *brand == b"avis")
        && brands.iter().any(|brand| HEIF_BRANDS.iter().any(|heif| *brand == heif.as_slice()))
}

/// `heifSafeFileMimeType(name, path)`.
fn heif_safe_file_mime_type(name: &str, path: &Path) -> FileResult<Option<String>> {
    if attachment_metadata(name, None).kind != "image" {
        return Ok(None);
    }
    let mut file = std::fs::File::open(path).map_err(|error| io(error, "open", path))?;
    let mut header = vec![0u8; HEIF_HEADER_BYTES];
    let mut read = 0;
    while read < header.len() {
        let count = file.read(&mut header[read..]).map_err(|error| failure(node_error(error, "read", None, None)))?;
        if count == 0 {
            break;
        }
        read += count;
    }
    header.truncate(read);
    Ok(heif_safe_mime_type(name, &header, None))
}

/// `inspectSource(path)`: the real path and size of a regular file within the size limit.
fn inspect_source(source: &str) -> FileResult<(PathBuf, u64)> {
    let path = realpath(Path::new(source))?;
    let metadata = stat(&path)?;
    let name = shown(&path);
    let name = node_basename(&name).to_string();
    if !metadata.is_file() {
        return Err(AgentError::new(text_with("error.backend.attachmentNotRegularFile", &[("name", Param::Text(&name))])));
    }
    if metadata.len() > MAX_FILE_BYTES {
        return Err(AgentError::new(text_with("error.attachment.namedFileTooLarge", &[("name", Param::Text(&name))])));
    }
    Ok((path, metadata.len()))
}

fn manifest_attachment(attachment: &Value) -> Value {
    json!({
        "id": attachment.get("id"),
        "name": attachment.get("name"),
        "relativePath": attachment.get("name"),
        "size": attachment.get("size"),
        "kind": attachment.get("kind"),
        "mimeType": attachment.get("mimeType"),
        "previewKind": attachment.get("previewKind"),
        "sha256": attachment.get("sha256"),
    })
}

/// `writeTransferManifest(directory, manifest)`: `JSON.stringify(manifest, null, 2)` and a line end.
fn write_manifest(directory: &Path, manifest: &Value) -> FileResult<()> {
    let text = serde_json::to_string_pretty(manifest).unwrap_or_default();
    write_file(&directory.join(TRANSFER_MANIFEST_FILE), format!("{text}\n").as_bytes())
}

fn write_generated_manifest(attachment: &Value) -> FileResult<()> {
    let path = attachment.get("path").and_then(Value::as_str).unwrap_or("");
    let mut manifest = Map::new();
    manifest.insert("version".into(), json!(2));
    manifest.insert("kind".into(), json!("generated-attachment"));
    manifest.insert("generatedAttachmentId".into(), attachment.get("id").cloned().unwrap_or(Value::Null));
    if let Some(owner) = attachment.get("ownerAgentId").filter(|owner| owner.as_str().is_some_and(|s| !s.is_empty())) {
        manifest.insert("ownerAgentId".into(), owner.clone());
    }
    if let Some(thread) = attachment.get("ownerThreadId") {
        manifest.insert("ownerThreadId".into(), thread.clone());
    }
    manifest.insert("createdAt".into(), json!(codebot_db::schema::now_iso()));
    manifest.insert("attachments".into(), json!([manifest_attachment(attachment)]));
    write_manifest(Path::new(path).parent().unwrap_or(Path::new("")), &Value::Object(manifest))
}

fn with_owners(mut attachment: Value, owner_agent_id: Option<&str>, owner_thread_id: Option<&Option<String>>) -> Value {
    if let Some(map) = attachment.as_object_mut() {
        if let Some(owner) = owner_agent_id.filter(|owner| !owner.is_empty()) {
            map.insert("ownerAgentId".into(), json!(owner));
        }
        if let Some(thread) = owner_thread_id {
            map.insert("ownerThreadId".into(), json!(thread));
        }
    }
    attachment
}

fn is_held_target(error: &AgentError) -> bool {
    cfg!(windows) && (error.message.starts_with("EPERM") || error.message.starts_with("EACCES") || error.message.starts_with("EBUSY"))
}

/// The folders and file calls of the mailbox (`AttachmentFiles`).
#[derive(Debug, Clone)]
pub struct AttachmentFiles {
    drafts_root: PathBuf,
    transfers_root: PathBuf,
    /// The transfers folder that this app used before `transfers_root`, see [`AttachmentFiles::with_earlier`].
    earlier_root: Option<PathBuf>,
}

impl AttachmentFiles {
    pub fn new(user_data: &Path, shared_root: &Path) -> Self {
        Self { drafts_root: user_data.join("attachment-drafts"), transfers_root: shared_root.join("Transfers"), earlier_root: None }
    }

    /// The files of messages that were sent from `shared_root` stay there: they are read and removed there. New files
    /// never go there.
    pub fn with_earlier(mut self, shared_root: Option<&Path>) -> Self {
        self.earlier_root = shared_root.map(|root| root.join("Transfers"));
        self
    }

    fn transfer_roots(&self) -> impl Iterator<Item = &PathBuf> {
        std::iter::once(&self.transfers_root).chain(&self.earlier_root)
    }

    pub fn drafts_root(&self) -> &Path {
        &self.drafts_root
    }

    pub fn transfers_root(&self) -> &Path {
        &self.transfers_root
    }

    /// `initialize()`: both roots, private.
    pub fn initialize(&self) -> FileResult<()> {
        mkdir(&self.drafts_root)?;
        mkdir(&self.transfers_root)
    }

    /// `resetDrafts(retainedIds)`: every draft folder that is not retained is removed.
    pub fn reset_drafts(&self, retained: &[String]) -> FileResult<()> {
        let entries = std::fs::read_dir(&self.drafts_root).map_err(|error| io(error, "scandir", &self.drafts_root))?;
        let mut first: Option<AgentError> = None;
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            if retained.contains(&name) {
                continue;
            }
            if let Err(error) = rm(&self.drafts_root.join(&name)) {
                first.get_or_insert(error);
            }
        }
        first.map_or(Ok(()), Err)
    }

    /// `transferRoot(id)`.
    pub fn transfer_root(&self, id: &str) -> PathBuf {
        self.transfers_root.join(id)
    }

    /// `transferRootForPath(path)`: the transfer folder that holds `path`.
    pub fn transfer_root_for_path(&self, path: &str) -> Option<String> {
        self.transfer_roots().find_map(|root| {
            let candidate = node_relative(root, Path::new(path));
            if candidate.is_empty() || candidate.starts_with("..") || candidate.starts_with('/') {
                return None;
            }
            let segment = candidate.split(['\\', '/']).next().unwrap_or("");
            (!segment.is_empty() && !segment.starts_with('.')).then(|| shown(&root.join(segment)))
        })
    }

    /// `generatedRootForPath(path)`: the folder of a generated file.
    pub fn generated_root_for_path(&self, path: &str) -> Option<String> {
        self.transfer_roots().find_map(|root| {
            let candidate = node_relative(root, Path::new(path));
            if candidate.is_empty() || candidate.starts_with("..") || candidate.starts_with('/') {
                return None;
            }
            let segments: Vec<&str> = candidate.split(['\\', '/']).collect();
            let id = segments.get(1).copied().unwrap_or("");
            if segments[0] != "generated" || id.is_empty() || id.starts_with('.') {
                return None;
            }
            Some(shown(&root.join("generated").join(id)))
        })
    }

    /// `managedTransferFile(path)`: the real path of a file in the transfers folder, else None (never fails).
    pub fn managed_transfer_file(&self, path: &str) -> Option<String> {
        let candidate = std::fs::canonicalize(path).ok()?;
        if !self.transfer_roots().any(|root| std::fs::canonicalize(root).is_ok_and(|root| is_within(&root, &candidate))) {
            return None;
        }
        std::fs::symlink_metadata(&candidate).ok().filter(std::fs::Metadata::is_file).map(|_| shown(&candidate))
    }

    pub fn remove_managed_file(&self, path: &Path) -> FileResult<()> {
        rm(path)?;
        if let Some(folder) = path.parent().filter(|folder| self.is_folder_of_one_transfer(folder)) {
            remove_folder_with_manifest_only(folder);
        }
        Ok(())
    }

    fn is_folder_of_one_transfer(&self, folder: &Path) -> bool {
        let (Some(name), Some(Ok(parent))) = (folder.file_name(), folder.parent().map(std::fs::canonicalize)) else { return false };
        self.transfer_roots().filter_map(|root| std::fs::canonicalize(root).ok()).any(|root| {
            (parent == root && name != GENERATED_FOLDER && !name.to_string_lossy().starts_with('.')) || parent == root.join(GENERATED_FOLDER)
        })
    }

    pub fn remove_unfinished_transfers(&self, older_than: std::time::Duration) {
        let Ok(entries) = std::fs::read_dir(&self.transfers_root) else { return };
        for entry in entries.flatten().filter(|entry| entry.file_name().to_string_lossy().starts_with(UNFINISHED_TRANSFER_PREFIX)) {
            let age = entry.metadata().ok().and_then(|info| info.modified().ok()).and_then(|modified| modified.elapsed().ok());
            if age.is_some_and(|age| age >= older_than)
                && let Err(error) = rm(&entry.path())
            {
                tracing::warn!(error = %error.message, "The files of an unfinished send could not be removed.");
            }
        }
    }

    /// `remove(path)`.
    pub fn remove(&self, path: &Path) -> FileResult<()> {
        rm(path)
    }

    /// `removeAttachmentDirectories(paths)`: the folder of each file.
    pub fn remove_attachment_directories(&self, paths: &[String]) -> FileResult<()> {
        let mut first: Option<AgentError> = None;
        for path in paths {
            let folder = Path::new(path).parent().unwrap_or(Path::new(path));
            if let Err(error) = rm(folder) {
                first.get_or_insert(error);
            }
        }
        first.map_or(Ok(()), Err)
    }

    /// `discardGenerated(attachments)`: the folders of the generated files; failures are ignored.
    pub fn discard_generated(&self, attachments: &[Value]) {
        for attachment in attachments {
            if let Some(root) = attachment.get("path").and_then(Value::as_str).and_then(|path| self.generated_root_for_path(path)) {
                let _ = rm(Path::new(&root));
            }
        }
    }

    /// `resolveDraft(attachment)`.
    pub fn resolve_draft(&self, attachment: &Value) -> Option<ResolvedFile> {
        resolve_managed(&self.drafts_root, attachment)
    }

    /// `resolveTransfer(attachment)`.
    pub fn resolve_transfer(&self, attachment: &Value) -> Option<ResolvedFile> {
        self.transfer_roots().find_map(|root| resolve_managed(root, attachment))
    }

    /// `prepareDrafts(paths, data, { voiceRecording })`: a draft per file, copied into its own folder.
    pub fn prepare_drafts(&self, paths: &[String], data: &[AttachmentData], voice_recording: bool) -> FileResult<Vec<Value>> {
        if paths.iter().any(|path| path.is_empty() || utf16_len(path) > PATH_LIMIT) {
            return Err(AgentError::new("An attachment path is invalid."));
        }
        if data.iter().any(|item| utf16_len(&item.name) > ATTACHMENT_NAME_LIMIT || utf16_len(&item.mime_type) > MIME_TYPE_LIMIT) {
            return Err(AgentError::new("Attachment metadata is too long."));
        }
        let mut roots: Vec<PathBuf> = Vec::new();
        let result = self.prepare_drafts_into(paths, data, voice_recording, &mut roots);
        if result.is_err() {
            for root in &roots {
                let _ = rm(root);
            }
        }
        result
    }

    fn prepare_drafts_into(
        &self,
        paths: &[String],
        data: &[AttachmentData],
        voice_recording: bool,
        roots: &mut Vec<PathBuf>,
    ) -> FileResult<Vec<Value>> {
        let mut prepared = Vec::new();
        let mut total = 0u64;
        for source_path in paths {
            let (source, _) = inspect_source(source_path)?;
            let id = random_uuid();
            let directory = self.drafts_root.join(&id);
            roots.push(directory.clone());
            let name = sanitize_name(&shown(&source));
            let target = directory.join(&name);
            mkdir(&directory)?;
            copy_file(&source, &target, false)?;
            let copied = stat(&target)?.len();
            if copied == 0 || copied > MAX_FILE_BYTES {
                rm(&directory)?;
                let key = if copied == 0 { "error.attachment.emptyFile" } else { "error.attachment.namedFileTooLarge" };
                return Err(AgentError::new(text_with(key, &[("name", Param::Text(&name))])));
            }
            total += copied;
            if total > MAX_TOTAL_BYTES {
                rm(&directory)?;
                return Err(AgentError::new(text("error.attachment.totalTooLarge")));
            }
            let digest = sha256_file(&target)?;
            let mime_type = heif_safe_file_mime_type(&name, &target)?;
            let mut draft = attachment_record(&id, &name, copied, &shown(&target), &digest, mime_type.as_deref());
            super::state::set(&mut draft, "createdAt", json!(codebot_db::schema::now_iso()));
            prepared.push(draft);
        }
        for item in data {
            let name = sanitize_name(if item.name.is_empty() { "pasted-image.png" } else { &item.name });
            let size = item.bytes.len() as u64;
            if size == 0 {
                return Err(AgentError::new(text_with("error.attachment.emptyFile", &[("name", Param::Text(&name))])));
            }
            if size > MAX_FILE_BYTES {
                return Err(AgentError::new(text_with("error.attachment.namedFileTooLarge", &[("name", Param::Text(&item.name))])));
            }
            total += size;
            if total > MAX_TOTAL_BYTES {
                return Err(AgentError::new(text("error.attachment.totalTooLarge")));
            }
            let id = random_uuid();
            let directory = self.drafts_root.join(&id);
            roots.push(directory.clone());
            let explicit = (voice_recording || is_supported_attachment_name(&name)).then_some(item.mime_type.as_str());
            let mime_type = heif_safe_mime_type(&name, &item.bytes, explicit);
            let target = directory.join(&name);
            mkdir(&directory)?;
            write_file(&target, &item.bytes)?;
            let mut draft = attachment_record(&id, &name, size, &shown(&target), &sha256_bytes(&item.bytes), mime_type.as_deref());
            super::state::set(&mut draft, "createdAt", json!(codebot_db::schema::now_iso()));
            prepared.push(draft);
        }
        Ok(prepared)
    }

    /// `commitMessageTransfer(transferId, sender, recipientAgentIds, messageId, createdAt, sourcePaths)`: the files of a
    /// message, copied into `Transfers/<transferId>/` with a manifest.
    pub fn commit_message_transfer(
        &self,
        transfer_id: &str,
        sender: &Value,
        recipients: &[String],
        message_id: &str,
        created_at: &str,
        source_paths: &[String],
    ) -> FileResult<Vec<Value>> {
        if source_paths.is_empty() {
            return Ok(Vec::new());
        }
        let inspected: Vec<(PathBuf, u64)> = source_paths.iter().map(|path| inspect_source(path)).collect::<FileResult<_>>()?;
        let temporary = self.transfers_root.join(format!("{UNFINISHED_TRANSFER_PREFIX}{transfer_id}"));
        let final_root = self.transfers_root.join(transfer_id);
        let result = self.commit_into(&temporary, &final_root, &inspected, transfer_id, sender, recipients, message_id, created_at);
        if result.is_err() {
            let _ = rm(&temporary);
        }
        result
    }

    #[allow(clippy::too_many_arguments)]
    fn commit_into(
        &self,
        temporary: &Path,
        final_root: &Path,
        inspected: &[(PathBuf, u64)],
        transfer_id: &str,
        sender: &Value,
        recipients: &[String],
        message_id: &str,
        created_at: &str,
    ) -> FileResult<Vec<Value>> {
        mkdir(temporary)?;
        let mut used: HashSet<String> = HashSet::new();
        let mut attachments = Vec::new();
        let mut total = 0u64;
        for (source, _) in inspected {
            let source_name = sanitize_name(&shown(source));
            let name = loop {
                let candidate = unique_name(&source_name, &mut used);
                match copy_file(source, &temporary.join(&candidate), true) {
                    Ok(()) => break candidate,
                    Err(error) if error.message.starts_with("EEXIST") => continue,
                    Err(error) => return Err(error),
                }
            };
            let id = random_uuid();
            let target = temporary.join(&name);
            let copied = stat(&target)?.len();
            if copied > MAX_FILE_BYTES {
                return Err(AgentError::new(text_with("error.attachment.namedFileTooLarge", &[("name", Param::Text(&name))])));
            }
            total += copied;
            if total > MAX_TOTAL_BYTES {
                return Err(AgentError::new(text("error.attachment.totalTooLarge")));
            }
            let digest = sha256_file(&target)?;
            let mime_type = heif_safe_file_mime_type(&name, &target)?;
            attachments.push(attachment_record(&id, &name, copied, &shown(&final_root.join(&name)), &digest, mime_type.as_deref()));
        }
        write_manifest(
            temporary,
            &json!({
                "version": 2,
                "kind": "message-transfer",
                "transferId": transfer_id,
                "messageId": message_id,
                "sender": sender,
                "recipientAgentIds": recipients,
                "createdAt": created_at,
                "attachments": attachments.iter().map(manifest_attachment).collect::<Vec<_>>(),
            }),
        )?;
        let mut attempt = 0;
        loop {
            match std::fs::rename(temporary, final_root).map_err(|error| io2(error, "rename", temporary, final_root)) {
                Ok(()) => break,
                Err(error) => {
                    let Some(wait) = HELD_TRANSFER_WAITS_MS.get(attempt).filter(|_| is_held_target(&error)) else {
                        return Err(error);
                    };
                    std::thread::sleep(std::time::Duration::from_millis(*wait));
                    attempt += 1;
                }
            }
        }
        Ok(attachments)
    }

    /// `stageGenerated({ sources, ownerAgentId, ownerThreadId })`: opened files copied into their own generated folders.
    pub fn stage_generated(
        &self,
        sources: Vec<GeneratedSource>,
        owner_agent_id: Option<&str>,
        owner_thread_id: Option<&Option<String>>,
    ) -> FileResult<Vec<Value>> {
        if sources.is_empty() || sources.len() > MAX_ATTACHMENTS {
            return Err(AgentError::new(text_with("error.backend.attachBetween", &[("limit", Param::Number(MAX_ATTACHMENTS as f64))])));
        }
        let mut sized = Vec::new();
        for source in sources {
            let metadata = source.file.metadata().map_err(|error| failure(node_error(error, "fstat", None, None)))?;
            if !metadata.is_file() {
                return Err(AgentError::new(text_with("error.backend.attachmentNotFile", &[("path", Param::Text(&source.path))])));
            }
            if metadata.len() > MAX_FILE_BYTES {
                return Err(AgentError::new(format!("{} exceeds the 100 MB limit.", node_basename(&source.path))));
            }
            sized.push((source, metadata.len()));
        }
        if sized.iter().map(|(_, size)| size).sum::<u64>() > MAX_TOTAL_BYTES {
            return Err(AgentError::new(text("error.attachment.totalTooLarge")));
        }
        let mut used = HashSet::new();
        let entries: Vec<(String, String, GeneratedSource, PathBuf)> = sized
            .into_iter()
            .map(|(source, _)| {
                let id = random_uuid();
                let name = unique_name(&sanitize_name(&source.path), &mut used);
                let root = self.transfers_root.join("generated").join(&id);
                (id, name, source, root)
            })
            .collect();
        let roots: Vec<PathBuf> = entries.iter().map(|(_, _, _, root)| root.clone()).collect();
        let result = (|| {
            let mut attachments = Vec::new();
            let mut copied_total = 0u64;
            for (id, name, source, root) in &entries {
                mkdir(root)?;
                let target = root.join(name);
                copy_opened_file(&source.file, &target, name, MAX_TOTAL_BYTES.saturating_sub(copied_total))?;
                let copied = stat(&target)?.len();
                if copied > MAX_FILE_BYTES {
                    return Err(AgentError::new(format!("{name} exceeds the 100 MB limit.")));
                }
                copied_total += copied;
                if copied_total > MAX_TOTAL_BYTES {
                    return Err(AgentError::new(text("error.attachment.totalTooLarge")));
                }
                let digest = sha256_file(&target)?;
                let attachment = with_owners(attachment_record(id, name, copied, &shown(&target), &digest, None), owner_agent_id, owner_thread_id);
                write_generated_manifest(&attachment)?;
                attachments.push(attachment);
            }
            Ok(attachments)
        })();
        if result.is_err() {
            for root in &roots {
                let _ = rm(root);
            }
        }
        result
    }

    /// `storeGenerated(input)`: one generated file (from a path or bytes) in its own generated folder.
    pub fn store_generated(&self, input: &GeneratedInput) -> FileResult<Value> {
        if input.source_path.is_none() == input.bytes.is_none() {
            return Err(AgentError::new("Provide exactly one generated image source."));
        }
        let id = random_uuid();
        let source = match &input.source_path {
            Some(path) => Some(inspect_source(path)?),
            None => None,
        };
        let size = source.as_ref().map(|(_, size)| *size).or_else(|| input.bytes.as_ref().map(|b| b.len() as u64)).unwrap_or(0);
        let too_large = text(if input.kind.as_deref() == Some("video") {
            "error.backend.generatedVideoTooLarge"
        } else {
            "error.backend.generatedImageTooLarge"
        });
        if size > MAX_FILE_BYTES {
            return Err(AgentError::new(too_large));
        }
        let fallback = match &source {
            Some((path, _)) => node_basename(&shown(path)).to_string(),
            None => "generated-image.png".to_string(),
        };
        let name = sanitize_name(input.name.as_deref().unwrap_or(&fallback));
        let root = self.transfers_root.join("generated").join(&id);
        let target = root.join(&name);
        let result = (|| {
            mkdir(&root)?;
            match (&source, &input.bytes) {
                (Some((path, _)), _) => copy_file(path, &target, false)?,
                (None, Some(bytes)) => write_file(&target, bytes)?,
                (None, None) => return Err(AgentError::new("Generated image bytes are missing.")),
            }
            let stored = stat(&target)?.len();
            if stored > MAX_FILE_BYTES {
                return Err(AgentError::new(too_large.clone()));
            }
            let digest = sha256_file(&target)?;
            let attachment = with_owners(
                attachment_record(&id, &name, stored, &shown(&target), &digest, input.mime_type.as_deref()),
                input.owner_agent_id.as_deref(),
                input.owner_thread_id.as_ref(),
            );
            write_generated_manifest(&attachment)?;
            Ok(attachment)
        })();
        if result.is_err() {
            let _ = rm(&root);
        }
        result
    }

    /// `exportAttachment(attachment, message)`: the file and its path in an export archive.
    pub fn export_attachment(&self, attachment: &Value, message: Option<(&str, usize)>) -> Option<Value> {
        let resolved = self.resolve_transfer(attachment)?;
        let folder = match message {
            Some((id, index)) => format!("{}-{}", index + 1, safe_archive_segment(id)),
            None => "generated".to_string(),
        };
        let file = format!(
            "{}-{}",
            safe_archive_segment(attachment.get("id").and_then(Value::as_str).unwrap_or("")),
            safe_archive_segment(attachment.get("name").and_then(Value::as_str).unwrap_or(""))
        );
        Some(json!({ "sourcePath": resolved.path, "relativePath": format!("attachments/{folder}/{file}") }))
    }
}

/// `resolveManagedAttachment(root, attachment)`: the real path when it is in `root`, a file of the recorded size and
/// digest; else None (never fails).
fn resolve_managed(root: &Path, attachment: &Value) -> Option<ResolvedFile> {
    let path = attachment.get("path").and_then(Value::as_str)?;
    let root = std::fs::canonicalize(root).ok()?;
    let canonical = std::fs::canonicalize(path).ok()?;
    if !is_within(&root, &canonical) {
        return None;
    }
    let metadata = std::fs::metadata(&canonical).ok()?;
    let size = attachment.get("size").and_then(Value::as_f64)?;
    if !metadata.is_file() || metadata.len() as f64 != size {
        return None;
    }
    let digest = sha256_file(&canonical).ok()?;
    if Some(digest.as_str()) != attachment.get("sha256").and_then(Value::as_str) {
        return None;
    }
    Some(ResolvedFile {
        path: shown(&canonical),
        mime_type: attachment.get("mimeType").and_then(Value::as_str).unwrap_or("").to_string(),
        name: attachment.get("name").and_then(Value::as_str).unwrap_or("").to_string(),
    })
}

/// `copyOpenedFile(source, targetPath, name, remainingTotalBytes)`: a new private file (`wx`), read from the start.
fn copy_opened_file(source: &std::fs::File, target: &Path, name: &str, remaining: u64) -> FileResult<()> {
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut output = options.open(target).map_err(|error| io(error, "open", target))?;
    let mut buffer = vec![0u8; 64 * 1024];
    let mut position = 0u64;
    loop {
        let read = read_at(source, &mut buffer, position).map_err(|error| failure(node_error(error, "read", None, None)))?;
        if read == 0 {
            return Ok(());
        }
        let next = position + read as u64;
        if next > MAX_FILE_BYTES {
            return Err(AgentError::new(format!("{name} exceeds the 100 MB limit.")));
        }
        if next > remaining {
            return Err(AgentError::new(text("error.attachment.totalTooLarge")));
        }
        let mut written = 0;
        while written < read {
            let count = output.write(&buffer[written..read]).map_err(|error| failure(node_error(error, "write", None, None)))?;
            if count == 0 {
                return Err(AgentError::new(text_with("error.backend.attachmentCopyFailed", &[("name", Param::Text(name))])));
            }
            written += count;
        }
        position = next;
    }
}

#[cfg(unix)]
fn read_at(file: &std::fs::File, buffer: &mut [u8], position: u64) -> io::Result<usize> {
    std::os::unix::fs::FileExt::read_at(file, buffer, position)
}

#[cfg(windows)]
fn read_at(file: &std::fs::File, buffer: &mut [u8], position: u64) -> io::Result<usize> {
    std::os::windows::fs::FileExt::seek_read(file, buffer, position)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg_attr(windows, ignore = "the recording has POSIX paths")]
    #[test]
    fn relative_and_roots() {
        assert_eq!(node_relative(Path::new("/a/b"), Path::new("/a/b/c/d")), "c/d");
        assert_eq!(node_relative(Path::new("/a/b"), Path::new("/a/x")), "../x");
        assert_eq!(node_relative(Path::new("/a/b"), Path::new("/a/b")), "");
        let files = AttachmentFiles::new(Path::new("/u"), Path::new("/s"));
        assert_eq!(files.transfer_root_for_path("/s/Transfers/m1/a.txt").as_deref(), Some("/s/Transfers/m1"));
        assert_eq!(files.transfer_root_for_path("/s/Transfers/.tmp-x/a.txt"), None);
        assert_eq!(files.transfer_root_for_path("/elsewhere/a.txt"), None);
        assert_eq!(files.generated_root_for_path("/s/Transfers/generated/g1/a.png").as_deref(), Some("/s/Transfers/generated/g1"));
        assert_eq!(files.generated_root_for_path("/s/Transfers/m1/a.png"), None);
        assert!(is_within(Path::new("/a"), Path::new("/a/b")));
        assert!(!is_within(Path::new("/a"), Path::new("/a")));
        assert!(!is_within(Path::new("/a"), Path::new("/ab")));
    }

    #[test]
    fn heif_detection() {
        let mut header = vec![0, 0, 0, 24];
        header.extend_from_slice(b"ftypheic");
        header.extend_from_slice(&[0, 0, 0, 0]);
        header.extend_from_slice(b"mif1heic");
        assert!(is_heif_image(&header));
        let mut avif = vec![0, 0, 0, 24];
        avif.extend_from_slice(b"ftypavif");
        avif.extend_from_slice(&[0, 0, 0, 0]);
        avif.extend_from_slice(b"mif1avif");
        assert!(!is_heif_image(&avif));
        assert_eq!(heif_safe_mime_type("a.png", &header, None).as_deref(), Some("application/octet-stream"));
        assert_eq!(heif_safe_mime_type("a.txt", &header, Some("text/plain")).as_deref(), Some("text/plain"));
    }

    #[test]
    fn a_pasted_picture_is_stored_under_a_user_folder_with_a_space_and_an_umlaut() {
        let root = tempfile::tempdir().expect("temp");
        let home = root.path().join("J\u{fc}rgen Test");
        let files = AttachmentFiles::new(&home.join("AppData"), &home.join("CodeBot").join("Shared"));
        files.initialize().expect("initialize");
        // A name of another system (a Mac client of a Windows host), with characters that Windows refuses.
        let data = [AttachmentData { name: "Foto 10:00 <\u{e4}>?.png".into(), mime_type: "image/png".into(), bytes: vec![1, 2, 3] }];
        let drafts = files.prepare_drafts(&[], &data, false).expect("drafts");
        let resolved = files.resolve_draft(&drafts[0]).expect("resolved");
        assert_eq!(std::fs::read(&resolved.path).expect("read"), vec![1, 2, 3]);
    }

    #[test]
    fn drafts_transfers_and_generated_files() {
        let dir = tempfile::tempdir().unwrap();
        let files = AttachmentFiles::new(&dir.path().join("user"), &dir.path().join("shared"));
        files.initialize().unwrap();
        let source = dir.path().join("note.txt");
        std::fs::write(&source, b"hello").unwrap();
        let drafts = files.prepare_drafts(&[shown(&source)], &[], false).unwrap();
        assert_eq!(drafts[0]["name"], "note.txt");
        assert_eq!(drafts[0]["sha256"], sha256_bytes(b"hello"));
        assert!(files.resolve_draft(&drafts[0]).is_some());
        let committed = files
            .commit_message_transfer("m1", &json!({ "kind": "user" }), &["a".into()], "m1", "t", &[shown(&source), shown(&source)])
            .unwrap();
        assert_eq!(committed.iter().map(|a| a["name"].as_str().unwrap()).collect::<Vec<_>>(), ["note.txt", "note-2.txt"]);
        assert!(files.resolve_transfer(&committed[1]).is_some());
        let manifest = std::fs::read_to_string(files.transfer_root("m1").join(TRANSFER_MANIFEST_FILE)).unwrap();
        assert!(manifest.starts_with("{\n  \"version\": 2,\n  \"kind\": \"message-transfer\""), "{manifest}");
        let empty = dir.path().join("empty.txt");
        std::fs::write(&empty, b"").unwrap();
        let error = files.prepare_drafts(&[shown(&empty)], &[], false).unwrap_err();
        assert!(error.message.starts_with("empty.txt is empty"), "{}", error.message);
        let missing = files.commit_message_transfer("m2", &json!({}), &[], "m2", "t", &["/nope/x".into()]).unwrap_err();
        assert_eq!(missing.message, "ENOENT: no such file or directory, realpath '/nope/x'");
        let generated = files
            .store_generated(&GeneratedInput { bytes: Some(b"png".to_vec()), owner_agent_id: Some("a".into()), ..Default::default() })
            .unwrap();
        assert_eq!(generated["ownerAgentId"], "a");
        assert!(files.generated_root_for_path(generated["path"].as_str().unwrap()).is_some());
        files.reset_drafts(&[]).unwrap();
        assert!(files.resolve_draft(&drafts[0]).is_none());
    }

    #[test]
    fn the_last_deleted_file_of_a_message_takes_its_folder_with_it() {
        let dir = tempfile::tempdir().unwrap();
        let files = AttachmentFiles::new(&dir.path().join("user"), &dir.path().join("Shared"));
        files.initialize().unwrap();
        let source = dir.path().join("note.txt");
        std::fs::write(&source, b"hello").unwrap();
        let sent = files
            .commit_message_transfer("m1", &json!({ "kind": "user" }), &["a".into()], "m1", "t", &[shown(&source), shown(&source)])
            .unwrap();
        let managed = |index: usize| PathBuf::from(files.managed_transfer_file(sent[index]["path"].as_str().unwrap()).unwrap());
        let (first, second) = (managed(0), managed(1));
        files.remove_managed_file(&first).unwrap();
        assert!(second.is_file() && files.transfer_root("m1").join(TRANSFER_MANIFEST_FILE).is_file());
        files.remove_managed_file(&second).unwrap();
        assert!(!files.transfer_root("m1").exists());
        files.remove_managed_file(&second).unwrap();
        files.remove_managed_file(&source).unwrap();
        assert!(files.transfers_root().is_dir() && dir.path().is_dir());
    }

    #[test]
    fn only_an_old_unfinished_send_is_removed() {
        let dir = tempfile::tempdir().unwrap();
        let files = AttachmentFiles::new(&dir.path().join("user"), &dir.path().join("Shared"));
        files.initialize().unwrap();
        for name in [".tmp-m1", "m2", "generated"] {
            mkdir(&files.transfer_root(name)).unwrap();
            std::fs::write(files.transfer_root(name).join("note.txt"), b"hello").unwrap();
        }
        files.remove_unfinished_transfers(std::time::Duration::from_secs(3_600));
        assert!(files.transfer_root(".tmp-m1").exists());
        files.remove_unfinished_transfers(std::time::Duration::ZERO);
        assert!(!files.transfer_root(".tmp-m1").exists());
        assert!(files.transfer_root("m2").exists() && files.transfer_root("generated").exists());
    }

    #[test]
    fn the_files_of_an_earlier_folder_are_read_and_removed_there() {
        let dir = tempfile::tempdir().unwrap();
        let (user, earlier, own) = (dir.path().join("user"), dir.path().join("Shared"), dir.path().join("Servers/s1/Shared"));
        let source = dir.path().join("note.txt");
        std::fs::write(&source, b"hello").unwrap();
        let send = |files: &AttachmentFiles, id: &str| {
            files.initialize().unwrap();
            files.commit_message_transfer(id, &json!({ "kind": "user" }), &["a".into()], id, "t", &[shown(&source)]).unwrap()[0].clone()
        };
        let before = send(&AttachmentFiles::new(&user, &earlier), "m1");
        let files = AttachmentFiles::new(&user, &own).with_earlier(Some(&earlier));
        let after = send(&files, "m2");
        let path = |attachment: &Value| attachment["path"].as_str().unwrap().to_string();
        assert!(Path::new(&path(&after)).starts_with(&own), "{after}");
        assert!(files.resolve_transfer(&before).is_some() && files.resolve_transfer(&after).is_some());
        assert_eq!(files.transfer_root_for_path(&path(&before)), Some(shown(&earlier.join("Transfers/m1"))));
        assert!(files.managed_transfer_file(&path(&before)).is_some());
        assert!(files.managed_transfer_file(&shown(&source)).is_none());
        assert!(AttachmentFiles::new(&user, &own).resolve_transfer(&before).is_none());
    }
}
