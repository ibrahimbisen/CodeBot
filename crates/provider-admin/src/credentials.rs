//! `ProviderCredentialStore` (src/main/provider-credential-store.ts): the provider API keys, the account keys
//! (`<provider>:<accountId>`) and other app secrets (`codebot:<name>`), encrypted with the app's secret cipher in
//! `<userData>/codebot-provider-credentials-v1.json` (`{ "version": 1, "credentials": { name: base64 } }`).
use crate::failure::{Failure, Result};
use codebot_services::Cipher;
use serde_json::{Map, Value};
use std::path::PathBuf;
use std::sync::{Mutex, MutexGuard, PoisonError};

/// `PROVIDER_CREDENTIAL_FILE`.
pub const PROVIDER_CREDENTIAL_FILE: &str = "codebot-provider-credentials-v1.json";
const MAX_ENVELOPE_BYTES: usize = 64 * 1024;

/// `ProviderApiKeyStatus`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeyStatus {
    Saved,
    Missing,
    Unreadable,
}

impl KeyStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            KeyStatus::Saved => "saved",
            KeyStatus::Missing => "missing",
            KeyStatus::Unreadable => "unreadable",
        }
    }
}

/// The saved names and values, in the order of the file (a `Map` in TypeScript).
type Keys = Vec<(String, String)>;

fn find<'a>(keys: &'a Keys, name: &str) -> Option<&'a str> {
    keys.iter().find(|(key, _)| key == name).map(|(_, value)| value.as_str())
}

fn insert(keys: &mut Keys, name: &str, value: &str) {
    match keys.iter_mut().find(|(key, _)| key == name) {
        Some(entry) => entry.1 = value.to_owned(),
        None => keys.push((name.to_owned(), value.to_owned())),
    }
}

fn delete(keys: &mut Keys, name: &str) -> bool {
    let before = keys.len();
    keys.retain(|(key, _)| key != name);
    keys.len() != before
}

#[derive(Default)]
struct Contents {
    keys: Keys,
    sealed: Keys,
    first_failure: Option<Failure>,
}

struct State {
    keys: Keys,
    sealed: Keys,
    loaded: bool,
    load_error: Option<Failure>,
}

/// The store. Reads come from memory; each change is written before it shows (one change at a time).
pub struct ProviderCredentialStore {
    path: PathBuf,
    cipher: Mutex<Box<dyn Cipher>>,
    state: Mutex<State>,
    writes: Mutex<()>,
}

fn not_loaded() -> Failure {
    Failure::message("The provider credential store is not loaded.")
}

fn cipher_failure(error: codebot_services::ServiceError) -> Failure {
    Failure::message(error.message)
}

fn account_key_name(provider: &str, account_id: &str) -> String {
    format!("{provider}:{account_id}")
}

/// `Buffer.from(text, "base64")`: white space is skipped, the URL alphabet is accepted and the padding is optional.
pub(crate) fn decode_base64(text: &str) -> Option<Vec<u8>> {
    use base64::Engine;
    let mut clean: String = text
        .chars()
        .filter(|c| !c.is_ascii_whitespace())
        .map(|c| match c {
            '-' => '+',
            '_' => '/',
            other => other,
        })
        .collect();
    if let Some(end) = clean.find('=') {
        clean.truncate(end);
    }
    let engine = base64::engine::GeneralPurpose::new(
        &base64::alphabet::STANDARD,
        base64::engine::GeneralPurposeConfig::new()
            .with_decode_padding_mode(base64::engine::DecodePaddingMode::Indifferent)
            .with_decode_allow_trailing_bits(true),
    );
    engine.decode(clean.as_bytes()).ok()
}

impl Contents {
    fn save(&mut self, name: &str, value: &str) {
        crate::secrets::register(value);
        delete(&mut self.sealed, name);
        insert(&mut self.keys, name, value);
    }

    fn remove(&mut self, name: &str) -> bool {
        let was_sealed = delete(&mut self.sealed, name);
        delete(&mut self.keys, name) || was_sealed
    }
}

