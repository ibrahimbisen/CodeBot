//! `agentAttachments` and `attachmentImports` (`src/main/ipc/attachment-handlers.ts`, `src/main/file-preview.ts`):
//! importing and choosing attachments (on this computer through the agent service, on another server by uploading the
//! files), the draft attachments, the workspace folders, and the file previews with their preview pages
//! ([`super::preview_pages`]).
//!
//! Bytes cross the bridge as JSON arrays of numbers (a `Uint8Array` of the TypeScript contracts): the `bytes` of an
//! imported file and of a preview.
//!
//! Opening, showing and saving a file (`agent:open-attachment`, `agent:open-shared-file`, `agent:open-workspace-file`)
//! go through the shell's effects (`open_path`, `show_item_in_folder`, the save dialog, the Downloads folder); a file
//! of another server is first written to the remote cache (`<data>/remote-*/<sha256(key)>-<name>`, mode 0600).
//! `agent:download-attachments` zips 3 to 10 attachments (`saveAttachmentArchive`: deflate level 6, entries
//! `./<unique name>`) into the chosen file through a private temporary file.
use super::inputs::{self, Checked, IDENTIFIER, LOCAL_SERVER_ID, require_string};
use super::preview_pages::{self, CHAT_VISUAL_PAGE_LIMIT, FILE_BYTES, FilePreviewPages};
use super::texts::source_text;
use super::Failure;
use codebot_agent_host::mailbox::names::{
    DOCX_MIME_TYPE, XLSX_MIME_TYPE, attachment_file_extension, attachment_mime_type_for_name,
    is_supported_attachment_name, playable_media_kind,
};
use codebot_app_services::servers::RemoteRequestInit;
use codebot_app_services::{AppServices, ServiceError};
use codebot_runtime::js_text::utf16_len;
use codebot_servers::urls::encode_uri_component;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// The channels of this module.
pub const METHODS: &[&str] = &[
    "agent:import-attachments",
    "agent:import-attachment-data",
    "agent:choose-attachments",
    "agent:discard-draft-attachment",
    "agent:stop-attachment-download",
    "agent:list-workspace-directory",
    "agent:preview-shared-file",
    "agent:preview-workspace-file",
    "agent:release-file-preview",
    "agent:add-preview-page",
    "agent:open-attachment",
    "agent:open-shared-file",
    "agent:open-workspace-file",
    "agent:download-attachments",
];

/// `INPUT_LIMITS`.
const ATTACHMENTS: usize = 10;
const ATTACHMENT_NAME: usize = 255;
const MIME_TYPE: usize = 255;
const PATH: usize = 4_096;
/// `ATTACHMENT_LIMITS.totalBytes`.
const TOTAL_BYTES: usize = 250 * 1024 * 1024;
/// `WORKSPACE_DIRECTORY_LIMIT`.
const WORKSPACE_DIRECTORY_LIMIT: usize = 500;

const IMAGE: &[&str] = &["png", "jpg", "jpeg", "gif", "webp", "avif"];
const MEDIA: &[&str] = &["mp3", "mov"];
const ARCHIVE: &[&str] = &["zip"];
const MP4: &[&str] = &["mp4"];
const SVG: &[&str] = &["svg"];
/// `CONTEXT_ATTACHMENT_EXTENSIONS`, in order (the dialog filter lists `ATTACHMENT_FILE_EXTENSIONS`).
const CONTEXT: &[&str] = &[
    "pdf", "doc", "docx", "odt", "rtf", "xls", "xlsx", "ods", "ppt", "pptx", "odp", "txt", "md", "markdown", "csv",
    "json", "jsonl", "log", "xml", "yaml", "yml", "bash", "c", "cc", "conf", "cpp", "cs", "css", "cts", "env", "eml",
    "fish", "go", "gradle", "h", "hpp", "htm", "html", "ini", "ipynb", "java", "js", "jsx", "kt", "kts", "lock", "mjs",
    "mts", "php", "properties", "ps1", "py", "rb", "rs", "scala", "sh", "sql", "svelte", "swift", "toml", "ts", "tsx",
    "tex", "vue", "zsh",
];
/// `SUPPORTED_ATTACHMENT_DESCRIPTION`.
const SUPPORTED_DESCRIPTION: &str =
    "images, MP3 audio, MOV or MP4 video, ZIP archives, PDF, Office documents, EML, text, Markdown, data, or source files";

/// `TEAM_*_ATTACHMENTS_CAPABILITY`, `WORKSPACE_DIRECTORY_CAPABILITY`.
const MEDIA_CAPABILITY: &str = "media-attachments";
const EML_CAPABILITY: &str = "eml-attachments";
const ZIP_CAPABILITY: &str = "zip-attachments";
const MP4_CAPABILITY: &str = "mp4-attachments";
const SVG_CAPABILITY: &str = "svg-attachments";
const ANY_FILE_CAPABILITY: &str = "any-file-attachments";
const WORKSPACE_DIRECTORY_CAPABILITY: &str = "workspace-directory-v1";
const WORKSPACE_DIRECTORY_ROUTE: &str = "/v1/workspace-directory";

/// A file to upload or import: `{ name, mimeType, bytes }`.
#[derive(Debug, Clone, PartialEq)]
struct FileData {
    name: String,
    mime_type: String,
    bytes: Vec<u8>,
}

impl FileData {
    fn to_value(&self) -> Value {
        json!({ "name": self.name, "mimeType": self.mime_type, "bytes": self.bytes })
    }
}

/// `ImportAttachmentsInput`.
#[derive(Debug, Clone, PartialEq)]
struct Import {
    paths: Vec<String>,
    data: Vec<FileData>,
    request_id: Option<String>,
}

/// A `Uint8Array` as the bridge carries it: `{"$bytes": base64}` (the shell's shim), an index-keyed object, or an
/// array of numbers from 0 to 255 (`codebot_app_catalog::bytes::decode`).
fn bytes_of(value: Option<&Value>) -> Option<Vec<u8>> {
    codebot_app_catalog::bytes::decode(value)
}

fn too_many() -> String {
    source_text("error.attachment.tooMany", &[("limit", &ATTACHMENTS.to_string())])
}

/// The limit that files break whose bytes the page did not read (`unreadSizes`): the text of that limit.
fn broken_limit(sizes: &Value) -> String {
    let sizes: Option<Vec<u64>> = sizes.as_array().and_then(|sizes| sizes.iter().map(Value::as_u64).collect());
    match sizes {
        Some(sizes) if sizes.len() > ATTACHMENTS => too_many(),
        Some(sizes) if sizes.iter().any(|size| *size > FILE_BYTES as u64) => source_text("error.attachment.fileTooLarge", &[]),
        Some(sizes) if sizes.iter().sum::<u64>() > TOTAL_BYTES as u64 => source_text("error.attachment.totalTooLarge", &[]),
        _ => "Invalid attachment import.".into(),
    }
}

/// `parseImportAttachments`.
fn parse_import(value: &Value) -> Checked<Import> {
    let record = inputs::object(value).ok_or("Invalid attachment import.")?;
    if let Some(sizes) = record.get("unreadSizes") {
        return Err(broken_limit(sizes));
    }
    let (Some(paths), Some(data)) = (record.get("paths").and_then(Value::as_array), record.get("data").and_then(Value::as_array))
    else {
        return Err("Invalid attachment import.".into());
    };
    if paths.len() + data.len() > ATTACHMENTS {
        return Err(too_many());
    }
    let paths = paths
        .iter()
        .map(|path| path.as_str().filter(|path| !path.is_empty() && utf16_len(path) <= PATH).map(str::to_owned))
        .collect::<Option<Vec<_>>>()
        .ok_or("Invalid attachment path.")?;
    let data = data
        .iter()
        .map(|item| {
            let name = item.get("name").and_then(Value::as_str).filter(|name| utf16_len(name) <= ATTACHMENT_NAME)?;
            let mime_type = item.get("mimeType").and_then(Value::as_str).filter(|mime| utf16_len(mime) <= MIME_TYPE)?;
            let bytes = bytes_of(item.get("bytes"))?;
            Some(FileData { name: name.to_owned(), mime_type: mime_type.to_owned(), bytes })
        })
        .collect::<Option<Vec<_>>>()
        .ok_or("Invalid attachment data.")?;
    let request_id = match record.get("requestId") {
        None => None,
        Some(id) => Some(require_string(Some(id), "requestId", IDENTIFIER)?),
    };
    Ok(Import { paths, data, request_id })
}

/// `parseAttachmentData`.
fn parse_data(value: &Value) -> Checked<Import> {
    if !value.is_array() {
        return Err("Invalid attachment data.".into());
    }
    parse_import(&json!({ "paths": [], "data": value })).map(|import| Import { request_id: None, ..import })
}

/// `parseChooseAttachments`: `"all"` or `"images"`.
fn parse_choose(value: &Value) -> Checked<String> {
    match value.get("filter").and_then(Value::as_str) {
        Some(filter @ ("all" | "images")) if value.is_object() => Ok(filter.to_owned()),
        _ => Err("Invalid attachment picker filter.".into()),
    }
}

/// `parseFileAction`.
fn file_action(value: Option<&Value>) -> Checked<String> {
    match value {
        None => Ok("open".into()),
        Some(Value::String(action)) if ["open", "reveal", "download"].contains(&action.as_str()) => Ok(action.clone()),
        _ => Err("Invalid file action.".into()),
    }
}

/// `parseOpenWorkspaceFile` (also the input of `listWorkspaceDirectory`): `{ agentId, path, action }`.
fn parse_workspace_file(value: &Value) -> Checked<Value> {
    let record = inputs::object(value).ok_or("Invalid workspace file request.")?;
    Ok(json!({
        "agentId": require_string(record.get("agentId"), "agentId", IDENTIFIER)?,
        "path": require_string(record.get("path"), "path", PATH)?,
        "action": file_action(record.get("action"))?,
    }))
}

/// `optionalPreviewByteLimit`.
fn max_bytes(value: Option<&Value>) -> Checked<Option<usize>> {
    match value {
        None => Ok(None),
        Some(limit) => limit
            .as_f64()
            .filter(|limit| limit.fract() == 0.0 && (1.0..=FILE_BYTES as f64).contains(limit))
            .map(|limit| Some(limit as usize))
            .ok_or_else(|| "Invalid preview size limit.".to_owned()),
    }
}

/// `parsePreviewSharedFile`: `{ path, action, maxBytes? }`.
fn parse_preview_shared(value: &Value) -> Checked<Value> {
    let record = inputs::object(value).ok_or("Invalid shared file request.")?;
    let mut parsed = json!({
        "path": require_string(record.get("path"), "path", PATH)?,
        "action": file_action(record.get("action"))?,
    });
    if let Some(limit) = max_bytes(record.get("maxBytes"))? {
        parsed["maxBytes"] = json!(limit);
    }
    Ok(parsed)
}

