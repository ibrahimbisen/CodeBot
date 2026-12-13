//! Errors as the renderer sees them from Electron main: a handler that throws an `Error` reaches the renderer with its
//! message, and `withReference` (src/main/trusted-ipc.ts) adds the reference that `errorReference`
//! (packages/user-errors/src/reference.ts) finds for it. [`VoiceError::rpc`] puts the reference in `data.reference`,
//! which the shell sends as `Error[ref:<reference>]: <message>`.
use codebot_bridge::protocol::RpcError;
use regex::Regex;
use serde_json::json;
use std::path::Path;
use std::sync::LazyLock;

pub const FAILED: i64 = -32000;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VoiceError {
    pub message: String,
    pub reference: Option<String>,
}

pub type VoiceResult<T> = Result<T, VoiceError>;

impl VoiceError {
    /// `new Error(message)`.
    pub fn new(message: impl Into<String>) -> Self {
        let message = message.into();
        let reference = message_reference(&message);
        Self { message, reference }
    }

    /// `new Error(sourceText(key))`.
    pub fn text(key: &str) -> Self {
        Self::new(crate::text::text(key))
    }

    /// `new Error(sourceText(key, values))`.
    pub fn text_with(key: &str, values: &[(&str, &str)]) -> Self {
        Self::new(crate::text::text_with(key, values))
    }

    /// A failed file call in Node's words (`EACCES: permission denied, open '/x'`), with `errno/<CODE>`.
    pub fn io(error: &std::io::Error, syscall: &str, path: &Path) -> Self {
        match errno(error) {
            Some((code, text)) => Self {
                message: format!("{code}: {text}, {syscall} '{}'", path.display()),
                reference: code_reference(code),
            },
            None => Self::new(error.to_string()),
        }
    }

    pub fn rpc(&self) -> RpcError {
        let mut error = RpcError::new(FAILED, self.message.clone());
        if let Some(reference) = &self.reference {
            error.data = Some(json!({ "reference": reference }));
        }
        error
    }
}

impl std::fmt::Display for VoiceError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for VoiceError {}

impl From<VoiceError> for RpcError {
    fn from(error: VoiceError) -> Self {
        error.rpc()
    }
}

static REFERENCE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[a-z][a-z0-9_-]{0,15}(?:/[A-Za-z0-9_.-]{1,40}){1,3}$").expect("reference regex"));
static REFERENCE_PART: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^[A-Za-z0-9_.-]{1,40}$").expect("part regex"));
static REFERENCE_CARRIER: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?:^|\s)(?:[A-Z][A-Za-z0-9_]*)?Error\[ref:([^\]\s]{1,64})\]:").expect("carrier regex")
});
static REMOTE_PREFIX: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^Error invoking remote method '[^']+':\s*").expect("remote prefix regex"));
static ERROR_PREFIX: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^(?:[A-Z][A-Za-z0-9_]*)?Error(?:\[ref:[^\]\s]*\])?:\s*").expect("error prefix regex")
});
static ERRNO: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^(?:[a-z]+\s+)?(E[A-Z_]+)").expect("errno regex"));
static TOKEN: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?-u:\b)(SQLITE_[A-Z_]+|ERR_[A-Z_]+|E(?:CONN|NOT|AI_|TIMEDOUT)[A-Z_]*)(?-u:\b)").expect("token regex")
});
static HTTP_STATUS: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^(?:HTTP )?([1-5][0-9][0-9])").expect("http regex"));
static NETWORK_MESSAGE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)^(?:TypeError: )?(?:Failed to fetch|fetch failed|Network request failed|Load failed|NetworkError when attempting to fetch resource\.)$")
        .expect("network regex")
});

fn safe_reference(value: &str) -> bool {
    (3..=64).contains(&value.chars().count()) && REFERENCE.is_match(value)
}

fn reference_from(parts: &[&str]) -> Option<String> {
    let safe: Vec<&str> = parts.iter().copied().filter(|part| REFERENCE_PART.is_match(part)).collect();
    if safe.is_empty() {
        return None;
    }
    let joined = safe.join("/");
    safe_reference(&joined).then_some(joined)
}

fn code_reference(code: &str) -> Option<String> {
    let upper = |text: &str| !text.is_empty() && text.chars().all(|c| c.is_ascii_uppercase() || c == '_');
    if code.strip_prefix("SQLITE_").is_some_and(upper) {
        return reference_from(&["sqlite", code]);
    }
    if (code.starts_with('E') && upper(&code[1..])) || code.strip_prefix("ERR_").is_some_and(upper) {
        return reference_from(&["errno", code]);
    }
    reference_from(&["code", code])
}

fn normalize_message(raw: &str) -> String {
    let mut text = crate::js::trim(raw);
    loop {
        if let Some(found) = REMOTE_PREFIX.find(text) {
            text = &text[found.end()..];
            continue;
        }
        if ["TypeError:", "SyntaxError:", "ReferenceError:", "RangeError:"].iter().any(|name| text.starts_with(name)) {
            break;
        }
        match ERROR_PREFIX.find(text) {
            Some(found) if found.end() > 0 => text = &text[found.end()..],
            _ => break,
        }
    }
    text.to_owned()
}

