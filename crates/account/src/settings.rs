//! The account service address (`account-service-settings.ts`): `<userData>/codebot-account-service-v1.json` with
//! `{"url": <origin> | null}`, or the fixed address of the environment variable `CODEBOT_AUTH_API_URL`. No saved
//! address (no file, or `null`) is the built-in [`DEFAULT_URL`].
use std::path::{Path, PathBuf};

use serde_json::{Value, json};
use url::Url;

use crate::js;
use crate::texts;

pub const ACCOUNT_SERVICE_FILE: &str = "codebot-account-service-v1.json";
pub const ENVIRONMENT_VARIABLE: &str = "CODEBOT_AUTH_API_URL";
/// The built-in account service (`DEFAULT_ACCOUNT_SERVICE_URL` of the contracts).
pub const DEFAULT_URL: &str = "https://account.bisencloud.com";

/// `normalizeAccountServiceUrl`: https, or http to this computer; no path, query, fragment or user name. The origin.
pub fn normalize_url(value: &str) -> Result<String, String> {
    let invalid = || texts::ACCOUNT_SERVICE_URL_INVALID.to_owned();
    let url = Url::parse(js::trim(value)).map_err(|_| invalid())?;
    let host = url.host_str().unwrap_or_default();
    let loopback = host == "127.0.0.1" || host == "localhost" || host == "[::1]";
    let secure = url.scheme() == "https" || (url.scheme() == "http" && loopback);
    let empty = |part: Option<&str>| part.is_none_or(str::is_empty);
    if !secure || url.path() != "/" || !empty(url.query()) || !empty(url.fragment()) || !url.username().is_empty() {
        return Err(invalid());
    }
    Ok(url.origin().ascii_serialization())
}

/// `AccountServiceSettingsStore`.
#[derive(Debug, Clone)]
pub struct SettingsStore {
    path: PathBuf,
    /// The fixed address, or the error of an invalid `CODEBOT_AUTH_API_URL` (Electron throws it at the first use).
    environment: Result<Option<String>, String>,
}

impl SettingsStore {
    pub fn new(path: PathBuf, environment_value: Option<&str>) -> Self {
        let environment = match environment_value.map(js::trim) {
            Some(trimmed) if !trimmed.is_empty() => normalize_url(trimmed).map(Some),
            _ => Ok(None),
        };
        Self { path, environment }
    }