/// `parsePreviewWorkspaceFile`: the workspace file, `maxBytes?` and `exactPath` (only `true` is kept).
fn parse_preview_workspace(value: &Value) -> Checked<Value> {
    let record = inputs::object(value).ok_or("Invalid workspace file request.")?;
    let mut parsed = parse_workspace_file(value)?;
    if let Some(limit) = max_bytes(record.get("maxBytes"))? {
        parsed["maxBytes"] = json!(limit);
    }
    if record.get("exactPath") == Some(&Value::Bool(true)) {
        parsed["exactPath"] = json!(true);
    }
    Ok(parsed)
}

/// `node:path` `basename` of a POSIX path (the TypeScript handlers run with the platform's `basename`).
fn basename(path: &str) -> String {
    Path::new(path).file_name().map(|name| name.to_string_lossy().into_owned()).unwrap_or_default()
}

fn has_extension(name: &str, list: &[&str]) -> bool {
    attachment_file_extension(name).is_some_and(|extension| list.contains(&extension.as_str()))
}

/// `supportedAttachmentExtensions(support)`.
fn supported_extensions(eml: bool, media: bool, zip: bool, mp4: bool, svg: bool) -> Vec<&'static str> {
    [IMAGE, MEDIA, ARCHIVE, MP4, SVG, CONTEXT]
        .concat()
        .into_iter()
        .filter(|extension| {
            (eml || *extension != "eml")
                && (media || !MEDIA.contains(extension))
                && (zip || !ARCHIVE.contains(extension))
                && (mp4 || !MP4.contains(extension))
                && (svg || !SVG.contains(extension))
        })
        .collect()
}

/// `filePreviewKindForFile(name, mimeType)`.
fn preview_kind(name: &str, mime_type: &str) -> &'static str {
    let lower = name.to_lowercase();
    if lower.ends_with(".md") || lower.ends_with(".markdown") {
        return "markdown";
    }
    if mime_type.starts_with("image/") {
        return "image";
    }
    if mime_type == "application/pdf" {
        return "pdf";
    }
    if mime_type == XLSX_MIME_TYPE {
        return "spreadsheet";
    }
    if mime_type == DOCX_MIME_TYPE {
        return "document";
    }
    if let Some(media) = playable_media_kind(mime_type) {
        return media;
    }
    if mime_type.starts_with("text/") || mime_type == "application/json" || mime_type == "message/rfc822" {
        return "text";
    }
    "none"
}

/// `FilePreview`: `{ name, size, mimeType, previewKind, bytes, pageUrl? }`.
fn preview(name: &str, size: u64, mime_type: &str, kind: &str, bytes: Option<&[u8]>, page: Option<String>) -> Value {
    let mut preview = json!({ "name": name, "size": size, "mimeType": mime_type, "previewKind": kind, "bytes": bytes.map(codebot_app_catalog::bytes::encode) });
    if let Some(page) = page {
        preview["pageUrl"] = json!(page);
    }
    preview
}

/// `filePreviewFromBytes(name, bytes, generation)`.
fn preview_from_bytes(pages: &FilePreviewPages, name: &str, bytes: &[u8], generation: u64) -> Result<Value, Failure> {
    if bytes.len() > FILE_BYTES {
        return Err(Failure::plain(source_text("error.attachment.previewTooLarge", &[])));
    }
    let mime_type = attachment_mime_type_for_name(name);
    let kind = preview_kind(name, mime_type);
    if kind == "none" {
        return Ok(preview(name, bytes.len() as u64, mime_type, kind, None, None));
    }
    let page = pages.add(mime_type, bytes, generation, None);
    Ok(preview(name, bytes.len() as u64, mime_type, kind, Some(bytes), page))
}

/// `localFilePreview(path, name, size, generation, maxBytes)`.
async fn local_preview(
    pages: &FilePreviewPages,
    path: PathBuf,
    name: &str,
    size: u64,
    generation: u64,
    max_bytes: Option<usize>,
) -> Result<Value, Failure> {
    let mime_type = attachment_mime_type_for_name(name);
    let limit = max_bytes.unwrap_or(FILE_BYTES).min(FILE_BYTES) as u64;
    let kind = if size > limit { "none" } else { preview_kind(name, mime_type) };
    if kind == "none" {
        return Ok(preview(name, size, mime_type, kind, None, None));
    }
    let visual = preview_pages::is_chat_visual_mime_type(mime_type);
    let (bytes, folder) = tokio::task::spawn_blocking(move || {
        let bytes = read_bounded(&path, FILE_BYTES, "error.attachment.previewTooLarge");
        let folder = if visual { preview_pages::page_folder(&path) } else { None };
        (bytes, folder)
    })
    .await
    .map_err(|error| Failure::plain(error.to_string()))?;
    let bytes = bytes?;
    let page = pages.add(mime_type, &bytes, generation, folder);
    Ok(preview(name, size, mime_type, kind, Some(&bytes), page))
}

/// `isWorkspaceDirectory` (`decodeWorkspaceDirectory`).
fn decode_workspace_directory(value: &Value) -> Result<Value, String> {
    let bounded = |field: &Value, maximum: usize| field.as_str().is_some_and(|text| utf16_len(text) <= maximum);
    let entry = |entry: &Value| {
        entry.is_object()
            && bounded(&entry["name"], 1_024)
            && bounded(&entry["path"], PATH)
            && matches!(entry["kind"].as_str(), Some("file" | "directory"))
            && entry["size"].is_number()
            && entry["modifiedAt"].is_number()
    };
    let fits = value.is_object()
        && bounded(&value["name"], 1_024)
        && bounded(&value["path"], PATH)
        && bounded(&value["root"], PATH)
        && (value["parentPath"].is_null() && value.get("parentPath").is_some() || bounded(&value["parentPath"], PATH))
        && value["entries"].as_array().is_some_and(|entries| entries.len() <= WORKSPACE_DIRECTORY_LIMIT && entries.iter().all(entry))
        && value["truncated"].is_boolean();
    if fits { Ok(value.clone()) } else { Err("Invalid workspace directory.".into()) }
}

/// `parseOpenSharedFile`: `{ path, action }`.
fn parse_open_shared(value: &Value) -> Checked<Value> {
    let record = inputs::object(value).ok_or("Invalid shared file request.")?;
    Ok(json!({ "path": require_string(record.get("path"), "path", PATH)?, "action": file_action(record.get("action"))? }))
}

/// `parseOpenAttachment`: `{ attachmentId, action, size? }` (`open`, `reveal` or `download`).
fn parse_open_attachment(value: &Value) -> Checked<Value> {
    let record = inputs::object(value).ok_or("Invalid attachment action.")?;
    let action = match record.get("action").and_then(Value::as_str) {
        Some(action @ ("open" | "reveal" | "download")) => action,
        _ => return Err("Invalid attachment action.".into()),
    };
    let size = match record.get("size") {
        None => None,
        Some(size) => Some(
            size.as_f64()
                .filter(|size| size.fract() == 0.0 && (0.0..=9_007_199_254_740_991.0).contains(size))
                .ok_or("Invalid attachment size.")?,
        ),
    };
    let mut parsed = json!({ "attachmentId": require_string(record.get("attachmentId"), "attachmentId", IDENTIFIER)?, "action": action });
    if let Some(size) = size {
        parsed["size"] = json!(size as i64);
    }
    Ok(parsed)
}

/// `parseDownloadAttachments`: 3 to 10 different attachments, `(id, name)`.
fn parse_download_attachments(value: &Value) -> Checked<Vec<(String, String)>> {
    let list = inputs::object(value)
        .and_then(|record| record.get("attachments"))
        .and_then(Value::as_array)
        .filter(|list| (3..=ATTACHMENTS).contains(&list.len()))
        .ok_or("Invalid attachment list.")?;
    let mut items = Vec::new();
    for item in list {
        let record = inputs::object(item).ok_or("Invalid attachment.")?;
        let id = require_string(record.get("id"), "attachmentId", IDENTIFIER)?;
        items.push((id, require_string(record.get("name"), "attachment name", ATTACHMENT_NAME)?));
    }
    let ids: std::collections::HashSet<&str> = items.iter().map(|(id, _)| id.as_str()).collect();
    if ids.len() != items.len() {
        return Err("Duplicate attachments.".into());
    }
    Ok(items)
}

/// Node's `extname(name)` of a file name: from the last dot, `""` when there is none or only dots before it.
fn node_extname(name: &str) -> &str {
    match name.rfind('.') {
        Some(dot) if !name[..dot].chars().all(|c| c == '.') => &name[dot..],
        _ => "",
    }
}

/// The archive's entry name of an attachment: its safe name (`attachment` when empty), made unique without regard to
/// case with ` (2)`, ` (3)`, ... before the extension (and never `__proto__`).
fn archive_name(name: &str, used: &mut std::collections::HashSet<String>) -> String {
    let safe = Some(safe_file_name(name)).filter(|name| !name.is_empty()).unwrap_or_else(|| "attachment".into());
    let extension = node_extname(&safe).to_owned();
    let stem = safe[..safe.len() - extension.len()].to_owned();
    let (mut unique, mut suffix) = (safe, 2);
    while used.contains(&unique.to_lowercase()) || unique == "__proto__" {
        unique = format!("{stem} ({suffix}){extension}");
        suffix += 1;
    }
    used.insert(unique.to_lowercase());
    unique
}

/// `zip(files, { level: 6 })` with the entries `./<name>`.
fn zip_entries(entries: Vec<(String, Vec<u8>)>) -> Result<Vec<u8>, Failure> {
    use std::io::Write;
    let failed = |error: &dyn std::fmt::Display| Failure::plain(error.to_string());
    let mut writer = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
    let options = zip::write::SimpleFileOptions::default()
        .compression_method(zip::CompressionMethod::Deflated)
        .compression_level(Some(6));
    for (name, bytes) in entries {
        writer.start_file(format!("./{name}"), options).map_err(|error| failed(&error))?;
        writer.write_all(&bytes).map_err(|error| failed(&error))?;
    }
    Ok(writer.finish().map_err(|error| failed(&error))?.into_inner())
}

/// `writeFile(temporary, archive, { mode: 0o600, flag: "wx" })`, `rename(temporary, destination)`, and the temporary
/// file removed in every case.
fn write_through_temporary(destination: &Path, bytes: &[u8]) -> std::io::Result<()> {
    use std::io::Write;
    let mut temporary = destination.as_os_str().to_owned();
    temporary.push(format!(".{}.tmp", uuid::Uuid::new_v4()));
    let temporary = PathBuf::from(temporary);
    let written = (|| {
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        options.open(&temporary)?.write_all(bytes)?;
        std::fs::rename(&temporary, destination)
    })();
    let _ = std::fs::remove_file(&temporary);
    written
}

/// What the `open` action of a local file does: `openPath`, `openOrRevealPath` or `shell.showItemInFolder`.
#[derive(Clone, Copy)]
enum Open {
    Directly,
    OrReveal,
    Reveal,
}

