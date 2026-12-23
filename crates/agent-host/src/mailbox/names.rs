//! The attachment name rules of the contracts and of `attachment-files.ts`: the file extension, the MIME type of a
//! name (`attachmentMimeTypeForName`), the preview kind (`attachmentMetadata`), `toAttachmentSummary`, the file name
//! clean-up (`sanitizeName`, `uniqueName`, `safeArchiveSegment`), Node's `basename` and `extname`, and the
//! `@[name](attachment:id)` references of a message text (`rewriteAttachmentReferences`).
use codebot_runtime::js_text::{js_trim, utf16_head, utf16_len};
use regex::Regex;
use serde_json::{Map, Value, json};
use std::sync::OnceLock;

const IMAGE: [&str; 6] = ["png", "jpg", "jpeg", "gif", "webp", "avif"];
const MEDIA: [&str; 2] = ["mp3", "mov"];
const ARCHIVE: [&str; 1] = ["zip"];
const MP4: [&str; 1] = ["mp4"];
const SVG: [&str; 1] = ["svg"];
const CONTEXT: &[&str] = &[
    "pdf", "doc", "docx", "odt", "rtf", "xls", "xlsx", "ods", "ppt", "pptx", "odp", "txt", "md", "markdown", "csv",
    "json", "jsonl", "log", "xml", "yaml", "yml", "bash", "c", "cc", "conf", "cpp", "cs", "css", "cts", "env", "eml",
    "fish", "go", "gradle", "h", "hpp", "htm", "html", "ini", "ipynb", "java", "js", "jsx", "kt", "kts", "lock", "mjs",
    "mts", "php", "properties", "ps1", "py", "rb", "rs", "scala", "sh", "sql", "svelte", "swift", "toml", "ts", "tsx",
    "tex", "vue", "zsh",
];
const EXTENSIONLESS_TEXT_FILES: [&str; 3] = ["dockerfile", "makefile", "procfile"];

pub const XLSX_MIME_TYPE: &str = "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet";
pub const DOCX_MIME_TYPE: &str = "application/vnd.openxmlformats-officedocument.wordprocessingml.document";

/// `name.split(/[\\/]/u).at(-1)?.trim().toLowerCase()`.
fn last_segment_lower(name: &str) -> String {
    let last = name.rsplit(['\\', '/']).next().unwrap_or("");
    js_trim(last).to_lowercase()
}

/// `attachmentFileExtension(name)`: the lowercase text after the last dot of the last path segment, when there is one.
pub fn attachment_file_extension(name: &str) -> Option<String> {
    let base = last_segment_lower(name);
    let dot = base.rfind('.')?;
    (dot < base.len() - 1).then(|| base[dot + 1..].to_string())
}

fn supported_extension(extension: &str) -> bool {
    !extension.is_empty()
        && (IMAGE.contains(&extension)
            || MEDIA.contains(&extension)
            || ARCHIVE.contains(&extension)
            || MP4.contains(&extension)
            || SVG.contains(&extension)
            || CONTEXT.contains(&extension))
}

/// `isSupportedAttachmentName(name)`.
pub fn is_supported_attachment_name(name: &str) -> bool {
    let base = last_segment_lower(name);
    let extension = attachment_file_extension(&base);
    EXTENSIONLESS_TEXT_FILES.contains(&base.as_str()) || extension.is_some_and(|extension| supported_extension(&extension))
}

