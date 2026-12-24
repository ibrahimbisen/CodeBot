//! The prompt blocks of an ACP turn, ported from `promptBlocksEffect` / `promptImage` in
//! `src/backend/acp-client.ts`: text, attached files (as a text line, audio as a block when the agent
//! takes audio) and local images (as image blocks while the size budget holds).
//!
//! Images that the app shrinks (`fitImage`) arrive as `preparedImage` items `{path, mimeType, data}` made by the
//! adapter; they count like read images.
//! Conformance: `tests/acp_session.rs` scenarios `images*` against the TS client's wire.

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use serde_json::{Value, json};

/// `ACP_PROMPT_AUDIO_BASE64_BYTES`.
pub const AUDIO_BASE64_BYTES: usize = 19 * 1024 * 1024;
/// `ACP_PROMPT_MEDIA_BASE64_BYTES`.
pub const MEDIA_BASE64_BYTES: usize = 24 * 1024 * 1024;

/// What the agent and the flavor allow in a prompt.
#[derive(Debug, Clone, Copy)]
pub struct PromptMedia {
    /// `promptCapabilities.audio === true`.
    pub accepts_audio: bool,
    /// Flavor limit of all media in one prompt (base64 characters).
    pub base64_bytes: usize,
}

/// `attachmentFileExtension`.
fn extension(name: &str) -> Option<String> {
    let base = name.rsplit(['/', '\\']).next().unwrap_or("").trim().to_lowercase();
    let dot = base.rfind('.')?;
    (dot + 1 < base.len()).then(|| base[dot + 1..].to_string())
}

/// `attachmentMimeTypeForName` for the media types a prompt cares about; other names are plain text
/// (the TS function tells text files from unknown ones with a long extension list; both are sent as text here).
pub fn mime_type_for_name(name: &str) -> &'static str {
    match extension(name).as_deref() {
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
        Some("md" | "markdown") => "text/markdown",
        Some("html" | "htm") => "text/html",
        Some("json" | "jsonl" | "ipynb") => "application/json",
        _ => "text/plain",
    }
}

/// Node's text of a failed file call: `<CODE>: <message>, <syscall> '<path>'` (`readFile` and `stat` errors).
/// `open` and `stat` name the path; a failed `read` (a directory) does not.
fn io_failure(error: &std::io::Error, syscall: &str, path: &str) -> String {
    use std::io::ErrorKind;
    let code = match (error.kind(), error.raw_os_error()) {
        (_, Some(1)) => "EPERM: operation not permitted",
        (ErrorKind::NotFound, _) => "ENOENT: no such file or directory",
        (ErrorKind::PermissionDenied, _) => "EACCES: permission denied",
        (ErrorKind::IsADirectory, _) => "EISDIR: illegal operation on a directory",
        (ErrorKind::NotADirectory, _) => "ENOTDIR: not a directory",
        (ErrorKind::InvalidFilename, _) => "ENAMETOOLONG: name too long",
        (_, Some(24)) => "EMFILE: too many open files",
        (_, Some(23)) => "ENFILE: file table overflow",
        _ => "EIO: i/o error",
    };
    if syscall == "read" { format!("{code}, read") } else { format!("{code}, {syscall} '{path}'") }
}

/// `readFile(path)`: opening and reading fail with different syscalls in the message.
fn read_file(path: &str) -> Result<Vec<u8>, String> {
    use std::io::Read;
    let mut file = std::fs::File::open(path).map_err(|e| io_failure(&e, "open", path))?;
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes).map_err(|e| io_failure(&e, "read", path))?;
    Ok(bytes)
}

/// The ACP `prompt` blocks for the `input` items of a `turn/start` or `turn/steer`.
pub fn prompt_blocks(input: &[Value], media: &PromptMedia) -> Result<Vec<Value>, String> {
    let mut blocks = Vec::new();
    let mut audio_bytes = 0usize;
    let mut media_bytes = 0usize;
    let mut images_full = false;
    for item in input {
        let Some(kind) = item.get("type").and_then(Value::as_str) else { continue };
        let path = item.get("path").and_then(Value::as_str);
        match (kind, path) {
            ("text", _) => {
                if let Some(text) = item.get("text").and_then(Value::as_str) {
                    blocks.push(json!({"type": "text", "text": text}));
                }
            }
            ("mention", Some(path)) => {
                blocks.push(json!({"type": "text", "text": format!("Attached local file: {path}")}));
                let mime = mime_type_for_name(path);
                if !media.accepts_audio || !mime.starts_with("audio/") {
                    continue;
                }
                let size = std::fs::metadata(path).map_err(|e| io_failure(&e, "stat", path))?.len() as usize;
                let base64_bytes = size.div_ceil(3) * 4;
                if audio_bytes + base64_bytes > AUDIO_BASE64_BYTES || media_bytes + base64_bytes > media.base64_bytes {
                    continue;
                }
                let data = STANDARD.encode(read_file(path)?);
                audio_bytes += data.len();
                media_bytes += data.len();
                blocks.push(json!({"type": "audio", "data": data, "mimeType": mime}));
            }
            ("localImage" | "preparedImage", Some(path)) => {
                let image = if images_full {
                    None
                } else if kind == "preparedImage" {
                    match (item.get("data").and_then(Value::as_str), item.get("mimeType").and_then(Value::as_str)) {
                        (Some(data), Some(mime)) if !data.is_empty() => Some((data.to_string(), mime.to_string())),
                        _ => None,
                    }
                } else {
                    let bytes = read_file(path)?;
                    Some((STANDARD.encode(bytes), mime_type_for_name(path).to_string()))
                };
                match image {
                    Some((data, mime)) if media_bytes + data.len() <= media.base64_bytes => {
                        media_bytes += data.len();
                        blocks.push(json!({"type": "image", "data": data, "mimeType": mime, "uri": path}));
                    }
                    _ => {
                        images_full = true;
                        blocks.push(json!({"type": "text", "text": format!("Attached local file: {path}")}));
                    }
                }
            }
            _ => {}
        }
    }
    Ok(blocks)
}