/// `error instanceof AttachmentDownloadStopped`.
fn is_download_stopped(error: &ServiceError) -> bool {
    use codebot_servers::files::{ATTACHMENT_DOWNLOAD_STOPPED, ATTACHMENT_DOWNLOAD_STOPPED_REFERENCE};
    error.reference.as_deref() == Some(ATTACHMENT_DOWNLOAD_STOPPED_REFERENCE) || error.message == ATTACHMENT_DOWNLOAD_STOPPED
}

/// `OPENABLE_ATTACHMENT_EXTENSIONS`.
const OPENABLE: &[&str] = &[
    "png", "jpg", "jpeg", "gif", "webp", "avif", "mp3", "mov", "m4a", "wav", "aac", "ogg", "oga", "opus", "flac", "mp4",
    "pdf", "docx", "odt", "rtf", "xlsx", "ods", "pptx", "odp", "eml", "txt", "md", "markdown", "csv", "log",
];

/// `isOpenableAttachmentName`.
fn is_openable_name(name: &str) -> bool {
    has_extension(name, OPENABLE)
}

/// Files and bundles that run code, change the system or start a program when the system opens them.
const RUNS_CODE: &[&str] = &[
    "app", "command", "sh", "bash", "zsh", "csh", "tool", "terminal", "scpt", "applescript", "workflow", "action",
    "jar", "py", "rb", "pl", "js", "exe", "bat", "cmd", "ps1", "msi", "desktop", "appimage", "run", "bin",
];

/// Folders that the system opens as one item (an app, an installer or plug-in bundle), not as a folder in Finder.
const BUNDLES: &[&str] = &["app", "pkg", "mpkg", "bundle", "plugin", "kext", "prefpane", "framework", "workflow", "action"];

fn runs_code_when_opened(path: &Path) -> bool {
    has_extension(&path.to_string_lossy(), RUNS_CODE)
}

fn is_bundle(path: &Path) -> bool {
    has_extension(&path.to_string_lossy(), BUNDLES)
}

/// The absolute path of a chat link as written: `/...`, `~/...` or `file:///...`; `None` for a relative path.
fn absolute_link_path(written: &str) -> Option<PathBuf> {
    let written = written.trim();
    let written = written
        .strip_prefix("file://localhost")
        .or_else(|| written.strip_prefix("file://"))
        .map_or(written, codebot_bridge::paths::file_link_path);
    let path = if let Some(rest) = written.strip_prefix("~/") {
        let home = if cfg!(windows) { std::env::var_os("USERPROFILE") } else { std::env::var_os("HOME") };
        PathBuf::from(home.filter(|home| !home.is_empty())?).join(rest)
    } else {
        PathBuf::from(written)
    };
    path.is_absolute().then_some(path)
}

/// A missing file fails with `error.attachment.unavailable`; another failure keeps its own text.
fn missing_or(other: fn(ServiceError) -> Failure) -> impl Fn(ServiceError) -> Failure {
    move |error| {
        if error.reference.as_deref() == Some("errno/ENOENT") {
            Failure::plain(source_text("error.attachment.unavailable", &[]))
        } else {
            other(error)
        }
    }
}

/// `isHtmlFileName`.
fn is_html_file_name(name: &str) -> bool {
    has_extension(name, &["html", "htm"])
}

/// `safeFileName(name)`: the last segment, without `<>:"|?*` and control characters, without trailing dots and spaces.
fn safe_file_name(name: &str) -> String {
    let last = name.replace('\\', "/").rsplit('/').next().unwrap_or_default().to_owned();
    let cleaned: String =
        last.chars().map(|c| if "<>:\"|?*".contains(c) || c.is_control() { '-' } else { c }).collect();
    cleaned.trim_end_matches(['.', ' ']).to_owned()
}

/// `.replace(/[^a-z0-9_-]/gi, "-")`.
fn non_word_to_dash(text: &str) -> String {
    text.chars().map(|c| if c.is_ascii_alphanumeric() || c == '_' || c == '-' { c } else { '-' }).collect()
}

/// The bytes of a `RemoteAttachment` (`bytes` in base64).
fn downloaded_bytes(downloaded: &Value) -> Result<Vec<u8>, Failure> {
    use base64::Engine;
    let text = downloaded["bytes"].as_str().ok_or_else(|| Failure::plain("Invalid attachment download."))?;
    base64::engine::general_purpose::STANDARD.decode(text).map_err(|error| Failure::plain(error.to_string()))
}

/// `mkdir(root, { recursive: true, mode: 0o700 })`.
fn private_folder(root: &Path) -> std::io::Result<()> {
    let mut builder = std::fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder.create(root)
}

/// `writeFile(path, bytes, { mode: 0o600 })`: a new file is made with mode 0600 (an existing one keeps its mode).
fn write_private(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    use std::io::Write;
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    options.open(path)?.write_all(bytes)
}

/// `chmod(path, 0o600)` (the remote cache).
fn make_private(path: &Path) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
    }
    #[cfg(not(unix))]
    let _ = path;
    Ok(())
}

/// `copyFile(source, target)`, with the source opened as the attachment reads open it ([`open_regular`]: a regular
/// file only, without waiting, so a FIFO or a device cannot block or fill the copy); no size limit, as in TS.
fn copy_regular(source: &Path, target: &Path) -> Result<(), Failure> {
    let io = |error: std::io::Error| Failure::plain(error.to_string());
    let mut file = open_regular(source, usize::MAX, "error.attachment.fileTooLarge")?;
    let permissions = file.metadata().map_err(io)?.permissions();
    let mut copy = std::fs::File::create(target).map_err(io)?;
    std::io::copy(&mut file, &mut copy).map_err(io)?;
    std::fs::set_permissions(target, permissions).map_err(io)
}

/// `SAVE_NAME_ATTEMPTS`.
const SAVE_NAME_ATTEMPTS: usize = 1000;

/// `copyFile(source, target, COPYFILE_EXCL)`: fails with `AlreadyExists` when the target is there.
fn copy_exclusive(source: &Path, target: &Path) -> std::io::Result<()> {
    let other = |failure: Failure| std::io::Error::other(failure.message);
    let mut file = open_regular(source, usize::MAX, "error.attachment.fileTooLarge").map_err(other)?;
    let permissions = file.metadata()?.permissions();
    let mut copy = std::fs::OpenOptions::new().write(true).create_new(true).open(target)?;
    std::io::copy(&mut file, &mut copy)?;
    std::fs::set_permissions(target, permissions)
}

/// `writeFile(path, bytes, { mode: 0o600, flag: "wx" })`.
fn write_new_private(target: &Path, bytes: &[u8]) -> std::io::Result<()> {
    use std::io::Write;
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    options.open(target)?.write_all(bytes)
}

/// Runs [`copy_regular`] off the async threads.
async fn copy_file(source: PathBuf, target: PathBuf) -> Result<(), Failure> {
    tokio::task::spawn_blocking(move || copy_regular(&source, &target))
        .await
        .map_err(|error| Failure::plain(error.to_string()))?
}

/// Runs file work off the async threads.
async fn blocking(work: impl FnOnce() -> std::io::Result<()> + Send + 'static) -> Result<(), Failure> {
    tokio::task::spawn_blocking(work)
        .await
        .map_err(|error| Failure::plain(error.to_string()))?
        .map_err(|error| Failure::plain(error.to_string()))
}

/// `decodeVoid`.
fn decode_void(value: &Value) -> Result<Value, String> {
    if value.is_null() { Ok(Value::Null) } else { Err("The remote server returned data.".into()) }
}

fn service_error(error: ServiceError) -> Failure {
    error.into()
}

/// The attachment channels of one app.
pub struct AttachmentChannels {
    services: AppServices,
    pages: Arc<FilePreviewPages>,
    /// The app's data folder (`app.getPath("userData")`): the root of the remote cache.
    user_data: PathBuf,
}

impl AttachmentChannels {
    pub fn new(services: AppServices, pages: Arc<FilePreviewPages>) -> Self {
        Self { services, pages, user_data: std::env::temp_dir().join("codebot-remote-cache") }
    }

    /// The data folder that holds the remote cache.
    pub fn with_user_data(mut self, user_data: PathBuf) -> Self {
        self.user_data = user_data;
        self
    }

    /// Answers one channel of [`METHODS`]; `None` for another name.
    pub async fn call(&self, method: &str, params: &Value) -> Option<Result<Value, Failure>> {
        if !METHODS.contains(&method) {
            return None;
        }
        Some(self.answer(method, params).await)
    }