fn errno_code(message: &str) -> Option<&str> {
    let code = ERRNO.captures(message)?.get(1)?;
    match message[code.end()..].chars().next() {
        None => Some(code.as_str()),
        Some(c) if c == ':' || c.is_whitespace() => Some(code.as_str()),
        _ => None,
    }
}

/// `errorReference(error)` of a plain `Error` with this message.
pub fn message_reference(raw: &str) -> Option<String> {
    if let Some(carried) = REFERENCE_CARRIER.captures(raw).and_then(|found| found.get(1))
        && safe_reference(carried.as_str())
    {
        return Some(carried.as_str().to_owned());
    }
    let message = normalize_message(raw);
    let token = errno_code(&message).map(str::to_owned).or_else(|| TOKEN.captures(&message).map(|found| found[1].to_owned()));
    if let Some(token) = token {
        return code_reference(&token);
    }
    if let Some(found) = HTTP_STATUS.captures(&message) {
        let rest = &message[found.get(0).map_or(0, |m| m.end())..];
        let boundary = rest.chars().next().is_none_or(|c| !(c.is_ascii_alphanumeric() || c == '_'));
        if boundary || rest.starts_with(':') {
            return reference_from(&["http", &found[1]]);
        }
    }
    NETWORK_MESSAGE.is_match(&message).then(|| "network/fetch".to_owned())
}

/// The errno name and Node's text (libuv's `uv_strerror`) of a system error.
pub fn errno(error: &std::io::Error) -> Option<(&'static str, &'static str)> {
    use std::io::ErrorKind as Kind;
    #[cfg(unix)]
    if let Some(found) = error.raw_os_error().and_then(unix_errno) {
        return Some(found);
    }
    Some(match error.kind() {
        Kind::NotFound => ("ENOENT", "no such file or directory"),
        Kind::PermissionDenied => ("EACCES", "permission denied"),
        Kind::AlreadyExists => ("EEXIST", "file already exists"),
        Kind::IsADirectory => ("EISDIR", "illegal operation on a directory"),
        Kind::NotADirectory => ("ENOTDIR", "not a directory"),
        Kind::DirectoryNotEmpty => ("ENOTEMPTY", "directory not empty"),
        Kind::ReadOnlyFilesystem => ("EROFS", "read-only file system"),
        Kind::StorageFull => ("ENOSPC", "no space left on device"),
        Kind::InvalidInput => ("EINVAL", "invalid argument"),
        _ => return None,
    })
}

#[cfg(unix)]
fn unix_errno(raw: i32) -> Option<(&'static str, &'static str)> {
    use nix::errno::Errno;
    Some(match Errno::from_raw(raw) {
        Errno::EPERM => ("EPERM", "operation not permitted"),
        Errno::ENOENT => ("ENOENT", "no such file or directory"),
        Errno::EIO => ("EIO", "i/o error"),
        Errno::EACCES => ("EACCES", "permission denied"),
        Errno::EBUSY => ("EBUSY", "resource busy or locked"),
        Errno::EEXIST => ("EEXIST", "file already exists"),
        Errno::EXDEV => ("EXDEV", "cross-device link not permitted"),
        Errno::ENOTDIR => ("ENOTDIR", "not a directory"),
        Errno::EISDIR => ("EISDIR", "illegal operation on a directory"),
        Errno::EINVAL => ("EINVAL", "invalid argument"),
        Errno::EMFILE => ("EMFILE", "too many open files"),
        Errno::ENOSPC => ("ENOSPC", "no space left on device"),
        Errno::EROFS => ("EROFS", "read-only file system"),
        Errno::ENAMETOOLONG => ("ENAMETOOLONG", "name too long"),
        Errno::ENOTEMPTY => ("ENOTEMPTY", "directory not empty"),
        Errno::ELOOP => ("ELOOP", "too many symbolic links encountered"),
        Errno::EDQUOT => ("EDQUOT", "disk quota exceeded"),
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn references_follow_error_reference() {
        assert_eq!(message_reference("Voice audio must be a 16 kHz mono PCM WAV file."), None);
        assert_eq!(message_reference("CodeBot could not transcribe this recording."), None);
        assert_eq!(message_reference("EACCES: permission denied, open '/x'").as_deref(), Some("errno/EACCES"));
        assert_eq!(message_reference("HTTP 503: down").as_deref(), Some("http/503"));
        assert_eq!(message_reference("fetch failed").as_deref(), Some("network/fetch"));
    }

    #[test]
    fn io_errors_read_like_node() {
        let error = std::io::Error::from(std::io::ErrorKind::NotFound);
        let made = VoiceError::io(&error, "open", Path::new("/x/y"));
        assert_eq!(made.message, "ENOENT: no such file or directory, open '/x/y'");
        assert_eq!(made.rpc().data, Some(json!({ "reference": "errno/ENOENT" })));
    }
}
