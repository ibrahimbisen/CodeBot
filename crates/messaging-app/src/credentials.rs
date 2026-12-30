//! `MessagingCredentialStore` (src/main/messaging-credential-store.ts): the tokens and ids of each messaging
//! connection, in `codebot-messaging-credentials-v1.json` of the app data folder. Each connection's values are JSON,
//! encrypted with the app's secret cipher and kept as base64:
//! `{"version":1,"connections":{"<connectionId>":"<base64>"}}` and a line break. Writes are atomic and one at a time;
//! an empty store removes the file.
use base64::Engine as _;
use codebot_services::Cipher;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};

use crate::error::{AppError, AppResult};
use crate::texts;

pub const CREDENTIAL_FILE: &str = "codebot-messaging-credentials-v1.json";
/// `MAX_ENVELOPE_BYTES`, compared with the text's length in UTF-16 units (`source.length`).
const MAX_ENVELOPE_LENGTH: usize = 256 * 1024;
/// Values that are names people see, not secrets (`DISPLAY_NAMES`).
const DISPLAY_NAMES: [&str; 3] = ["chatTitle", "botUsername", "guildName"];

pub type Values = HashMap<String, String>;

/// `MessagingCredentialState`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum CredentialState {
    Saved,
    Missing,
    Unreadable,
}

/// `registerSecretValue` of `@codebot/logging`: the app's redaction learns each secret value.
pub type SecretSink = Arc<dyn Fn(&str) + Send + Sync>;

/// The cipher the store encrypts with (the app's `AppCipher`; tests use `FakeCipher`).
pub type SharedCipher = Arc<dyn Cipher + Sync>;

#[derive(Default)]
struct State {
    /// The connections in the order a JavaScript `Map` keeps them.
    values: Vec<(String, Values)>,
    loaded: bool,
    load_error: Option<String>,
    /// The encrypted entries of a file that could not be decrypted, kept as they are.
    undecrypted: Option<Vec<(String, String)>>,
}

impl State {
    fn get(&self, connection_id: &str) -> Option<&Values> {
        self.values.iter().find(|(id, _)| id == connection_id).map(|(_, values)| values)
    }
}

#[derive(Default)]
struct Decrypted {
    values: Vec<(String, Values)>,
    unread: Vec<(String, String)>,
    error: Option<String>,
}

pub struct CredentialStore {
    path: PathBuf,
    cipher: SharedCipher,
    secrets: Option<SecretSink>,
    state: Mutex<State>,
    writes: tokio::sync::Mutex<()>,
}

fn register(secrets: &Option<SecretSink>, values: &Values) {
    if let Some(sink) = secrets {
        for (key, value) in values {
            if !DISPLAY_NAMES.contains(&key.as_str()) {
                sink(value);
            }
        }
    }
}

/// `Buffer.from(text, "base64")`: ignores characters outside the alphabet, takes the URL-safe ones too, and stops at
/// the padding.
pub(crate) fn node_base64(text: &str) -> Vec<u8> {
    let clean: String = text
        .chars()
        .take_while(|c| *c != '=')
        .filter_map(|c| match c {
            'A'..='Z' | 'a'..='z' | '0'..='9' | '+' | '/' => Some(c),
            '-' => Some('+'),
            '_' => Some('/'),
            _ => None,
        })
        .collect();
    // One character left over makes no byte: Node drops it.
    let usable = if clean.len() % 4 == 1 { clean.len() - 1 } else { clean.len() };
    let engine = base64::engine::GeneralPurpose::new(
        &base64::alphabet::STANDARD,
        base64::engine::GeneralPurposeConfig::new()
            .with_decode_padding_mode(base64::engine::DecodePaddingMode::Indifferent)
            .with_decode_allow_trailing_bits(true),
    );
    engine.decode(&clean[..usable]).unwrap_or_default()
}

fn utf16_length(text: &str) -> usize {
    text.encode_utf16().count()
}

/// `envelopeSchema.parse(JSON.parse(source))`: `version` 1 and text values; other keys are allowed.
fn parse_envelope(source: &str) -> Result<Vec<(String, String)>, String> {
    let value: Value = serde_json::from_str(source).map_err(|error| error.to_string())?;
    let object = value.as_object().ok_or("The messaging token file is not an object.")?;
    if object.get("version") != Some(&Value::from(1)) {
        return Err("The messaging token file has another version.".into());
    }
    let connections = object.get("connections").and_then(Value::as_object).ok_or("The messaging token file has no connections.")?;
    connections
        .iter()
        .map(|(id, entry)| entry.as_str().map(|text| (id.clone(), text.to_string())).ok_or_else(|| "A messaging token entry is not text.".to_string()))
        .collect()
}