    async fn answer(&self, method: &str, params: &Value) -> Result<Value, Failure> {
        let scoped = |parse: fn(&Value) -> Checked<Value>| inputs::agent_request(params, parse).map_err(Failure::plain);
        let agents = self.services.agents();
        match method {
            "agent:release-file-preview" => {
                let address = params.as_str().filter(|address| preview_pages::is_preview_page_url(address));
                self.pages.release(address.ok_or_else(|| Failure::plain("Invalid file preview page URL."))?);
                Ok(Value::Null)
            }
            "agent:add-preview-page" => {
                let html = params.as_str().filter(|html| utf16_len(html) <= CHAT_VISUAL_PAGE_LIMIT);
                let html = html.ok_or_else(|| Failure::plain("Invalid preview page."))?;
                Ok(json!(self.pages.add("text/html", html.as_bytes(), self.pages.generation(), None)))
            }
            "agent:import-attachments" | "agent:import-attachment-data" => {
                let parse = if method == "agent:import-attachments" { parse_import } else { parse_data };
                let (server, import) = inputs::agent_request(params, parse).map_err(Failure::plain)?;
                if server == LOCAL_SERVER_ID {
                    let data = import.data.iter().map(FileData::to_value).collect();
                    return Ok(json!(agents.prepare_imported_attachments(import.paths, data).await.map_err(service_error)?));
                }
                self.upload_imports(&server, import).await
            }
            "agent:choose-attachments" => {
                let (server, filter) = inputs::agent_request(params, parse_choose).map_err(Failure::plain)?;
                self.choose(&server, &filter).await
            }
            "agent:discard-draft-attachment" => {
                let (server, id) = scoped(|value| require_string(Some(value), "attachmentId", IDENTIFIER).map(Value::String))?;
                let id = id.as_str().unwrap_or_default();
                if server == LOCAL_SERVER_ID {
                    agents.discard_draft_attachment(id).await.map_err(service_error)?;
                    return Ok(Value::Null);
                }
                let route = format!("/v1/attachments/{}", encode_uri_component(id));
                let init = RemoteRequestInit { method: Some("DELETE".into()), body: None, timeout_ms: None };
                Ok(self.services.servers().request_decoded(&server, &route, init, decode_void).await?)
            }
            "agent:stop-attachment-download" => {
                let (server, id) = scoped(|value| require_string(Some(value), "attachmentId", IDENTIFIER).map(Value::String))?;
                if server != LOCAL_SERVER_ID {
                    self.services.servers().stop_attachment_download(id.as_str().unwrap_or_default(), &server).await;
                }
                Ok(Value::Null)
            }
            "agent:list-workspace-directory" => {
                let (server, parsed) = scoped(parse_workspace_file)?;
                let (agent, path) = (parsed["agentId"].as_str().unwrap_or_default(), parsed["path"].as_str().unwrap_or_default());
                if server == LOCAL_SERVER_ID {
                    return agents.list_local_workspace_directory(agent, path).await.map_err(service_error);
                }
                if !self.services.servers().supports_capability(&server, WORKSPACE_DIRECTORY_CAPABILITY).await {
                    return Err(Failure::plain(source_text("error.team.workspaceDirectoryUnsupported", &[])));
                }
                let body = json!({ "agentId": agent, "path": path });
                let init = RemoteRequestInit::post(body);
                Ok(self.services.servers().request_decoded(&server, WORKSPACE_DIRECTORY_ROUTE, init, decode_workspace_directory).await?)
            }
            "agent:preview-shared-file" => {
                let (server, parsed) = scoped(parse_preview_shared)?;
                let generation = self.pages.generation();
                let limit = parsed.get("maxBytes").and_then(Value::as_u64).map(|limit| limit as usize);
                let path = parsed["path"].as_str().unwrap_or_default();
                if server == LOCAL_SERVER_ID {
                    let file = agents.resolve_shared_file(path, false, true).await.map_err(service_error)?;
                    return self.local_preview(&file, generation, limit).await;
                }
                let (bytes, name) =
                    self.services.servers().download_shared_file(path, &server, limit.map(|limit| limit as u64)).await?;
                preview_from_bytes(&self.pages, &name, &bytes, generation)
            }
            "agent:preview-workspace-file" => {
                let (server, parsed) = scoped(parse_preview_workspace)?;
                let generation = self.pages.generation();
                let limit = parsed.get("maxBytes").and_then(Value::as_u64).map(|limit| limit as usize);
                let (agent, path) = (parsed["agentId"].as_str().unwrap_or_default(), parsed["path"].as_str().unwrap_or_default());
                let exact = parsed["exactPath"] == true;
                if server == LOCAL_SERVER_ID {
                    let file = agents.resolve_local_workspace_file(agent, path, exact).await.map_err(service_error)?;
                    return self.local_preview(&file, generation, limit).await;
                }
                let (bytes, name) = self
                    .services
                    .servers()
                    .download_workspace_file(agent, path, &server, limit.map(|limit| limit as u64), exact)
                    .await?;
                preview_from_bytes(&self.pages, &name, &bytes, generation)
            }
            "agent:open-shared-file" => {
                let (server, parsed) = scoped(parse_open_shared)?;
                let (path, action) = (parsed["path"].as_str().unwrap_or_default(), parsed["action"].as_str().unwrap_or("open"));
                if server == LOCAL_SERVER_ID && action == "open" {
                    // A shared file or folder opens with the default app (Finder for a folder).
                    let file = agents.resolve_shared_file(path, true, true).await.map_err(missing_or(service_error))?;
                    return self.open_link_target(Path::new(file["path"].as_str().unwrap_or_default())).await;
                }
                if server == LOCAL_SERVER_ID {
                    let file = agents.resolve_shared_file(path, action == "reveal", true).await.map_err(service_error)?;
                    let local = PathBuf::from(file["path"].as_str().unwrap_or_default());
                    let open = if is_html_file_name(&local.to_string_lossy()) { Open::Directly } else { Open::OrReveal };
                    return self.deliver_local(&local, file["name"].as_str().unwrap_or_default(), action, open).await;
                }
                let (bytes, name) = self.services.servers().download_shared_file(path, &server, None).await?;
                self.deliver_remote("remote-shared-files", &format!("{server}:{path}"), &name, bytes, action).await
            }
            "agent:open-workspace-file" => {
                let (server, parsed) = scoped(parse_workspace_file)?;
                let (agent, path) = (parsed["agentId"].as_str().unwrap_or_default(), parsed["path"].as_str().unwrap_or_default());
                let action = parsed["action"].as_str().unwrap_or("open");
                if server == LOCAL_SERVER_ID && action == "open" {
                    return match agents.resolve_local_workspace_file(agent, path, false).await {
                        Ok(file) => self.open_link_target(Path::new(file["path"].as_str().unwrap_or_default())).await,
                        // A folder in the agent's folders, or an item outside them.
                        Err(error) => match agents.list_local_workspace_directory(agent, path).await {
                            Ok(folder) => self.open_link_folder(&folder, path).await,
                            Err(_) => self.open_unresolved_link(path, missing_or(service_error)(error)).await,
                        },
                    };
                }
                if server == LOCAL_SERVER_ID {
                    let file = agents.resolve_local_workspace_file(agent, path, false).await.map_err(service_error)?;
                    let local = PathBuf::from(file["path"].as_str().unwrap_or_default());
                    let direct = file["insideWorkspace"] == true || is_html_file_name(&local.to_string_lossy());
                    let open = if direct { Open::Directly } else { Open::Reveal };
                    return self.deliver_local(&local, file["name"].as_str().unwrap_or_default(), action, open).await;
                }
                let (bytes, name) = self.services.servers().download_workspace_file(agent, path, &server, None, false).await?;
                let key = format!("{server}:{agent}:{path}");
                self.deliver_remote("remote-workspace-files", &key, &name, bytes, action).await
            }
            "agent:download-attachments" => {
                let (server, items) = inputs::agent_request(params, parse_download_attachments).map_err(Failure::plain)?;
                self.download_attachments(&server, items).await
            }
            "agent:open-attachment" => {
                let (server, parsed) = scoped(parse_open_attachment)?;
                self.open_attachment(&server, &parsed).await
            }
            _ => Err(Failure::plain(format!("Unknown attachment channel: {method}"))),
        }
    }

    fn shell(&self) -> Arc<dyn codebot_app_services::ShellEffects> {
        self.services.shell()
    }

    /// `openPath(path)`: the shell's error text fails the call (on Linux, where `xdg-open` failed,
    /// `error.attachment.noApp`).
    async fn open_path(&self, path: &Path) -> Result<(), Failure> {
        let error = self.shell().open_path(path).await.map_err(service_error)?;
        match error.is_empty() {
            true => Ok(()),
            false if cfg!(target_os = "linux") => Err(Failure::plain(source_text("error.attachment.noApp", &[]))),
            false => Err(Failure::plain(error)),
        }
    }

    /// A chat link to a file or folder in the agent's folders: it opens with the default app (an installer in
    /// Installer, a folder in Finder). A file that runs code when it opens asks first.
    async fn open_link_target(&self, path: &Path) -> Result<Value, Failure> {
        let exists = path.to_path_buf();
        if !tokio::task::spawn_blocking(move || exists.exists()).await.unwrap_or(false) {
            return Err(Failure::plain(source_text("error.attachment.unavailable", &[])));
        }
        if runs_code_when_opened(path) {
            return self.ask_then_open(path).await;
        }
        self.open_path(path).await?;
        Ok(Value::Null)
    }

    /// A chat link to a folder in the agent's folders (`folder` is its `WorkspaceDirectory`): Finder shows it.
    async fn open_link_folder(&self, folder: &Value, written: &str) -> Result<Value, Failure> {
        let relative = written.trim().trim_start_matches("./");
        let relative = codebot_servers::urls::decode_uri_component(relative).unwrap_or_else(|| relative.to_owned());
        let path = absolute_link_path(written)
            .unwrap_or_else(|| PathBuf::from(folder["root"].as_str().unwrap_or_default()).join(relative));
        if is_bundle(&path) {
            return self.ask_then_open(&path).await;
        }
        self.open_path(&path).await?;
        Ok(Value::Null)
    }

    /// A chat link that the agent's folders do not hold (W-17 refuses it): a plain folder opens in Finder, which
    /// shows it and runs nothing. A file, or an app or installer bundle, opens only after the user agrees in a
    /// native dialog that the renderer cannot answer. A missing item fails with a clear text.
    async fn open_unresolved_link(&self, written: &str, refused: Failure) -> Result<Value, Failure> {
        let Some(path) = absolute_link_path(written) else { return Err(refused) };
        let checked = path.clone();
        let metadata = tokio::task::spawn_blocking(move || std::fs::metadata(checked)).await.ok().and_then(Result::ok);
        let Some(metadata) = metadata else {
            return Err(Failure::plain(source_text("error.attachment.unavailable", &[])));
        };
        if metadata.is_dir() && !is_bundle(&path) {
            self.open_path(&path).await?;
            return Ok(Value::Null);
        }
        self.ask_then_open(&path).await
    }

    /// The native dialog: Open, Show in Finder, Cancel.
    async fn ask_then_open(&self, path: &Path) -> Result<Value, Failure> {
        let text = path.to_string_lossy().into_owned();
        let name = basename(&text);
        let options = json!({
            "type": "warning",
            "message": source_text("dialog.openLinkedFile.message", &[("name", &name)]),
            "detail": source_text("dialog.openLinkedFile.detail", &[("path", &text)]),
            "buttons": [
                source_text("dialog.openLinkedFile.open", &[]),
                source_text("dialog.openLinkedFile.reveal", &[]),
                source_text("dialog.openLinkedFile.cancel", &[]),
            ],
            "cancelId": 2,
        });
        let answer = self.shell().show_message_box(options).await.map_err(service_error)?;
        match answer["response"].as_u64() {
            Some(0) => self.open_path(path).await?,
            Some(1) => self.shell().show_item_in_folder(path).await.map_err(service_error)?,
            _ => {}
        }
        Ok(Value::Null)
    }

    /// `openOrRevealPath(path)`: open what the system can show, else show it in its folder.
    async fn open_or_reveal(&self, path: &Path) -> Result<(), Failure> {
        if is_openable_name(&path.to_string_lossy()) {
            self.open_path(path).await
        } else {
            self.shell().show_item_in_folder(path).await.map_err(service_error)
        }
    }

    /// `chooseSavePath(mainWindow, translate, suggestedName)`.
    async fn choose_save_path(&self, suggested: &str) -> Result<Option<PathBuf>, Failure> {
        let extension = Path::new(suggested).extension().map(|ext| ext.to_string_lossy().to_lowercase()).unwrap_or_default();
        let default_path = self.shell().downloads_folder().map_or_else(|| PathBuf::from(suggested), |folder| folder.join(suggested));
        let options = json!({
            "defaultPath": default_path,
            "filters": [{
                "name": source_text("dialog.filter.attachment", &[]),
                "extensions": if extension.is_empty() { vec!["*".to_owned()] } else { vec![extension] },
            }],
            "showsTagField": false,
        });
        let chosen = self.shell().show_save_dialog(options).await.map_err(service_error)?;
        let path = chosen["filePath"].as_str().filter(|path| chosen["canceled"] != true && !path.is_empty());
        Ok(path.map(PathBuf::from))
    }