    pub fn in_folder(user_data: &Path, environment_value: Option<&str>) -> Self {
        Self::new(user_data.join(ACCOUNT_SERVICE_FILE), environment_value)
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// `read()`: `{ url, fixedByEnvironment }`.
    pub fn read(&self) -> Result<Value, String> {
        if let Some(url) = self.environment.clone()? {
            return Ok(json!({ "url": url, "fixedByEnvironment": true }));
        }
        Ok(json!({ "url": read_stored_url(&self.path), "fixedByEnvironment": false }))
    }

    /// The configured address (`configuredAccountServiceUrl`).
    pub fn url(&self) -> Result<Option<String>, String> {
        Ok(self.read()?.get("url").and_then(Value::as_str).map(str::to_owned))
    }

    /// `write(value)`: the file through `<path>.tmp` and a rename.
    pub fn write(&self, value: Option<&str>) -> Result<Value, String> {
        if self.environment.clone()?.is_some() {
            return Err(texts::ACCOUNT_SERVICE_FIXED.to_owned());
        }
        let url = match value {
            Some(text) if !js::trim(text).is_empty() => Some(normalize_url(text)?),
            _ => None,
        };
        if let Some(parent) = self.path.parent() {
            std::fs::create_dir_all(parent).map_err(|error| node_fs_error(&error, "mkdir", parent))?;
        }
        let mut temporary = self.path.clone().into_os_string();
        temporary.push(".tmp");
        let temporary = PathBuf::from(temporary);
        std::fs::write(&temporary, json!({ "url": url }).to_string()).map_err(|error| node_fs_error(&error, "open", &temporary))?;
        std::fs::rename(&temporary, &self.path).map_err(|error| node_rename_error(&error, &temporary, &self.path))?;
        Ok(json!({ "url": url.unwrap_or_else(|| DEFAULT_URL.to_owned()), "fixedByEnvironment": false }))
    }
}

/// The saved address, else [`DEFAULT_URL`].
fn read_stored_url(path: &Path) -> Value {
    Value::String(saved_url(path).unwrap_or_else(|| DEFAULT_URL.to_owned()))
}

fn saved_url(path: &Path) -> Option<String> {
    let bytes = std::fs::read(path).ok()?;
    let parsed = serde_json::from_str::<Value>(&String::from_utf8_lossy(&bytes)).ok()?;
    let url = parsed.get("url").and_then(Value::as_str).filter(|_| parsed.is_object())?;
    normalize_url(url).ok()
}

/// Node's text of a failed file call (`ENOENT: no such file or directory, open '<path>'`).
pub fn node_fs_error(error: &std::io::Error, syscall: &str, path: &Path) -> String {
    let (code, text) = errno_text(error);
    format!("{code}: {text}, {syscall} '{}'", path.display())
}

fn node_rename_error(error: &std::io::Error, from: &Path, to: &Path) -> String {
    let (code, text) = errno_text(error);
    format!("{code}: {text}, rename '{}' -> '{}'", from.display(), to.display())
}

/// The libuv name and text of an I/O error.
pub fn errno_text(error: &std::io::Error) -> (&'static str, &'static str) {
    use std::io::ErrorKind;
    match error.kind() {
        ErrorKind::NotFound => ("ENOENT", "no such file or directory"),
        ErrorKind::PermissionDenied => ("EACCES", "permission denied"),
        ErrorKind::AlreadyExists => ("EEXIST", "file already exists"),
        ErrorKind::NotADirectory => ("ENOTDIR", "not a directory"),
        ErrorKind::IsADirectory => ("EISDIR", "illegal operation on a directory"),
        ErrorKind::ReadOnlyFilesystem => ("EROFS", "read-only file system"),
        ErrorKind::StorageFull => ("ENOSPC", "no space left on device"),
        ErrorKind::DirectoryNotEmpty => ("ENOTEMPTY", "directory not empty"),
        ErrorKind::CrossesDevices => ("EXDEV", "cross-device link not permitted"),
        _ => ("EIO", "i/o error"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn addresses_are_normalized_like_the_app() {
        assert_eq!(normalize_url(" https://Accounts.Example.com/ ").unwrap(), "https://accounts.example.com");
        assert_eq!(normalize_url("https://a.example:443").unwrap(), "https://a.example");
        assert_eq!(normalize_url("http://127.0.0.1:8787").unwrap(), "http://127.0.0.1:8787");
        assert_eq!(normalize_url("http://[::1]:9/").unwrap(), "http://[::1]:9");
        for bad in ["http://a.example", "https://a.example/v1", "https://a.example/?x", "https://a.example/#x", "https://u@a.example", "x"] {
            assert_eq!(normalize_url(bad).unwrap_err(), texts::ACCOUNT_SERVICE_URL_INVALID, "{bad}");
        }
    }

    #[test]
    fn the_file_and_the_environment() {
        let folder = tempfile::tempdir().unwrap();
        let store = SettingsStore::in_folder(folder.path(), None);
        assert_eq!(store.read().unwrap(), json!({ "url": DEFAULT_URL, "fixedByEnvironment": false }));
        assert_eq!(store.write(Some("https://a.example/")).unwrap(), json!({ "url": "https://a.example", "fixedByEnvironment": false }));
        assert_eq!(std::fs::read_to_string(store.path()).unwrap(), r#"{"url":"https://a.example"}"#);
        assert_eq!(store.url().unwrap().as_deref(), Some("https://a.example"));
        assert_eq!(store.write(Some("  ")).unwrap()["url"], DEFAULT_URL);
        assert_eq!(std::fs::read_to_string(store.path()).unwrap(), r#"{"url":null}"#);
        assert_eq!(store.write(Some("ftp://x")).unwrap_err(), texts::ACCOUNT_SERVICE_URL_INVALID);
        std::fs::write(store.path(), r#"{"url":"http://a.example"}"#).unwrap();
        assert_eq!(store.read().unwrap()["url"], DEFAULT_URL);
        let fixed = SettingsStore::in_folder(folder.path(), Some(" https://env.example "));
        assert_eq!(fixed.read().unwrap(), json!({ "url": "https://env.example", "fixedByEnvironment": true }));
        assert_eq!(fixed.write(None).unwrap_err(), texts::ACCOUNT_SERVICE_FIXED);
        let broken = SettingsStore::in_folder(folder.path(), Some("http://env.example"));
        assert_eq!(broken.read().unwrap_err(), texts::ACCOUNT_SERVICE_URL_INVALID);
    }
}