/// `attachmentMimeTypeForName(name)`.
pub fn attachment_mime_type_for_name(name: &str) -> &'static str {
    match attachment_file_extension(name).as_deref() {
        Some("png") => "image/png",
        Some("jpg" | "jpeg") => "image/jpeg",
        Some("gif") => "image/gif",
        Some("webp") => "image/webp",
        Some("avif") => "image/avif",
        Some("mp3") => "audio/mpeg",
        Some("m4a") => "audio/mp4",
        Some("wav") => "audio/wav",
        Some("aac") => "audio/aac",
        Some("ogg" | "oga" | "opus") => "audio/ogg",
        Some("flac") => "audio/flac",
        Some("mov") => "video/quicktime",
        Some("mp4") => "video/mp4",
        Some("zip") => "application/zip",
        Some("pdf") => "application/pdf",
        Some("svg") => "image/svg+xml",
        Some("eml") => "message/rfc822",
        Some("doc") => "application/msword",
        Some("docx") => DOCX_MIME_TYPE,
        Some("odt") => "application/vnd.oasis.opendocument.text",
        Some("rtf") => "application/rtf",
        Some("xls") => "application/vnd.ms-excel",
        Some("xlsx") => XLSX_MIME_TYPE,
        Some("ods") => "application/vnd.oasis.opendocument.spreadsheet",
        Some("ppt") => "application/vnd.ms-powerpoint",
        Some("pptx") => "application/vnd.openxmlformats-officedocument.presentationml.presentation",
        Some("odp") => "application/vnd.oasis.opendocument.presentation",
        Some("md" | "markdown") => "text/markdown",
        Some("html" | "htm") => "text/html",
        Some("json" | "jsonl" | "ipynb") => "application/json",
        _ => {
            if is_supported_attachment_name(name) {
                "text/plain"
            } else {
                "application/octet-stream"
            }
        }
    }
}

/// `playableMediaKind(mimeType)`.
pub fn playable_media_kind(mime_type: &str) -> Option<&'static str> {
    if mime_type.starts_with("audio/") {
        Some("audio")
    } else if mime_type.starts_with("video/") {
        Some("video")
    } else {
        None
    }
}

/// `attachmentMetadata(name, explicitMimeType)`: `{ kind, mimeType, previewKind }`.
pub struct AttachmentMetadata {
    pub kind: &'static str,
    pub mime_type: String,
    pub preview_kind: &'static str,
}

pub fn attachment_metadata(name: &str, explicit: Option<&str>) -> AttachmentMetadata {
    let inferred = attachment_mime_type_for_name(name);
    let mime_type = if inferred.starts_with("audio/")
        || inferred.starts_with("video/")
        || inferred == "application/zip"
        || inferred == "image/svg+xml"
    {
        inferred.to_string()
    } else {
        match explicit.map(js_trim) {
            Some(trimmed) if !trimmed.is_empty() => trimmed.to_string(),
            _ => inferred.to_string(),
        }
    };
    let preview_kind = if mime_type.starts_with("image/") {
        "image"
    } else if mime_type == "application/pdf" {
        "pdf"
    } else if mime_type.starts_with("text/") || mime_type == "application/json" || mime_type == "message/rfc822" {
        "text"
    } else {
        "none"
    };
    let svg = js_trim(mime_type.split(';').next().unwrap_or("")).to_lowercase() == "image/svg+xml";
    AttachmentMetadata { kind: if preview_kind == "image" && !svg { "image" } else { "file" }, mime_type, preview_kind }
}

/// `attachmentPreviewUrl(id)`.
pub fn attachment_preview_url(id: &str) -> String {
    format!("codebot-attachment://file/{id}")
}

/// `attachmentRecord(id, name, size, path, digest, mimeType)`: a stored attachment.
pub fn attachment_record(id: &str, name: &str, size: u64, path: &str, digest: &str, mime_type: Option<&str>) -> Value {
    let metadata = attachment_metadata(name, mime_type);
    json!({
        "id": id,
        "name": name,
        "size": size,
        "kind": metadata.kind,
        "mimeType": metadata.mime_type,
        "previewKind": metadata.preview_kind,
        "previewUrl": attachment_preview_url(id),
        "path": path,
        "sha256": digest,
    })
}

fn text<'a>(value: &'a Value, key: &str) -> &'a str {
    value.get(key).and_then(Value::as_str).unwrap_or("")
}

/// `toAttachmentSummary(attachment)`: `{ id, name, size, kind, mimeType, previewKind, previewUrl }`.
pub fn to_attachment_summary(attachment: &Value) -> Value {
    let name = text(attachment, "name");
    let metadata = attachment_metadata(name, attachment.get("mimeType").and_then(Value::as_str));
    let mut summary = Map::new();
    summary.insert("id".into(), attachment.get("id").cloned().unwrap_or(Value::Null));
    summary.insert("name".into(), attachment.get("name").cloned().unwrap_or(Value::Null));
    summary.insert("size".into(), attachment.get("size").cloned().unwrap_or(Value::Null));
    summary.insert("kind".into(), json!(metadata.kind));
    summary.insert("mimeType".into(), json!(metadata.mime_type));
    summary.insert("previewKind".into(), json!(metadata.preview_kind));
    summary.insert(
        "previewUrl".into(),
        match attachment.get("previewUrl") {
            None | Some(Value::Null) => Value::Null,
            Some(url) => url.clone(),
        },
    );
    Value::Object(summary)
}