    /// `deliverLocalFile(path, name, action, open)`; `open` is what the caller's `open` does.
    async fn deliver_local(&self, path: &Path, name: &str, action: &str, open: Open) -> Result<Value, Failure> {
        match action {
            "reveal" => self.shell().show_item_in_folder(path).await.map_err(service_error)?,
            "download" => {
                let suggested = Some(basename(name)).filter(|name| !name.is_empty()).unwrap_or_else(|| basename(&path.to_string_lossy()));
                if let Some(target) = self.choose_save_path(&suggested).await? {
                    let source = path.to_owned();
                    copy_file(source, target).await?;
                }
            }
            _ => match open {
                Open::Directly => self.open_path(path).await?,
                Open::OrReveal => self.open_or_reveal(path).await?,
                Open::Reveal => self.shell().show_item_in_folder(path).await.map_err(service_error)?,
            },
        }
        Ok(Value::Null)
    }

    /// `deliverRemoteFile(directory, cacheKey, downloaded, action)`.
    async fn deliver_remote(&self, directory: &str, key: &str, name: &str, bytes: Vec<u8>, action: &str) -> Result<Value, Failure> {
        if action == "download" {
            let suggested = Some(basename(name)).filter(|name| !name.is_empty()).unwrap_or_else(|| "file".to_owned());
            if let Some(target) = self.choose_save_path(&suggested).await? {
                blocking(move || write_private(&target, &bytes)).await?;
            }
            return Ok(Value::Null);
        }
        let cached = self.cache_remote_file(directory, key, name, bytes).await?;
        if action == "reveal" {
            self.shell().show_item_in_folder(&cached).await.map_err(service_error)?;
        } else {
            self.open_or_reveal(&cached).await?;
        }
        Ok(Value::Null)
    }

    /// `cacheRemoteFile(directory, cacheKeyInput, downloaded)`: `<data>/<directory>/<sha256(key)>-<safe name>`.
    async fn cache_remote_file(&self, directory: &str, key: &str, name: &str, bytes: Vec<u8>) -> Result<PathBuf, Failure> {
        let root = self.user_data.join(directory);
        let safe = Some(safe_file_name(name)).filter(|name| !name.is_empty()).unwrap_or_else(|| "file".to_owned());
        let target = root.join(format!("{}-{safe}", codebot_runtime::thread_lifecycle::ctx::sha256_hex(key)));
        let written = target.clone();
        blocking(move || {
            private_folder(&root)?;
            write_private(&written, &bytes)?;
            make_private(&written)
        })
        .await?;
        Ok(target)
    }

    /// `saveAttachmentArchive(input, chooseDestination, readAttachment)`: nothing when the dialog is canceled.
    async fn download_attachments(&self, server: &str, items: Vec<(String, String)>) -> Result<Value, Failure> {
        let Some(destination) = self.choose_save_path("attachments.zip").await? else { return Ok(Value::Null) };
        let mut entries = Vec::new();
        let mut used = std::collections::HashSet::new();
        let mut total = 0;
        for (id, name) in items {
            let bytes = self.archive_bytes(server, &id).await?;
            total += bytes.len();
            if bytes.len() > FILE_BYTES {
                return Err(Failure::plain(source_text("error.attachment.fileTooLarge", &[])));
            }
            if total > TOTAL_BYTES {
                return Err(Failure::plain(source_text("error.attachment.totalTooLarge", &[])));
            }
            entries.push((archive_name(&name, &mut used), bytes));
        }
        let archive = tokio::task::spawn_blocking(move || zip_entries(entries))
            .await
            .map_err(|error| Failure::plain(error.to_string()))??;
        blocking(move || write_through_temporary(&destination, &archive)).await?;
        Ok(Value::Null)
    }

    /// The `readAttachment` of the archive: the local file (`error.attachment.notFound` when unknown, read as
    /// [`read_bounded`]) or the remote download.
    async fn archive_bytes(&self, server: &str, id: &str) -> Result<Vec<u8>, Failure> {
        if server != LOCAL_SERVER_ID {
            let downloaded = self.services.servers().download_attachment(id, server, Value::Null).await?;
            return downloaded_bytes(&downloaded);
        }
        let attachment = self.services.agents().resolve_attachment(id).await.map_err(service_error)?;
        let attachment = attachment.ok_or_else(|| Failure::plain(source_text("error.attachment.notFound", &[])))?;
        let path = PathBuf::from(attachment["path"].as_str().unwrap_or_default());
        tokio::task::spawn_blocking(move || read_bounded(&path, FILE_BYTES, "error.attachment.fileTooLarge"))
            .await
            .map_err(|error| Failure::plain(error.to_string()))?
    }

    /// `openAttachmentForServer(deps, serverId, input)` (the channel's actions: open, reveal, download).
    async fn open_attachment(&self, server: &str, input: &Value) -> Result<Value, Failure> {
        let id = input["attachmentId"].as_str().unwrap_or_default();
        let action = input["action"].as_str().unwrap_or("open");
        if server == LOCAL_SERVER_ID {
            let attachment = self.services.agents().resolve_attachment(id).await.map_err(service_error)?;
            let attachment = attachment.ok_or_else(|| Failure::plain(source_text("error.attachment.unavailable", &[])))?;
            let path = PathBuf::from(attachment["path"].as_str().unwrap_or_default());
            let name = attachment["name"].as_str().unwrap_or_default();
            if action == "download" {
                let safe_id = Some(non_word_to_dash(&basename(id))).filter(|id| !id.is_empty()).unwrap_or_else(|| "attachment".into());
                let suggested = Some(basename(name)).filter(|name| !name.is_empty()).unwrap_or_else(|| format!("attachment-{safe_id}"));
                if let Some(target) = self.choose_save_path(&suggested).await? {
                    copy_file(path, target).await?;
                }
                return Ok(Value::Null);
            }
            if action == "reveal" {
                self.shell().show_item_in_folder(&path).await.map_err(service_error)?;
            } else if is_html_file_name(&path.to_string_lossy()) {
                self.open_path(&path).await?;
            } else {
                self.open_or_reveal(&path).await?;
            }
            return Ok(Value::Null);
        }
        let mut options = json!({ "preview": false });
        if let Some(size) = input.get("size") {
            options["size"] = size.clone();
        }
        let downloaded = match self.services.servers().download_attachment(id, server, options).await {
            Ok(downloaded) => downloaded,
            Err(error) if is_download_stopped(&error) => return Ok(Value::Null),
            Err(error) => return Err(error.into()),
        };
        let bytes = downloaded_bytes(&downloaded)?;
        let name = Some(basename(downloaded["name"].as_str().unwrap_or_default()))
            .filter(|name| !name.is_empty())
            .unwrap_or_else(|| format!("attachment-{id}"));
        self.deliver_remote("remote-attachments", &format!("{server}:{id}"), &name, bytes, action).await
    }

    /// `openAttachmentForServer` as `storage:open-file` calls it: the four actions, `save` too (the file goes to the
    /// Downloads folder without a dialog, under a free name).
    pub async fn open_stored_file(&self, server: &str, id: &str, action: &str) -> Result<Value, Failure> {
        if action != "save" {
            return self.open_attachment(server, &json!({ "attachmentId": id, "action": action })).await;
        }
        if server == LOCAL_SERVER_ID {
            let attachment = self.services.agents().resolve_attachment(id).await.map_err(service_error)?;
            let attachment = attachment.ok_or_else(|| Failure::plain(source_text("error.attachment.unavailable", &[])))?;
            let source = PathBuf::from(attachment["path"].as_str().unwrap_or_default());
            let name = attachment["name"].as_str().unwrap_or_default().to_owned();
            self.save_in_downloads(&name, move |target| copy_exclusive(&source, target)).await?;
            return Ok(Value::Null);
        }
        let downloaded = self.services.servers().download_attachment(id, server, json!({ "preview": false })).await?;
        let bytes = downloaded_bytes(&downloaded)?;
        let name = Some(basename(downloaded["name"].as_str().unwrap_or_default()))
            .filter(|name| !name.is_empty())
            .unwrap_or_else(|| format!("attachment-{id}"));
        self.save_in_downloads(&name, move |target| write_new_private(target, &bytes)).await?;
        Ok(Value::Null)
    }

    /// `saveInDownloads(name, write)`: `name`, then `stem (2).ext`, `stem (3).ext` ... while the file exists.
    async fn save_in_downloads(
        &self,
        name: &str,
        write: impl Fn(&Path) -> std::io::Result<()> + Send + 'static,
    ) -> Result<(), Failure> {
        let folder = self.shell().downloads_folder().ok_or_else(|| Failure::plain("Downloads folder is unavailable."))?;
        let safe = Some(safe_file_name(name)).filter(|name| !name.is_empty()).unwrap_or_else(|| "attachment".to_owned());
        blocking(move || {
            let (stem, extension) = match Path::new(&safe).extension() {
                Some(extension) => {
                    let extension = format!(".{}", extension.to_string_lossy());
                    (safe[..safe.len() - extension.len()].to_owned(), extension)
                }
                None => (safe.clone(), String::new()),
            };
            for attempt in 1..=SAVE_NAME_ATTEMPTS {
                let file = if attempt == 1 { safe.clone() } else { format!("{stem} ({attempt}){extension}") };
                match write(&folder.join(file)) {
                    Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists && attempt < SAVE_NAME_ATTEMPTS => {}
                    other => return other,
                }
            }
            Ok(())
        })
        .await
    }

    /// The preview of a resolved local file (`{ path, name, size }`).
    async fn local_preview(&self, file: &Value, generation: u64, limit: Option<usize>) -> Result<Value, Failure> {
        let path = PathBuf::from(file["path"].as_str().unwrap_or_default());
        let name = file["name"].as_str().unwrap_or_default();
        let size = file["size"].as_f64().unwrap_or_default().max(0.0) as u64;
        local_preview(&self.pages, path, name, size, generation, limit).await
    }

    async fn supports(&self, server: &str, capability: &str) -> bool {
        server == LOCAL_SERVER_ID || self.services.servers().supports_capability(server, capability).await
    }