/// `valuesSchema.parse(JSON.parse(text))`.
fn parse_values(text: &str) -> Result<Values, String> {
    let value: Value = serde_json::from_str(text).map_err(|error| error.to_string())?;
    let object = value.as_object().ok_or("The messaging token values are not an object.")?;
    object
        .iter()
        .map(|(key, entry)| entry.as_str().map(|text| (key.clone(), text.to_string())).ok_or_else(|| "A messaging token value is not text.".to_string()))
        .collect()
}

impl CredentialStore {
    /// A store over `<user_data>/codebot-messaging-credentials-v1.json`. Call [`CredentialStore::load`] before use.
    pub fn new(path: PathBuf, cipher: SharedCipher, secrets: Option<SecretSink>) -> Self {
        Self { path, cipher, secrets, state: Mutex::default(), writes: tokio::sync::Mutex::new(()) }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// `load()`: reads and decrypts the file. Returns the error when it could not (the file is left unchanged).
    pub fn load(&self) -> Option<String> {
        let envelope = self.read_envelope();
        let mut state = self.lock();
        state.values = Vec::new();
        state.load_error = None;
        state.undecrypted = None;
        let decrypted = match &envelope {
            Ok(None) => Decrypted::default(),
            Ok(Some(entries)) => self.decrypt(entries),
            Err(error) => Decrypted { error: Some(error.clone()), ..Decrypted::default() },
        };
        state.values = decrypted.values;
        if let Some(error) = decrypted.error {
            state.load_error = Some(if error.is_empty() { texts::CREDENTIAL_FILE_UNREADABLE.to_string() } else { error });
            if envelope.is_ok() {
                state.undecrypted = Some(decrypted.unread);
            }
        }
        state.loaded = true;
        state.load_error.clone()
    }

    fn read_envelope(&self) -> Result<Option<Vec<(String, String)>>, String> {
        let source = match std::fs::read(&self.path) {
            Ok(bytes) => String::from_utf8_lossy(&bytes).into_owned(),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(AppError::io(&error, "open", &self.path).message),
        };
        if utf16_length(&source) > MAX_ENVELOPE_LENGTH {
            return Err(texts::CREDENTIAL_FILE_TOO_LARGE.to_string());
        }
        parse_envelope(&source).map(Some)
    }

    fn decrypt(&self, entries: &[(String, String)]) -> Decrypted {
        let mut found = Decrypted::default();
        for (connection_id, encrypted) in entries {
            let decoded = self
                .cipher
                .decrypt(&node_base64(encrypted))
                .map_err(|error| error.message)
                .and_then(|text| parse_values(&text));
            match decoded {
                Ok(values) => {
                    register(&self.secrets, &values);
                    found.values.push((connection_id.clone(), values));
                }
                Err(error) => {
                    found.error.get_or_insert(error);
                    found.unread.push((connection_id.clone(), encrypted.clone()));
                }
            }
        }
        found
    }

    /// `get(connectionId)`: a copy of the saved values.
    pub fn get(&self, connection_id: &str) -> Option<Values> {
        self.lock().get(connection_id).cloned()
    }

    /// `keys()`.
    pub fn keys(&self) -> Vec<String> {
        self.lock().values.iter().map(|(id, _)| id.clone()).collect()
    }

    /// `status(connectionId)`.
    pub fn status(&self, connection_id: &str) -> CredentialState {
        let state = self.lock();
        if state.get(connection_id).is_some() {
            return CredentialState::Saved;
        }
        if state.load_error.is_none() {
            return CredentialState::Missing;
        }
        match &state.undecrypted {
            Some(entries) if !entries.iter().any(|(id, _)| id == connection_id) => CredentialState::Missing,
            _ => CredentialState::Unreadable,
        }
    }

    /// `set(connectionId, values)`.
    pub async fn set(&self, connection_id: &str, values: Values) -> AppResult<()> {
        register(&self.secrets, &values);
        let id = connection_id.to_string();
        self.edit(move |next, unread| {
            unread.retain(|(key, _)| *key != id);
            match next.iter_mut().find(|(key, _)| *key == id) {
                Some(entry) => entry.1 = values,
                None => next.push((id, values)),
            }
            true
        })
        .await
    }

    /// `clear(connectionId)`.
    pub async fn clear(&self, connection_id: &str) -> AppResult<()> {
        self.edit(|next, unread| {
            let before = next.len() + unread.len();
            next.retain(|(id, _)| id != connection_id);
            unread.retain(|(id, _)| id != connection_id);
            next.len() + unread.len() != before
        })
        .await
    }

    /// `retain(connectionIds)`.
    pub async fn retain(&self, connection_ids: &HashSet<String>) -> AppResult<()> {
        self.edit(|next, _| {
            let before = next.len();
            next.retain(|(id, _)| connection_ids.contains(id));
            next.len() != before
        })
        .await
    }

    async fn edit(
        &self,
        change: impl FnOnce(&mut Vec<(String, Values)>, &mut Vec<(String, String)>) -> bool,
    ) -> AppResult<()> {
        let _permit = self.writes.lock().await;
        self.read_again_after_a_failure()?;
        let (mut next, mut unread) = {
            let state = self.lock();
            if !state.loaded {
                return Err(AppError::new(texts::CREDENTIALS_NOT_LOADED));
            }
            (state.values.clone(), state.undecrypted.clone().unwrap_or_default())
        };
        if !change(&mut next, &mut unread) {
            return Ok(());
        }
        let mut encrypted = Vec::with_capacity(next.len() + unread.len());
        for (connection_id, values) in &next {
            let text = serde_json::to_string(values).map_err(|error| AppError::new(error.to_string()))?;
            let sealed = self.cipher.encrypt(&text).map_err(|error| AppError::new(error.message))?;
            encrypted.push((connection_id.clone(), base64::engine::general_purpose::STANDARD.encode(sealed)));
        }
        encrypted.extend(unread.iter().cloned());
        self.write_envelope(encrypted).await?;
        let mut state = self.lock();
        state.values = next;
        if unread.is_empty() {
            state.load_error = None;
            state.undecrypted = None;
        } else {
            state.undecrypted = Some(unread);
        }
        Ok(())
    }

    fn read_again_after_a_failure(&self) -> AppResult<()> {
        if self.lock().load_error.is_none() {
            return Ok(());
        }
        self.load();
        match std::fs::read(&self.path) {
            Err(error) if error.kind() != std::io::ErrorKind::NotFound => Err(AppError::io(&error, "open", &self.path)),
            _ => Ok(()),
        }
    }

    /// `#writeEnvelope`: the file, or no file when nothing is left.
    async fn write_envelope(&self, connections: Vec<(String, String)>) -> AppResult<()> {
        let path = self.path.clone();
        let written = tokio::task::spawn_blocking(move || -> AppResult<()> {
            if connections.is_empty() {
                return match std::fs::remove_file(&path) {
                    Ok(()) => Ok(()),
                    Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
                    Err(error) => Err(AppError::io(&error, "rm", &path)),
                };
            }
            let mut map = Map::new();
            for (id, sealed) in connections {
                map.insert(id, Value::String(sealed));
            }
            let mut envelope = Map::new();
            envelope.insert("version".into(), Value::from(1));
            envelope.insert("connections".into(), Value::Object(map));
            let content = format!("{}\n", Value::Object(envelope));
            codebot_services::fsutil::write_atomically(&path, &content, true).map_err(|error| AppError::io(&error, "open", &path))
        })
        .await;
        written.unwrap_or_else(|error| Err(AppError::new(error.to_string())))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use codebot_services::FakeCipher;

    fn store(folder: &Path) -> CredentialStore {
        let store = CredentialStore::new(folder.join(CREDENTIAL_FILE), Arc::new(FakeCipher { persist: true }), None);
        assert_eq!(store.load(), None);
        store
    }

    fn values(pairs: &[(&str, &str)]) -> Values {
        pairs.iter().map(|(key, value)| (key.to_string(), value.to_string())).collect()
    }

    #[tokio::test]
    async fn saves_reads_and_removes_the_file() {
        let folder = tempfile::tempdir().unwrap();
        let first = store(folder.path());
        first.set("c1", values(&[("botToken", "xoxb-1"), ("appId", "A1")])).await.unwrap();
        first.set("c2", values(&[("guildId", "g")])).await.unwrap();
        let text = std::fs::read_to_string(folder.path().join(CREDENTIAL_FILE)).unwrap();
        assert!(text.ends_with('\n'));
        let parsed: Value = serde_json::from_str(&text).unwrap();
        assert_eq!(parsed["version"], 1);
        assert_eq!(parsed["connections"].as_object().unwrap().keys().collect::<Vec<_>>(), ["c1", "c2"]);
        let again = store(folder.path());
        assert_eq!(again.get("c1"), Some(values(&[("botToken", "xoxb-1"), ("appId", "A1")])));
        assert_eq!(again.status("c2"), CredentialState::Saved);
        assert_eq!(again.status("c3"), CredentialState::Missing);
        again.retain(&HashSet::from(["c2".to_string()])).await.unwrap();
        assert_eq!(again.keys(), ["c2"]);
        again.clear("c2").await.unwrap();
        assert!(!folder.path().join(CREDENTIAL_FILE).exists());
    }

    #[tokio::test]
    async fn an_unreadable_file_is_kept_until_a_value_replaces_it() {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join(CREDENTIAL_FILE);
        std::fs::write(&path, r#"{"version":1,"connections":{"a":"bm90LWVuY3J5cHRlZA==","b":"eHg="}}"#).unwrap();
        let store = CredentialStore::new(path.clone(), Arc::new(FakeCipher { persist: true }), None);
        assert!(store.load().is_some());
        assert_eq!(store.status("a"), CredentialState::Unreadable);
        assert_eq!(store.status("z"), CredentialState::Missing);
        store.clear("a").await.unwrap();
        let kept: Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(kept["connections"], serde_json::json!({ "b": "eHg=" }));
        assert_eq!(store.status("b"), CredentialState::Unreadable);
        store.clear("b").await.unwrap();
        assert!(!path.exists());
        assert_eq!(store.status("b"), CredentialState::Missing);
    }

    #[tokio::test]
    async fn a_broken_file_is_unreadable_for_every_connection() {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join(CREDENTIAL_FILE);
        std::fs::write(&path, "{not json").unwrap();
        let store = CredentialStore::new(path.clone(), Arc::new(FakeCipher { persist: true }), None);
        assert!(store.load().is_some());
        assert_eq!(store.status("any"), CredentialState::Unreadable);
        store.clear("any").await.unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "{not json");
        store.set("n", values(&[("mode", "direct")])).await.unwrap();
        assert_eq!(store.status("any"), CredentialState::Missing);
        assert_eq!(store.get("n"), Some(values(&[("mode", "direct")])));
    }

    #[tokio::test]
    async fn a_new_login_keeps_the_logins_that_cannot_be_read_now() {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join(CREDENTIAL_FILE);
        std::fs::write(&path, r#"{"version":1,"connections":{"a":"bm90LWVuY3J5cHRlZA==","b":"eHg="}}"#).unwrap();
        let first = CredentialStore::new(path.clone(), Arc::new(FakeCipher { persist: true }), None);
        assert!(first.load().is_some());
        first.set("n", values(&[("mode", "direct")])).await.unwrap();
        first.set("b", values(&[("mode", "direct")])).await.unwrap();
        first.retain(&HashSet::from(["n".to_string(), "b".to_string()])).await.unwrap();
        for store in [first, CredentialStore::new(path.clone(), Arc::new(FakeCipher { persist: true }), None)] {
            store.load();
            assert_eq!(store.status("a"), CredentialState::Unreadable);
            assert_eq!(store.status("b"), CredentialState::Saved);
            assert_eq!(store.get("n"), Some(values(&[("mode", "direct")])));
        }
        let kept: Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(kept["connections"]["a"], "bm90LWVuY3J5cHRlZA==");
    }

    #[test]
    fn node_base64_is_lenient() {
        assert_eq!(node_base64("aGk="), b"hi");
        assert_eq!(node_base64("aG k\n"), b"hi");
        assert_eq!(node_base64("_-8"), vec![0xff, 0xef]);
    }

    #[tokio::test]
    async fn registers_the_secrets_but_not_the_names() {
        let folder = tempfile::tempdir().unwrap();
        let seen = Arc::new(Mutex::new(Vec::<String>::new()));
        let sink = Arc::clone(&seen);
        let store = CredentialStore::new(
            folder.path().join(CREDENTIAL_FILE),
            Arc::new(FakeCipher { persist: true }),
            Some(Arc::new(move |value: &str| sink.lock().unwrap().push(value.to_string()))),
        );
        store.load();
        store.set("c", values(&[("botToken", "secret-token"), ("chatTitle", "Team chat")])).await.unwrap();
        assert_eq!(*seen.lock().unwrap(), ["secret-token"]);
    }
}