// ---------- Node's path names (posix) ----------

/// `path.basename(path)` of the host system: the last segment without trailing separators.
pub fn node_basename(path: &str) -> &str {
    // Node's `basename` of the host: a Windows path splits at `\` too. Without that, a file of a Windows host got its
    // whole path as its name.
    let separator: fn(char) -> bool = if cfg!(windows) { |c| c == '/' || c == '\\' } else { |c| c == '/' };
    let trimmed = path.trim_end_matches(separator);
    if trimmed.is_empty() {
        return "";
    }
    trimmed.rsplit(separator).next().unwrap_or("")
}

/// Node's `path.extname(path)` (posix).
pub fn node_extname(path: &str) -> &str {
    let bytes = path.as_bytes();
    let mut start_dot: Option<usize> = None;
    let mut start_part = 0usize;
    let mut end: Option<usize> = None;
    let mut matched_slash = true;
    let mut pre_dot_state = 0i8;
    for index in (0..bytes.len()).rev() {
        let code = bytes[index];
        if code == b'/' {
            if !matched_slash {
                start_part = index + 1;
                break;
            }
            continue;
        }
        if end.is_none() {
            matched_slash = false;
            end = Some(index + 1);
        }
        if code == b'.' {
            if start_dot.is_none() {
                start_dot = Some(index);
            } else if pre_dot_state != 1 {
                pre_dot_state = 1;
            }
        } else if start_dot.is_some() {
            pre_dot_state = -1;
        }
    }
    let (Some(dot), Some(end)) = (start_dot, end) else { return "" };
    if pre_dot_state == 0 || (pre_dot_state == 1 && dot == end - 1 && dot == start_part + 1) {
        return "";
    }
    &path[dot..end]
}

fn unsafe_name_chars() -> &'static Regex {
    static PATTERN: OnceLock<Regex> = OnceLock::new();
    PATTERN.get_or_init(|| Regex::new(r"[^\p{L}\p{M}\p{N}._ -]+").expect("name pattern"))
}

/// `basename(value).replace(/[^\p{L}\p{M}\p{N}._ -]+/gu, "-").replace(/^\.+/, "")`.
fn clean_segment(value: &str) -> String {
    let replaced = unsafe_name_chars().replace_all(node_basename(value), "-");
    replaced.trim_start_matches('.').to_string()
}

/// `sanitizeName(path)`: a safe file name of at most 180 UTF-16 units that keeps its extension.
pub fn sanitize_name(path: &str) -> String {
    let cleaned = clean_segment(path);
    let value = js_trim(&cleaned);
    if value.is_empty() {
        return "attachment".to_string();
    }
    let extension = node_extname(value);
    let extension_len = utf16_len(extension);
    if extension.is_empty() || extension_len >= 180 {
        return utf16_head(value, 180);
    }
    let stem = &value[..value.len() - extension.len()];
    format!("{}{extension}", utf16_head(stem, 180 - extension_len))
}

/// `safeArchiveSegment(value)`.
pub fn safe_archive_segment(value: &str) -> String {
    let cleaned = utf16_head(&clean_segment(value), 120);
    if cleaned.is_empty() { "item".to_string() } else { cleaned }
}

/// `uniqueName(name, used)`: the name, or `<stem>-<n><ext>` when its lowercase form is taken.
pub fn unique_name(name: &str, used: &mut std::collections::HashSet<String>) -> String {
    if used.insert(name.to_lowercase()) {
        return name.to_string();
    }
    let extension = node_extname(name);
    let stem = if extension.is_empty() { name } else { &name[..name.len() - extension.len()] };
    let mut index = 2;
    while used.contains(&format!("{stem}-{index}{extension}").to_lowercase()) {
        index += 1;
    }
    let result = format!("{stem}-{index}{extension}");
    used.insert(result.to_lowercase());
    result
}