    /// `chooseAttachments`: the open dialog with the filter of what the server takes, then the chosen files.
    async fn choose(&self, server: &str, filter: &str) -> Result<Value, Failure> {
        let mut options = json!({ "properties": ["openFile", "multiSelections"] });
        if filter == "images" {
            options["filters"] = json!([{ "name": source_text("dialog.filter.images", &[]), "extensions": IMAGE }]);
        } else if !self.supports(server, ANY_FILE_CAPABILITY).await {
            let extensions = supported_extensions(
                self.supports(server, EML_CAPABILITY).await,
                self.supports(server, MEDIA_CAPABILITY).await,
                self.supports(server, ZIP_CAPABILITY).await,
                self.supports(server, MP4_CAPABILITY).await,
                self.supports(server, SVG_CAPABILITY).await,
            );
            options["filters"] = json!([{ "name": source_text("dialog.filter.supportedFiles", &[]), "extensions": extensions }]);
        }
        let chosen = self.services.shell().show_open_dialog(options).await.map_err(service_error)?;
        if chosen["canceled"] == true {
            return Ok(json!([]));
        }
        let paths: Vec<String> =
            chosen["filePaths"].as_array().into_iter().flatten().filter_map(|path| path.as_str().map(str::to_owned)).collect();
        if server == LOCAL_SERVER_ID {
            return Ok(json!(self.services.agents().prepare_attachments(paths).await.map_err(service_error)?));
        }
        if paths.len() > ATTACHMENTS {
            return Err(Failure::plain(too_many()));
        }
        self.assert_support(server, &paths.iter().map(|path| basename(path)).collect::<Vec<_>>()).await?;
        let files = read_files(paths).await?;
        self.upload(server, files, None).await
    }

    /// `uploadRemoteImports`.
    async fn upload_imports(&self, server: &str, import: Import) -> Result<Value, Failure> {
        if import.paths.len() + import.data.len() > ATTACHMENTS {
            return Err(Failure::plain(too_many()));
        }
        let names: Vec<String> =
            import.paths.iter().map(|path| basename(path)).chain(import.data.iter().map(|item| basename(&item.name))).collect();
        self.assert_support(server, &names).await?;
        let mut files = read_files(import.paths).await?;
        files.extend(import.data.into_iter().map(|item| FileData { name: basename(&item.name), ..item }));
        self.upload(server, files, import.request_id).await
    }

    /// `uploadRemoteFiles`: the size limits, then every file at once (the progress id only for a single file).
    async fn upload(&self, server: &str, files: Vec<FileData>, request_id: Option<String>) -> Result<Value, Failure> {
        if files.iter().any(|file| file.bytes.len() > FILE_BYTES) {
            return Err(Failure::plain(source_text("error.attachment.fileTooLarge", &[])));
        }
        if files.iter().map(|file| file.bytes.len()).sum::<usize>() > TOTAL_BYTES {
            return Err(Failure::plain(source_text("error.attachment.totalTooLarge", &[])));
        }
        let progress = if files.len() == 1 { request_id } else { None };
        let uploads: Vec<_> = files
            .into_iter()
            .map(|file| {
                let (servers, server, progress) = (self.services.servers(), server.to_owned(), progress.clone());
                tokio::spawn(async move {
                    servers.upload_attachment(&file.name, &file.mime_type, file.bytes, &server, progress.as_deref()).await
                })
            })
            .collect();
        let mut summaries = Vec::with_capacity(uploads.len());
        for upload in uploads {
            summaries.push(upload.await.map_err(|error| Failure::plain(error.to_string()))??);
        }
        Ok(Value::Array(summaries))
    }

    /// `assertRemoteAttachmentSupport(remoteServers, serverId, names)`.
    async fn assert_support(&self, server: &str, names: &[String]) -> Result<(), Failure> {
        if !self.supports(server, ANY_FILE_CAPABILITY).await
            && let Some(name) = names.iter().find(|name| !is_supported_attachment_name(name))
        {
            return Err(Failure::plain(format!(
                "{name} is not supported. Attach {SUPPORTED_DESCRIPTION}. For other audio or video formats, export as MP3, MOV, or MP4, or attach a text transcript."
            )));
        }
        let checks: [(&[&str], &str, &str); 4] = [
            (MEDIA, MEDIA_CAPABILITY, "error.attachment.mediaUnsupported"),
            (ARCHIVE, ZIP_CAPABILITY, "error.attachment.zipUnsupported"),
            (MP4, MP4_CAPABILITY, "error.attachment.mp4Unsupported"),
            (SVG, SVG_CAPABILITY, "error.attachment.svgUnsupported"),
        ];
        for (extensions, capability, text) in checks {
            if names.iter().any(|name| has_extension(name, extensions)) && !self.supports(server, capability).await {
                return Err(Failure::plain(source_text(text, &[])));
            }
        }
        if names.iter().any(|name| has_extension(name, &["eml"])) && !self.supports(server, EML_CAPABILITY).await {
            return Err(Failure::plain(source_text("error.attachment.emlUnsupported", &[])));
        }
        Ok(())
    }
}

/// The checks of a file to read: a regular file (a directory gives Node's `EISDIR` text, a FIFO, socket or device
/// `error.attachment.unavailable`) of at most `limit` bytes (else the text `too_large`).
fn check_regular(metadata: &std::fs::Metadata, limit: usize, too_large: &str) -> Result<(), Failure> {
    if metadata.is_dir() {
        return Err(Failure::plain("EISDIR: illegal operation on a directory, read"));
    }
    if !metadata.is_file() {
        return Err(Failure::plain(source_text("error.attachment.unavailable", &[])));
    }
    if metadata.len() > limit as u64 {
        return Err(Failure::plain(source_text(too_large, &[])));
    }
    Ok(())
}

/// Opens `path` without waiting (`O_NONBLOCK` on Unix, so a FIFO put in place of a checked file cannot block the
/// open), then checks the opened handle with [`check_regular`] before anything is read.
fn open_regular(path: &Path, limit: usize, too_large: &str) -> Result<std::fs::File, Failure> {
    let io = |error: std::io::Error| Failure::plain(error.to_string());
    let mut options = std::fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NONBLOCK);
    }
    let file = options.open(path).map_err(io)?;
    check_regular(&file.metadata().map_err(io)?, limit, too_large)?;
    Ok(file)
}

/// Reads one file of at most `limit` bytes. The TypeScript handlers `readFile` the path and check the size after;
/// here the path is checked ([`check_regular`]), opened without waiting and checked again ([`open_regular`]), and
/// the read stops at `limit + 1` bytes, so a file that grows meanwhile cannot make a larger allocation.
pub(super) fn read_bounded(path: &Path, limit: usize, too_large: &str) -> Result<Vec<u8>, Failure> {
    use std::io::Read;
    let io = |error: std::io::Error| Failure::plain(error.to_string());
    check_regular(&std::fs::metadata(path).map_err(io)?, limit, too_large)?;
    let file = open_regular(path, limit, too_large)?;
    let mut bytes = Vec::new();
    file.take(limit as u64 + 1).read_to_end(&mut bytes).map_err(io)?;
    if bytes.len() > limit {
        return Err(Failure::plain(source_text(too_large, &[])));
    }
    Ok(bytes)
}

/// Reads the chosen files (`{ name: basename(path), mimeType: mimeTypeForName(path), bytes }`), each with
/// [`read_bounded`] (the upload limit of one file).
async fn read_files(paths: Vec<String>) -> Result<Vec<FileData>, Failure> {
    tokio::task::spawn_blocking(move || {
        paths
            .iter()
            .map(|path| {
                let bytes = read_bounded(Path::new(path), FILE_BYTES, "error.attachment.fileTooLarge")?;
                Ok(FileData { name: basename(path), mime_type: attachment_mime_type_for_name(path).to_owned(), bytes })
            })
            .collect()
    })
    .await
    .map_err(|error| Failure::plain(error.to_string()))?
}

#[cfg(test)]
mod tests {
    use super::*;
    use async_trait::async_trait;
    use codebot_app_services::{RemoteServers, ShellEffects};
    use std::sync::Mutex;

    #[derive(Default)]
    struct Remote {
        capabilities: Vec<&'static str>,
        uploads: Mutex<Vec<(String, String, usize, Option<String>)>>,
        requests: Mutex<Vec<(String, Option<String>, Option<Value>)>>,
    }

    #[async_trait]
    impl RemoteServers for Remote {
        async fn supports_capability(&self, _server: &str, capability: &str) -> bool {
            self.capabilities.contains(&capability)
        }
        async fn request(&self, _server: &str, path: &str, init: RemoteRequestInit) -> Result<Value, ServiceError> {
            self.requests.lock().unwrap().push((path.to_owned(), init.method, init.body));
            Ok(Value::Null)
        }
        async fn upload_attachment(
            &self,
            name: &str,
            mime_type: &str,
            bytes: Vec<u8>,
            _server: &str,
            request_id: Option<&str>,
        ) -> Result<Value, ServiceError> {
            self.uploads.lock().unwrap().push((name.into(), mime_type.into(), bytes.len(), request_id.map(str::to_owned)));
            Ok(json!({ "id": name }))
        }
        async fn download_shared_file(
            &self,
            path: &str,
            _server: &str,
            _max: Option<u64>,
        ) -> Result<(Vec<u8>, String), ServiceError> {
            Ok((b"<p>hi</p>".to_vec(), path.to_owned()))
        }
    }

    struct Dialog(Value, Mutex<Vec<Value>>);

    #[async_trait]
    impl ShellEffects for Dialog {
        async fn show_open_dialog(&self, options: Value) -> Result<Value, ServiceError> {
            self.1.lock().unwrap().push(options);
            Ok(self.0.clone())
        }
    }

    fn setup(remote: Remote) -> (AttachmentChannels, Arc<Remote>) {
        let services = AppServices::default();
        let remote = Arc::new(remote);
        services.install_servers(remote.clone());
        (AttachmentChannels::new(services, Arc::new(FilePreviewPages::default())), remote)
    }

    async fn call(channels: &AttachmentChannels, method: &str, payload: Value) -> Result<Value, Failure> {
        channels.call(method, &json!({ "serverId": "s1", "payload": payload })).await.unwrap()
    }

    #[test]
    fn imports_are_checked_as_typescript_checks_them() {
        let data = json!([{ "name": "a.txt", "mimeType": "text/plain", "bytes": [104, 105] }]);
        let parsed = parse_data(&data).unwrap();
        assert_eq!(parsed.data[0].bytes, b"hi");
        // The shell's shim sends a pasted image's bytes as `{"$bytes": base64}`.
        let wire = json!([{ "name": "pasted.png", "mimeType": "image/png", "bytes": { "$bytes": "aGk=" } }]);
        assert_eq!(parse_data(&wire).unwrap().data[0].bytes, b"hi");
        assert_eq!(parse_import(&json!({ "paths": [], "data": wire })).unwrap().data[0].bytes, b"hi");
        assert_eq!(parse_data(&json!([{ "name": "a", "mimeType": "t", "bytes": [256] }])).unwrap_err(), "Invalid attachment data.");
        let many = json!({ "paths": vec!["/a"; 11], "data": [] });
        assert_eq!(parse_import(&many).unwrap_err(), "Choose at most 10 files.");
        assert_eq!(parse_import(&json!({ "paths": [""], "data": [] })).unwrap_err(), "Invalid attachment path.");
        let unread = |sizes: Value| parse_import(&json!({ "paths": [], "data": [], "unreadSizes": sizes })).unwrap_err();
        assert_eq!(unread(json!(vec![1; 11])), "Choose at most 10 files.");
        assert_eq!(unread(json!([1, FILE_BYTES + 1])), "A file exceeds the 100 MB limit.");
        assert_eq!(unread(json!([FILE_BYTES, FILE_BYTES, FILE_BYTES])), "Attachments exceed the 250 MB total limit.");
        assert_eq!(unread(json!([1])), "Invalid attachment import.");
        assert_eq!(parse_choose(&json!({ "filter": "x" })).unwrap_err(), "Invalid attachment picker filter.");
        assert_eq!(max_bytes(Some(&json!(0))).unwrap_err(), "Invalid preview size limit.");
        let workspace = parse_preview_workspace(&json!({ "agentId": "a1", "path": "p", "exactPath": false })).unwrap();
        assert_eq!(workspace, json!({ "agentId": "a1", "path": "p", "action": "open" }));
    }