impl ProviderCredentialStore {
    pub fn new(path: PathBuf, cipher: Box<dyn Cipher>) -> Self {
        Self {
            path,
            cipher: Mutex::new(cipher),
            state: Mutex::new(State { keys: Vec::new(), sealed: Vec::new(), loaded: false, load_error: None }),
            writes: Mutex::new(()),
        }
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn cipher(&self) -> MutexGuard<'_, Box<dyn Cipher>> {
        self.cipher.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub fn load(&self) -> Option<Failure> {
        let _write = self.writes.lock().unwrap_or_else(PoisonError::into_inner);
        self.load_now()
    }

    fn load_now(&self) -> Option<Failure> {
        let (contents, load_error) = match self.read() {
            Ok(contents) => (contents, None),
            Err(failure) => (Contents::default(), Some(failure)),
        };
        let mut state = self.lock();
        state.keys = contents.keys;
        state.sealed = contents.sealed;
        state.load_error = load_error.clone();
        state.loaded = true;
        load_error.or(contents.first_failure)
    }

    /// The saved value of a name.
    fn value(&self, name: &str) -> Result<Option<String>> {
        let state = self.lock();
        if !state.loaded {
            return Err(not_loaded());
        }
        Ok(find(&state.keys, name).map(str::to_owned))
    }

    /// `get(provider)`.
    pub fn get(&self, provider: &str) -> Result<Option<String>> {
        self.value(provider)
    }

    /// `status(provider)`.
    pub fn status(&self, provider: &str) -> Result<KeyStatus> {
        if self.get(provider)?.is_some() {
            return Ok(KeyStatus::Saved);
        }
        let state = self.lock();
        let unreadable = state.load_error.is_some() || find(&state.sealed, provider).is_some();
        Ok(if unreadable { KeyStatus::Unreadable } else { KeyStatus::Missing })
    }

    /// `accountKey(provider, accountId)`.
    pub fn account_key(&self, provider: &str, account_id: &str) -> Result<Option<String>> {
        self.value(&account_key_name(provider, account_id))
    }

    /// `secret(name)` (`codebot:<name>`).
    pub fn secret(&self, name: &str) -> Result<Option<String>> {
        self.value(name)
    }

    /// `setAccountKey(provider, accountId, key)`: `None` removes the key.
    pub fn set_account_key(&self, provider: &str, account_id: &str, key: Option<&str>) -> Result<()> {
        self.set_secrets(&[(account_key_name(provider, account_id), key.map(str::to_owned))])
    }

    /// `setSecrets(changes)`: `None` removes the secret.
    pub fn set_secrets(&self, changes: &[(String, Option<String>)]) -> Result<()> {
        self.edit(|next, file_unreadable| {
            let mut changed = false;
            for (name, value) in changes {
                match value {
                    None => changed = next.remove(name) || changed,
                    Some(_) if file_unreadable => return Err(self.file_unreadable()),
                    Some(value) => {
                        next.save(name, value);
                        changed = true;
                    }
                }
            }
            Ok(changed)
        })
    }

    /// `set(provider, key)`.
    pub fn set(&self, provider: &str, key: &str) -> Result<()> {
        self.edit(|next, file_unreadable| {
            if file_unreadable {
                return Err(self.file_unreadable());
            }
            next.save(provider, key);
            Ok(true)
        })
    }

    /// `clear(provider)`.
    pub fn clear(&self, provider: &str) -> Result<()> {
        self.edit(|next, file_unreadable| if file_unreadable { Err(self.file_unreadable()) } else { Ok(next.remove(provider)) })
    }

    fn file_unreadable(&self) -> Failure {
        Failure::text_with("error.provider.keyFileUnreadable", &[("path", self.path.display().to_string())])
    }

    fn edit(&self, change: impl FnOnce(&mut Contents, bool) -> Result<bool>) -> Result<()> {
        let _write = self.writes.lock().unwrap_or_else(PoisonError::into_inner);
        let read_again = {
            let state = self.lock();
            if !state.loaded {
                return Err(not_loaded());
            }
            state.load_error.is_some() || !state.sealed.is_empty()
        };
        if read_again {
            self.load_now();
        }
        let (mut next, file_unreadable) = {
            let state = self.lock();
            let contents = Contents { keys: state.keys.clone(), sealed: state.sealed.clone(), first_failure: None };
            (contents, state.load_error.is_some())
        };
        if !change(&mut next, file_unreadable)? {
            return Ok(());
        }
        if next.keys.is_empty() && next.sealed.is_empty() {
            crate::files::rm_rf(&self.path)?;
        } else {
            self.write(&next)?;
        }
        let mut state = self.lock();
        state.keys = next.keys;
        state.sealed = next.sealed;
        Ok(())
    }

    /// `#read()`.
    fn read(&self) -> Result<Contents> {
        let bytes = match std::fs::read(&self.path) {
            Ok(bytes) => bytes,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Contents::default()),
            Err(error) => return Err(Failure::io(&error, "open", Some(&self.path))),
        };
        let source = String::from_utf8_lossy(&bytes);
        if source.encode_utf16().count() > MAX_ENVELOPE_BYTES {
            return Err(Failure::text("error.provider.credentialFileTooLarge"));
        }
        let envelope: Value = serde_json::from_str(&source).map_err(|error| Failure::named("SyntaxError", error.to_string()))?;
        let credentials = envelope
            .as_object()
            .filter(|object| object.get("version").and_then(Value::as_f64) == Some(1.0))
            .and_then(|object| object.get("credentials"))
            .and_then(Value::as_object)
            .filter(|credentials| credentials.values().all(Value::is_string))
            .ok_or_else(|| Failure::named("ZodError", "The provider key file has an unknown shape."))?;
        let cipher = self.cipher();
        let mut contents = Contents::default();
        for (name, encrypted) in credentials {
            let encrypted = encrypted.as_str().unwrap_or_default();
            match cipher.decrypt(&decode_base64(encrypted).unwrap_or_default()) {
                Ok(key) => contents.save(name, &key),
                Err(error) => {
                    contents.first_failure.get_or_insert(cipher_failure(error));
                    insert(&mut contents.sealed, name, encrypted);
                }
            }
        }
        Ok(contents)
    }