// ---------- attachment references in a text ----------

fn reference_pattern() -> &'static Regex {
    static PATTERN: OnceLock<Regex> = OnceLock::new();
    PATTERN.get_or_init(|| Regex::new(r"@\[([^\]\r\n]+)\]\(attachment:([^)\r\n]+)\)").expect("reference pattern"))
}

fn name_breaks() -> &'static Regex {
    static PATTERN: OnceLock<Regex> = OnceLock::new();
    PATTERN.get_or_init(|| Regex::new(r"[\]\r\n]+").expect("name breaks"))
}

fn id_breaks() -> &'static Regex {
    static PATTERN: OnceLock<Regex> = OnceLock::new();
    PATTERN.get_or_init(|| Regex::new(r"[)\r\n]+").expect("id breaks"))
}

/// `serializeAttachmentReference(name, attachmentId)`.
pub fn serialize_attachment_reference(name: &str, attachment_id: &str) -> String {
    let safe_name = name_breaks().replace_all(name, " ");
    let safe_name = js_trim(&safe_name);
    let safe_name = if safe_name.is_empty() { "file" } else { safe_name };
    let safe_id = id_breaks().replace_all(attachment_id, "");
    format!("@[{safe_name}](attachment:{})", js_trim(&safe_id))
}

/// `rewriteAttachmentReferences(value, resolve)`: each reference becomes the one that `resolve` gives (id, name), or
/// its plain name when `resolve` gives none.
pub fn rewrite_attachment_references(value: &str, resolve: impl Fn(&str) -> Option<(String, String)>) -> String {
    reference_pattern()
        .replace_all(value, |captures: &regex::Captures<'_>| {
            let name = captures.get(1).map_or("", |m| m.as_str());
            let id = captures.get(2).map_or("", |m| m.as_str());
            match resolve(id) {
                Some((attachment_id, resolved_name)) => serialize_attachment_reference(&resolved_name, &attachment_id),
                None => name.to_string(),
            }
        })
        .into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn node_extname_matches_node() {
        for (path, ext) in [
            ("a.txt", ".txt"),
            (".txt", ""),
            ("a.", "."),
            ("..", ""),
            ("...", "."),
            ("a..b", ".b"),
            (".a.b", ".b"),
            ("noext", ""),
            ("dir/a.tar.gz", ".gz"),
        ] {
            assert_eq!(node_extname(path), ext, "{path}");
        }
    }

    #[test]
    fn names_and_types() {
        assert_eq!(sanitize_name("/tmp/My File?.PNG"), "My File-.PNG");
        assert_eq!(sanitize_name("/tmp/...hidden.txt"), "hidden.txt");
        #[cfg(windows)]
        assert_eq!(sanitize_name("C:\\Users\\J\u{fc}rgen Test\\drafts\\image.png"), "image.png");
        assert_eq!(sanitize_name("/tmp/***"), "-");
        assert_eq!(sanitize_name("/tmp/..."), "attachment");
        assert_eq!(attachment_mime_type_for_name("notes.MD"), "text/markdown");
        assert_eq!(attachment_mime_type_for_name("Makefile"), "text/plain");
        assert_eq!(attachment_mime_type_for_name("blob.bin"), "application/octet-stream");
        let svg = attachment_metadata("a.svg", Some("text/plain"));
        assert_eq!((svg.kind, svg.mime_type.as_str(), svg.preview_kind), ("file", "image/svg+xml", "image"));
        let mut used = std::collections::HashSet::new();
        assert_eq!(unique_name("a.txt", &mut used), "a.txt");
        assert_eq!(unique_name("A.txt", &mut used), "A-2.txt");
        assert_eq!(unique_name("a.txt", &mut used), "a-3.txt");
    }

    #[test]
    fn references_are_rewritten() {
        let text = "see @[old.png](attachment:d1) and @[x](attachment:gone)";
        let out = rewrite_attachment_references(text, |id| (id == "d1").then(|| ("a1".into(), "new].png".into())));
        assert_eq!(out, "see @[new .png](attachment:a1) and x");
    }
}