    #[test]
    fn previews_have_a_kind_and_html_gets_a_page() {
        assert_eq!(preview_kind("Notes.MD", "text/plain"), "markdown");
        assert_eq!(preview_kind("a.png", "image/png"), "image");
        assert_eq!(preview_kind("a.bin", "application/octet-stream"), "none");
        let pages = FilePreviewPages::default();
        let page = preview_from_bytes(&pages, "a.html", b"<p>", 0).unwrap();
        assert_eq!(page["previewKind"], "text");
        assert_eq!(page["bytes"], json!({ "$bytes": "PHA+" }));
        assert!(preview_pages::is_preview_page_url(page["pageUrl"].as_str().unwrap()));
        let none = preview_from_bytes(&pages, "a.bin", b"x", 0).unwrap();
        assert_eq!(none, json!({ "name": "a.bin", "size": 1, "mimeType": "application/octet-stream", "previewKind": "none", "bytes": null }));
    }

    #[tokio::test]
    async fn remote_imports_need_the_server_support_and_upload_every_file() {
        let (channels, remote) = setup(Remote::default());
        let svg = json!({ "paths": [], "data": [{ "name": "x.svg", "mimeType": "image/svg+xml", "bytes": [1] }] });
        let refused = call(&channels, "agent:import-attachments", svg).await.unwrap_err();
        assert_eq!(refused.message, source_text("error.attachment.svgUnsupported", &[]));
        let odd = json!([{ "name": "x.weird", "mimeType": "a/b", "bytes": [1] }]);
        assert!(call(&channels, "agent:import-attachment-data", odd).await.unwrap_err().message.starts_with("x.weird is not supported."));
        let one = json!({ "paths": [], "data": [{ "name": "dir/a.txt", "mimeType": "text/plain", "bytes": [1, 2] }], "requestId": "r1" });
        assert_eq!(call(&channels, "agent:import-attachments", one).await.unwrap(), json!([{ "id": "a.txt" }]));
        assert_eq!(remote.uploads.lock().unwrap()[0], ("a.txt".into(), "text/plain".into(), 2, Some("r1".into())));
    }

    #[test]
    fn only_regular_files_within_the_limit_are_read() {
        let folder = tempfile::tempdir().unwrap();
        let file = folder.path().join("a.txt");
        std::fs::write(&file, b"hello").unwrap();
        assert_eq!(read_bounded(&file, 5, "error.attachment.fileTooLarge").unwrap(), b"hello");
        let big = read_bounded(&file, 4, "error.attachment.fileTooLarge").unwrap_err();
        assert_eq!(big.message, "A file exceeds the 100 MB limit.");
        let directory = read_bounded(folder.path(), 5, "error.attachment.fileTooLarge").unwrap_err();
        assert_eq!(directory.message, "EISDIR: illegal operation on a directory, read");
        #[cfg(unix)]
        {
            let device = read_bounded(Path::new("/dev/zero"), 5, "error.attachment.fileTooLarge").unwrap_err();
            assert_eq!(device.message, "This file is no longer available.");
            let fifo = folder.path().join("pipe");
            let made = std::process::Command::new("mkfifo").arg(&fifo).status().is_ok_and(|status| status.success());
            if made {
                let refused = read_bounded(&fifo, 5, "error.attachment.fileTooLarge").unwrap_err();
                assert_eq!(refused.message, "This file is no longer available.");
            }
        }
    }

    /// A checked file swapped for a FIFO before the open: the open does not wait for a writer, and the handle is
    /// refused.
    #[cfg(unix)]
    #[test]
    fn a_file_swapped_for_a_fifo_is_refused_without_blocking() {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("a.txt");
        std::fs::write(&path, b"hello").unwrap();
        check_regular(&std::fs::metadata(&path).unwrap(), 5, "error.attachment.fileTooLarge").unwrap();
        std::fs::remove_file(&path).unwrap();
        assert!(std::process::Command::new("mkfifo").arg(&path).status().unwrap().success());
        let (sender, receiver) = std::sync::mpsc::channel();
        let opened = path.clone();
        std::thread::spawn(move || {
            let _ = sender.send(open_regular(&opened, 5, "error.attachment.fileTooLarge").map(|_| ()));
        });
        let refused = receiver.recv_timeout(std::time::Duration::from_secs(5)).expect("the open does not block");
        assert_eq!(refused.unwrap_err().message, "This file is no longer available.");
    }

    /// Values recorded from the TypeScript expressions (`$OBC/data/revbd/ts-open-parity.ts`, bun, 2026-12-10).
    #[test]
    fn cache_names_and_open_rules_match_typescript() {
        let key = |text: &str| codebot_runtime::thread_lifecycle::ctx::sha256_hex(text);
        assert_eq!(key("s1:docs/a.txt"), "804906250b40c89353adda8b5efa57eb0b630c7338d831cbbf666f68109cb095");
        assert_eq!(key("s1:a1:src/x.md"), "55ddfcd347ad805688006531bb715d95ba836b632f8212d7cb63cda2db7ebda9");
        let safe: Vec<String> =
            ["docs/a.txt", "a\\b<c>:d.txt. ", "x\u{7}y\u{9f}.md", "...", "", "dir/"].iter().map(|n| safe_file_name(n)).collect();
        assert_eq!(safe, ["a.txt", "b-c--d.txt", "x-y-.md", "", "", ""]);
        let openable: Vec<bool> = ["a.TXT", "a.html", "a.bin", "a.", ".md", "x/y.flac"].iter().map(|n| is_openable_name(n)).collect();
        assert_eq!(openable, [true, false, false, false, true, true]);
        assert_eq!([is_html_file_name("a.HTM"), is_html_file_name("a.html.txt")], [true, false]);
        assert_eq!([non_word_to_dash(&basename("../x y")), non_word_to_dash("ok_id-1")], ["x-y", "ok_id-1"]);
        let size = |value: Value| parse_open_attachment(&value);
        assert_eq!(size(json!({ "attachmentId": "a", "action": "save" })).unwrap_err(), "Invalid attachment action.");
        assert_eq!(size(json!({ "attachmentId": "a", "action": "open", "size": 1.5 })).unwrap_err(), "Invalid attachment size.");
        assert_eq!(size(json!({ "attachmentId": "a", "action": "open", "size": null })).unwrap_err(), "Invalid attachment size.");
        assert_eq!(size(json!({ "action": "open" })).unwrap_err(), "attachmentId is required.");
        assert_eq!(size(json!({ "attachmentId": "a", "action": "reveal", "size": 3 })).unwrap(), json!({ "attachmentId": "a", "action": "reveal", "size": 3 }));
        assert_eq!(parse_open_shared(&json!({ "path": "p", "action": "x" })).unwrap_err(), "Invalid file action.");
    }

    /// The shell of the open channels: records what it was asked, answers the save dialog with `save`.
    #[derive(Default)]
    struct Opener {
        calls: Mutex<Vec<(String, Value)>>,
        save: Option<PathBuf>,
        open_error: String,
    }

    #[async_trait]
    impl ShellEffects for Opener {
        async fn show_save_dialog(&self, options: Value) -> Result<Value, ServiceError> {
            self.calls.lock().unwrap().push(("save".into(), options));
            Ok(match &self.save {
                Some(path) => json!({ "canceled": false, "filePath": path }),
                None => json!({ "canceled": true }),
            })
        }
        async fn open_path(&self, path: &Path) -> Result<String, ServiceError> {
            self.calls.lock().unwrap().push(("open".into(), json!(path)));
            Ok(self.open_error.clone())
        }
        async fn show_item_in_folder(&self, path: &Path) -> Result<(), ServiceError> {
            self.calls.lock().unwrap().push(("reveal".into(), json!(path)));
            Ok(())
        }
        fn downloads_folder(&self) -> Option<PathBuf> {
            Some(PathBuf::from("/Downloads"))
        }
    }

    struct Downloads;

    #[async_trait]
    impl RemoteServers for Downloads {
        async fn download_shared_file(&self, path: &str, _: &str, _: Option<u64>) -> Result<(Vec<u8>, String), ServiceError> {
            Ok((b"hello".to_vec(), path.to_owned()))
        }
        async fn download_attachment(&self, id: &str, _: &str, options: Value) -> Result<Value, ServiceError> {
            assert!(options == json!({ "preview": false }) || options.is_null());
            if id == "stopped" {
                let reference = Some(codebot_servers::files::ATTACHMENT_DOWNLOAD_STOPPED_REFERENCE.to_owned());
                return Err(ServiceError { message: "The download was stopped.".into(), reference });
            }
            Ok(json!({ "name": "", "mimeType": "application/octet-stream", "bytes": "aGk=" }))
        }
    }

    fn opener_setup(shell: Opener) -> (AttachmentChannels, Arc<Opener>, tempfile::TempDir) {
        let services = AppServices::default();
        services.install_servers(Arc::new(Downloads));
        let shell = Arc::new(shell);
        services.install_shell(shell.clone());
        let data = tempfile::tempdir().unwrap();
        let channels = AttachmentChannels::new(services, Arc::new(FilePreviewPages::default())).with_user_data(data.path().into());
        (channels, shell, data)
    }