    fn write(&self, contents: &Contents) -> Result<()> {
        use base64::Engine;
        let mut credentials = Map::new();
        {
            let cipher = self.cipher();
            for (name, key) in &contents.keys {
                let sealed = cipher.encrypt(key).map_err(cipher_failure)?;
                credentials.insert(name.clone(), Value::from(base64::engine::general_purpose::STANDARD.encode(sealed)));
            }
        }
        for (name, sealed) in &contents.sealed {
            credentials.insert(name.clone(), Value::from(sealed.as_str()));
        }
        let mut envelope = Map::new();
        envelope.insert("version".into(), Value::from(1));
        envelope.insert("credentials".into(), Value::Object(credentials));
        let text = format!("{}\n", Value::Object(envelope));
        if text.encode_utf16().count() > MAX_ENVELOPE_BYTES {
            return Err(Failure::named("CredentialFileTooLarge", crate::texts::text("error.provider.credentialFileTooLarge")));
        }
        codebot_services::fsutil::write_atomically(&self.path, &text, true)
            .map_err(|error| Failure::io(&error, "open", Some(&self.path)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use codebot_services::FakeCipher;

    fn store(folder: &std::path::Path) -> ProviderCredentialStore {
        ProviderCredentialStore::new(folder.join(PROVIDER_CREDENTIAL_FILE), Box::new(FakeCipher { persist: true }))
    }

    #[test]
    fn keys_are_saved_in_the_typescript_format() {
        let folder = tempfile::tempdir().unwrap();
        let first = store(folder.path());
        assert_eq!(first.get("openrouter").unwrap_err().message, "The provider credential store is not loaded.");
        assert!(first.load().is_none());
        assert_eq!(first.status("openrouter").unwrap(), KeyStatus::Missing);
        first.set("openrouter", "sk-or-one").unwrap();
        first.set_account_key("claude", "a1", Some("sk-two")).unwrap();
        first.set("openrouter", "sk-or-three").unwrap();
        let text = std::fs::read_to_string(folder.path().join(PROVIDER_CREDENTIAL_FILE)).unwrap();
        let value: Value = serde_json::from_str(&text).unwrap();
        let names: Vec<&String> = value["credentials"].as_object().unwrap().keys().collect();
        assert_eq!(names, ["openrouter", "claude:a1"]);
        assert!(text.ends_with("}\n") && text.starts_with("{\"version\":1,\"credentials\":{"));
        let second = store(folder.path());
        assert!(second.load().is_none());
        assert_eq!(second.get("openrouter").unwrap().as_deref(), Some("sk-or-three"));
        assert_eq!(second.account_key("claude", "a1").unwrap().as_deref(), Some("sk-two"));
        second.clear("openrouter").unwrap();
        second.set_account_key("claude", "a1", None).unwrap();
        assert!(!folder.path().join(PROVIDER_CREDENTIAL_FILE).exists());
    }

    fn saved_names(path: &std::path::Path) -> Value {
        serde_json::from_str::<Value>(&std::fs::read_to_string(path).unwrap()).unwrap()["credentials"].clone()
    }

    #[test]
    fn a_change_keeps_the_keys_that_cannot_be_read() {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join(PROVIDER_CREDENTIAL_FILE);
        let first = store(folder.path());
        first.load();
        first.set("openrouter", "sk-one").unwrap();
        first.set_account_key("claude", "a1", Some("sk-two")).unwrap();
        let mut file: Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        file["credentials"]["deepseek"] = Value::from("bm90LWVuY3J5cHRlZA==");
        file["credentials"]["kimi"] = Value::from("eHg=");
        std::fs::write(&path, file.to_string()).unwrap();

        let second = store(folder.path());
        assert!(second.load().is_some());
        assert_eq!(second.status("openrouter").unwrap(), KeyStatus::Saved);
        assert_eq!(second.status("deepseek").unwrap(), KeyStatus::Unreadable);
        assert_eq!(second.status("gemini").unwrap(), KeyStatus::Missing);
        second.set("gemini", "sk-three").unwrap();
        second.set("kimi", "sk-four").unwrap();
        second.set_account_key("claude", "a2", Some("sk-five")).unwrap();
        assert_eq!(saved_names(&path)["deepseek"], "bm90LWVuY3J5cHRlZA==");

        let third = store(folder.path());
        assert!(third.load().is_some());
        for (name, key) in [("openrouter", "sk-one"), ("gemini", "sk-three"), ("kimi", "sk-four")] {
            assert_eq!(third.get(name).unwrap().as_deref(), Some(key));
        }
        assert_eq!(third.account_key("claude", "a1").unwrap().as_deref(), Some("sk-two"));
        assert_eq!(third.account_key("claude", "a2").unwrap().as_deref(), Some("sk-five"));
        third.clear("deepseek").unwrap();
        assert_eq!(third.status("deepseek").unwrap(), KeyStatus::Missing);
        assert!(saved_names(&path).get("deepseek").is_none());
        assert!(store(folder.path()).load().is_none());
    }

    #[test]
    fn a_file_that_cannot_be_read_stays_as_it_is() {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join(PROVIDER_CREDENTIAL_FILE);
        let refused = crate::texts::text_with("error.provider.keyFileUnreadable", &[("path", path.display().to_string())]);
        assert!(refused.contains(PROVIDER_CREDENTIAL_FILE));
        for damaged in ["{\"version\":2}".to_owned(), "x".repeat(MAX_ENVELOPE_BYTES + 1)] {
            std::fs::write(&path, &damaged).unwrap();
            let credentials = store(folder.path());
            assert!(credentials.load().is_some());
            assert_eq!(credentials.status("deepseek").unwrap(), KeyStatus::Unreadable);
            assert_eq!(credentials.set("deepseek", "sk-deep").unwrap_err().message, refused);
            assert_eq!(credentials.clear("deepseek").unwrap_err().message, refused);
            assert_eq!(credentials.set_account_key("claude", "a", Some("k")).unwrap_err().message, refused);
            credentials.set_account_key("claude", "a", None).unwrap();
            assert_eq!(std::fs::read_to_string(&path).unwrap(), damaged);

            std::fs::rename(&path, folder.path().join("moved.json")).unwrap();
            credentials.set("deepseek", "sk-deep").unwrap();
            assert_eq!(credentials.status("deepseek").unwrap(), KeyStatus::Saved);
        }
        assert_eq!(decode_base64("aGk\n="), Some(b"hi".to_vec()));
    }
}