    #[tokio::test]
    async fn remote_files_are_cached_privately_then_opened_shown_or_saved() {
        let (channels, shell, data) = opener_setup(Opener { save: None, ..Opener::default() });
        let open = json!({ "path": "docs/a.txt" });
        assert_eq!(call(&channels, "agent:open-shared-file", open).await.unwrap(), Value::Null);
        let cached = data.path().join("remote-shared-files/804906250b40c89353adda8b5efa57eb0b630c7338d831cbbf666f68109cb095-a.txt");
        assert_eq!(std::fs::read(&cached).unwrap(), b"hello");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(std::fs::metadata(&cached).unwrap().permissions().mode() & 0o777, 0o600);
            assert_eq!(std::fs::metadata(cached.parent().unwrap()).unwrap().permissions().mode() & 0o777, 0o700);
        }
        let reveal = json!({ "path": "docs/a.txt", "action": "reveal" });
        call(&channels, "agent:open-shared-file", reveal).await.unwrap();
        // Not openable (`.bin`): shown in its folder.
        call(&channels, "agent:open-shared-file", json!({ "path": "b.bin" })).await.unwrap();
        // A remote attachment without a name is `attachment-<id>` (no extension: shown in its folder).
        call(&channels, "agent:open-attachment", json!({ "attachmentId": "att1", "action": "open" })).await.unwrap();
        // A stopped download is no error.
        let stopped = json!({ "attachmentId": "stopped", "action": "open" });
        assert_eq!(call(&channels, "agent:open-attachment", stopped).await.unwrap(), Value::Null);
        // Download, canceled: the dialog is asked, nothing is written.
        call(&channels, "agent:open-shared-file", json!({ "path": "docs/a.txt", "action": "download" })).await.unwrap();
        let calls = shell.calls.lock().unwrap().clone();
        let attachment = data.path().join("remote-attachments/aabcc2fdc1f9623eba164c6b8c8539df8d178009984fd62b623b51661ef3c1cc-attachment-att1");
        assert_eq!(calls[0], ("open".into(), json!(cached)));
        assert_eq!(calls[1], ("reveal".into(), json!(cached)));
        assert_eq!(calls[2].0, "reveal");
        assert_eq!(calls[3], ("reveal".into(), json!(attachment)));
        assert_eq!(std::fs::read(&attachment).unwrap(), b"hi");
        let dialog = json!({
            "defaultPath": Path::new("/Downloads").join("a.txt"),
            "filters": [{ "name": "Attachment", "extensions": ["txt"] }],
            "showsTagField": false,
        });
        assert_eq!(calls[4], ("save".into(), dialog));
        assert_eq!(calls.len(), 5);
    }

    #[tokio::test]
    async fn a_download_writes_the_chosen_file_and_a_failed_open_gives_the_shell_text() {
        let target = tempfile::tempdir().unwrap();
        let saved = target.path().join("out.txt");
        let shell = Opener { save: Some(saved.clone()), open_error: "Failed to open".into(), ..Opener::default() };
        let (channels, _shell, _data) = opener_setup(shell);
        call(&channels, "agent:open-shared-file", json!({ "path": "a.txt", "action": "download" })).await.unwrap();
        assert_eq!(std::fs::read(&saved).unwrap(), b"hello");
        let failed = call(&channels, "agent:open-shared-file", json!({ "path": "a.txt" })).await.unwrap_err();
        let expected = if cfg!(target_os = "linux") { source_text("error.attachment.noApp", &[]) } else { "Failed to open".into() };
        assert_eq!(failed.message, expected);
    }

    /// A local shared file: its path as the agent service resolves it.
    struct SharedFile(PathBuf);

    #[async_trait]
    impl codebot_app_services::AgentService for SharedFile {
        async fn resolve_shared_file(&self, _: &str, _: bool, _: bool) -> Result<Value, ServiceError> {
            Ok(json!({ "path": self.0, "name": "a.txt" }))
        }
    }

    /// A local download copies the file (as `copyFile`); a FIFO in its place is refused at once, not waited on.
    #[tokio::test]
    async fn local_downloads_copy_regular_files_only() {
        let folder = tempfile::tempdir().unwrap();
        let (source, saved) = (folder.path().join("a.txt"), folder.path().join("saved.txt"));
        std::fs::write(&source, b"local").unwrap();
        let (channels, _shell, _data) = opener_setup(Opener { save: Some(saved.clone()), ..Opener::default() });
        channels.services.install_agents(Arc::new(SharedFile(source.clone())));
        let local = |action: &str| json!({ "serverId": LOCAL_SERVER_ID, "payload": { "path": "a.txt", "action": action } });
        channels.call("agent:open-shared-file", &local("download")).await.unwrap().unwrap();
        assert_eq!(std::fs::read(&saved).unwrap(), b"local");
        #[cfg(unix)]
        {
            std::fs::remove_file(&source).unwrap();
            assert!(std::process::Command::new("mkfifo").arg(&source).status().unwrap().success());
            let download = local("download");
            let refused = tokio::time::timeout(
                std::time::Duration::from_secs(5),
                channels.call("agent:open-shared-file", &download),
            );
            let refused = refused.await.expect("the copy does not wait on the FIFO").unwrap().unwrap_err();
            assert_eq!(refused.message, "This file is no longer available.");
        }
    }

    /// Entry names recorded from the TypeScript loop (`$OBC/data/revbd/ts-archive-names.ts`, bun, 2026-12-10).
    #[test]
    fn archive_entries_are_named_as_typescript_names_them() {
        let mut used = std::collections::HashSet::new();
        let names: Vec<String> = ["a.txt", "A.TXT", "a.txt", "__proto__", "", "x/.bashrc", "b<c>.md", "...", "a (2).txt"]
            .iter()
            .map(|name| archive_name(name, &mut used))
            .collect();
        let expected =
            ["a.txt", "A (2).TXT", "a (3).txt", "__proto__ (2)", "attachment", ".bashrc", "b-c-.md", "attachment (2)", "a (2) (2).txt"];
        assert_eq!(names, expected);
        let list = |count: usize| json!({ "attachments": (0..count).map(|i| json!({ "id": format!("a{i}"), "name": "n" })).collect::<Vec<_>>() });
        assert_eq!(parse_download_attachments(&list(2)).unwrap_err(), "Invalid attachment list.");
        assert_eq!(parse_download_attachments(&list(11)).unwrap_err(), "Invalid attachment list.");
        assert_eq!(parse_download_attachments(&list(3)).unwrap().len(), 3);
        let same = json!({ "attachments": [{ "id": "a", "name": "n" }, { "id": "a", "name": "n" }, { "id": "b", "name": "n" }] });
        assert_eq!(parse_download_attachments(&same).unwrap_err(), "Duplicate attachments.");
        let odd = json!({ "attachments": [1, 2, 3] });
        assert_eq!(parse_download_attachments(&odd).unwrap_err(), "Invalid attachment.");
        let unnamed = json!({ "attachments": [{ "id": "a" }, { "id": "b" }, { "id": "c" }] });
        assert_eq!(parse_download_attachments(&unnamed).unwrap_err(), "attachment name is required.");
    }

    /// The archive as fflate writes it (recorded with `$OBC/data/revbd/ts-zip-parity.ts`): deflated entries `./<name>`.
    #[tokio::test]
    async fn downloaded_attachments_are_zipped_into_the_chosen_file() {
        let target = tempfile::tempdir().unwrap();
        let saved = target.path().join("attachments.zip");
        let (channels, shell, _data) = opener_setup(Opener { save: Some(saved.clone()), ..Opener::default() });
        let items = json!({ "attachments": [
            { "id": "x1", "name": "a.txt" }, { "id": "x2", "name": "A.txt" }, { "id": "x3", "name": "..." },
        ] });
        assert_eq!(call(&channels, "agent:download-attachments", items).await.unwrap(), Value::Null);
        let dialog = shell.calls.lock().unwrap()[0].clone();
        assert_eq!(dialog.1["defaultPath"], json!(Path::new("/Downloads").join("attachments.zip")));
        assert_eq!(dialog.1["filters"][0]["extensions"], json!(["zip"]));
        let mut archive = zip::ZipArchive::new(std::fs::File::open(&saved).unwrap()).unwrap();
        let mut entries = Vec::new();
        for index in 0..archive.len() {
            let mut entry = archive.by_index(index).unwrap();
            let mut bytes = Vec::new();
            std::io::Read::read_to_end(&mut entry, &mut bytes).unwrap();
            entries.push((String::from_utf8_lossy(entry.name_raw()).into_owned(), entry.compression(), bytes));
        }
        let deflated = zip::CompressionMethod::Deflated;
        assert_eq!(entries, [
            ("./a.txt".to_owned(), deflated, b"hi".to_vec()),
            ("./A (2).txt".to_owned(), deflated, b"hi".to_vec()),
            ("./attachment".to_owned(), deflated, b"hi".to_vec()),
        ]);
        assert_eq!(std::fs::read_dir(target.path()).unwrap().count(), 1, "no temporary file is left");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(std::fs::metadata(&saved).unwrap().permissions().mode() & 0o777, 0o600);
        }
    }

    #[tokio::test]
    async fn remote_uploads_of_paths_refuse_what_is_not_a_regular_small_file() {
        // A server that takes any file: only the read itself refuses.
        let (channels, remote) = setup(Remote { capabilities: vec![ANY_FILE_CAPABILITY], ..Remote::default() });
        let folder = tempfile::tempdir().unwrap();
        let directory = json!({ "paths": [folder.path().to_string_lossy()], "data": [] });
        let refused = call(&channels, "agent:import-attachments", directory).await.unwrap_err();
        assert_eq!(refused.message, "EISDIR: illegal operation on a directory, read");
        #[cfg(unix)]
        {
            let device = json!({ "paths": ["/dev/zero"], "data": [] });
            let refused = call(&channels, "agent:import-attachments", device).await.unwrap_err();
            assert_eq!(refused.message, "This file is no longer available.");
        }
        assert!(remote.uploads.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn the_picker_filters_what_the_server_takes() {
        let (channels, _remote) = setup(Remote::default());
        let shell = Arc::new(Dialog(json!({ "canceled": true, "filePaths": [] }), Mutex::default()));
        channels.services.install_shell(shell.clone());
        assert_eq!(call(&channels, "agent:choose-attachments", json!({ "filter": "all" })).await.unwrap(), json!([]));
        let options = shell.1.lock().unwrap()[0].clone();
        let extensions = options["filters"][0]["extensions"].as_array().unwrap();
        assert!(!extensions.contains(&json!("svg")) && !extensions.contains(&json!("eml")) && extensions.contains(&json!("pdf")));
        assert_eq!(options["filters"][0]["name"], "Supported files");
    }

    #[tokio::test]
    async fn drafts_folders_and_previews_of_another_server() {
        let (channels, remote) = setup(Remote::default());
        call(&channels, "agent:discard-draft-attachment", json!("a 1")).await.unwrap();
        assert_eq!(remote.requests.lock().unwrap()[0], ("/v1/attachments/a%201".into(), Some("DELETE".into()), None));
        let refused = call(&channels, "agent:list-workspace-directory", json!({ "agentId": "a1", "path": "." })).await.unwrap_err();
        assert_eq!(refused.message, "Showing folders is not supported by this connection.");
        let preview = call(&channels, "agent:preview-shared-file", json!({ "path": "page.html" })).await.unwrap();
        assert_eq!(preview["mimeType"], "text/html");
        let page = preview["pageUrl"].as_str().unwrap().to_owned();
        assert!(channels.call("agent:release-file-preview", &json!("codebot-visual://preview/x")).await.unwrap().is_err());
        channels.call("agent:release-file-preview", &json!(page)).await.unwrap().unwrap();
        let added = channels.call("agent:add-preview-page", &json!("<p>")).await.unwrap().unwrap();
        assert!(preview_pages::is_preview_page_url(added.as_str().unwrap()));
    }
}
