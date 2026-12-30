//! The preference files and the saved keys of the voice services: `voice-preference.json`
//! (voice-preference-store.ts), `speech-preference.json` (speech-preference-store.ts), `voice-server.json`
//! (`createVoiceServerPreferenceStore`) and the sealed API keys (voice-api-key-store.ts). Same file formats.
use crate::bytes;
use crate::contract::{self, SpeechSettings, VoiceServerRoutes, VoiceSettings};
use crate::error::{VoiceError, VoiceResult};
use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use codebot_services::Cipher;
use serde_json::{Map, Value, json};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

/// `readPreferenceFile(path, decode)`: `Ok(None)` for a missing file or a file that is not JSON (the stores keep their
/// defaults then), `Err` for other read errors.
pub fn read_json(path: &Path) -> VoiceResult<Option<Value>> {
    match std::fs::read(path) {
        Ok(raw) => Ok(serde_json::from_str(&String::from_utf8_lossy(&raw)).ok()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(VoiceError::io(&error, "open", path)),
    }
}

/// `writePreferenceFile(path, value)`: `JSON.stringify(value)` and a new line, written atomically.
pub fn write_json(path: &Path, value: &Value) -> VoiceResult<()> {
    codebot_services::fsutil::write_atomically(path, &format!("{value}\n"), false)
        .map_err(|error| VoiceError::io(&error, "open", path))
}

fn version_one(parsed: &Value) -> Option<&Map<String, Value>> {
    let record = parsed.as_object()?;
    (record.get("version").and_then(Value::as_f64) == Some(1.0)).then_some(record)
}

fn text(record: &Map<String, Value>, key: &str) -> String {
    record.get(key).and_then(Value::as_str).unwrap_or_default().to_owned()
}

/// The locale that the default voice settings follow: the app language, or the system locale for `system`.
pub type LocaleSource = Arc<dyn Fn() -> String + Send + Sync>;

pub struct VoicePreferenceStore {
    path: PathBuf,
    defaults: LocaleSource,
    settings: Mutex<Option<VoiceSettings>>,
    writes: tokio::sync::Mutex<()>,
}

impl VoicePreferenceStore {
    pub fn new(path: PathBuf, defaults: LocaleSource) -> Self {
        Self { path, defaults, settings: Mutex::new(None), writes: tokio::sync::Mutex::new(()) }
    }

    pub fn load(&self) -> VoiceResult<()> {
        let decoded = read_json(&self.path)?.and_then(|parsed| {
            let record = version_one(&parsed)?;
            (contract::is_voice_model_id(record.get("modelId")) && contract::is_voice_language(record.get("language")))
                .then(|| VoiceSettings { model_id: text(record, "modelId"), language: text(record, "language") })
        });
        if decoded.is_some() {
            *self.settings.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = decoded;
        }
        Ok(())
    }

    /// `get()`: the settings and whether they were saved.
    pub fn get(&self) -> (VoiceSettings, bool) {
        let saved = self.settings.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clone();
        match saved {
            Some(settings) => (settings, true),
            None => (contract::default_voice_settings(&(self.defaults)()), false),
        }
    }

    pub fn state_json(&self) -> Value {
        let (settings, saved) = self.get();
        json!({ "modelId": settings.model_id, "language": settings.language, "saved": saved })
    }

    pub async fn set(&self, settings: VoiceSettings) -> VoiceResult<Value> {
        let _write = self.writes.lock().await;
        let path = self.path.clone();
        let file = json!({ "version": 1, "modelId": settings.model_id, "language": settings.language });
        blocking(move || write_json(&path, &file)).await?;
        *self.settings.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = Some(settings);
        Ok(self.state_json())
    }
}

pub struct SpeechPreferenceStore {
    path: PathBuf,
    settings: Mutex<SpeechSettings>,
    writes: tokio::sync::Mutex<()>,
}

impl SpeechPreferenceStore {
    pub fn new(path: PathBuf) -> Self {
        Self { path, settings: Mutex::new(SpeechSettings::defaults()), writes: tokio::sync::Mutex::new(()) }
    }

    pub fn load(&self) -> VoiceResult<()> {
        let decoded = read_json(&self.path)?.and_then(|parsed| decode_speech(&parsed));
        if let Some(settings) = decoded {
            *self.settings.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = settings;
        }
        Ok(())
    }

    pub fn get(&self) -> SpeechSettings {
        self.settings.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clone()
    }

    pub async fn set(&self, settings: SpeechSettings) -> VoiceResult<SpeechSettings> {
        let _write = self.writes.lock().await;
        let mut file = Map::new();
        file.insert("version".into(), json!(1));
        if let Value::Object(fields) = settings.to_json() {
            file.extend(fields);
        }
        let path = self.path.clone();
        blocking(move || write_json(&path, &Value::Object(file))).await?;
        *self.settings.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = settings;
        Ok(self.get())
    }
}

fn decode_speech(parsed: &Value) -> Option<SpeechSettings> {
    let record = version_one(parsed)?;
    let read_replies = record.get("readReplies")?.as_bool()?;
    if !contract::is_speech_voice(record.get("voice")) {
        return None;
    }
    let defaults = SpeechSettings::defaults();
    let pick = |valid: bool, key: &str, default: &str| if valid { text(record, key) } else { default.to_owned() };
    Some(SpeechSettings {
        read_replies,
        model_id: pick(contract::is_speech_model_id(record.get("modelId")), "modelId", &defaults.model_id),
        voice: text(record, "voice"),
        eleven_labs_voice: pick(
            contract::is_eleven_labs_voice(record.get("elevenLabsVoice")),
            "elevenLabsVoice",
            &defaults.eleven_labs_voice,
        ),
        xai_voice: pick(contract::is_xai_voice(record.get("xaiVoice")), "xaiVoice", &defaults.xai_voice),
        speed: if contract::is_speech_speed(record.get("speed")) {
            record.get("speed").and_then(Value::as_f64).unwrap_or(defaults.speed)
        } else {
            defaults.speed
        },
        codex_live: record.get("codexLive") == Some(&Value::Bool(true)),
        codex_live_voice: contract::is_codex_live_voice(record.get("codexLiveVoice")).then(|| text(record, "codexLiveVoice")),
        turn_pause_ms: if contract::is_voice_turn_pause(record.get("turnPauseMs")) {
            record.get("turnPauseMs").and_then(Value::as_f64).unwrap_or(defaults.turn_pause_ms)
        } else {
            defaults.turn_pause_ms
        },
    })
}

#[derive(Debug, Clone, PartialEq)]
pub struct StoredServer {
    pub address: String,
    pub routes: VoiceServerRoutes,
    pub routes_json: Value,
    pub server_id: Option<String>,
}

pub struct VoiceServerPreferenceStore {
    path: PathBuf,
    server: Mutex<Option<StoredServer>>,
    writes: tokio::sync::Mutex<()>,
}

impl VoiceServerPreferenceStore {
    pub fn new(path: PathBuf) -> Self {
        Self { path, server: Mutex::new(None), writes: tokio::sync::Mutex::new(()) }
    }

    pub fn load(&self) -> VoiceResult<()> {
        let Some(parsed) = read_json(&self.path)? else { return Ok(()) };
        let Some(record) = version_one(&parsed) else { return Ok(()) };
        let decoded = match record.get("server") {
            Some(Value::Null) => Some(None),
            Some(Value::Object(server)) => {
                let address = server.get("address").and_then(Value::as_str);
                let routes = contract::voice_server_routes(server.get("routes"));
                match (address, routes) {
                    (Some(address), Some(routes)) if crate::js::length(address) <= contract::server_limits::ADDRESS => {
                        Some(Some(StoredServer {
                            address: address.to_owned(),
                            routes,
                            routes_json: server.get("routes").cloned().unwrap_or(Value::Null),
                            server_id: server
                                .get("serverId")
                                .and_then(Value::as_str)
                                .filter(|id| crate::inputs::is_server_id(id))
                                .map(str::to_owned),
                        }))
                    }
                    _ => None,
                }
            }
            _ => None,
        };
        if let Some(server) = decoded {
            *self.server.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = server;
        }
        Ok(())
    }

    pub fn get(&self) -> Option<StoredServer> {
        self.server.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clone()
    }

    pub async fn set(&self, server: Option<(String, VoiceServerRoutes)>) -> VoiceResult<()> {
        let stored = server.map(|(address, routes)| StoredServer {
            routes_json: routes.to_json(),
            address,
            routes,
            server_id: None,
        });
        self.store(stored).await
    }

    pub async fn set_joined(&self, server_id: String, routes: VoiceServerRoutes) -> VoiceResult<()> {
        let address = String::new();
        self.store(Some(StoredServer { routes_json: routes.to_json(), address, routes, server_id: Some(server_id) })).await
    }

    async fn store(&self, stored: Option<StoredServer>) -> VoiceResult<()> {
        let _write = self.writes.lock().await;
        let server_json = match &stored {
            Some(server) => {
                let mut saved = json!({ "address": server.address, "routes": server.routes_json });
                if let Some(server_id) = &server.server_id {
                    saved["serverId"] = json!(server_id);
                }
                saved
            }
            None => Value::Null,
        };
        let path = self.path.clone();
        blocking(move || write_json(&path, &json!({ "version": 1, "server": server_json }))).await?;
        *self.server.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = stored;
        Ok(())
    }
}

/// The app's secret cipher (`secretCipher` of the Electron app).
pub type SharedCipher = Arc<dyn Cipher + Sync>;

/// A sealed API key file (`{version: 1, key: <base64 of the sealed key>}`).
pub struct ApiKeyStore {
    path: PathBuf,
    cipher: SharedCipher,
    key: Mutex<Option<String>>,
    writes: tokio::sync::Mutex<()>,
    /// The app's log redaction (`registerSecretValue`): the loaded key and every saved key.
    secrets: Option<crate::server::SecretSink>,
}

/// Why a key could not be saved: a `PreferenceFileFailure` (`error.app.secretStorageUnavailable`, or the file
/// error), which `savedKeyError` words, or an error of the cipher, which the TypeScript store throws as it is.
#[derive(Debug, Clone)]
pub enum KeySaveFailure {
    File(VoiceError),
    Cipher(VoiceError),
}

impl ApiKeyStore {
    pub fn new(path: PathBuf, cipher: SharedCipher) -> Self {
        Self { path, cipher, key: Mutex::new(None), writes: tokio::sync::Mutex::new(()), secrets: None }
    }

    /// Registers the loaded key and each saved key with the app's log redaction, as `VoiceApiKeyStore` calls
    /// `registerSecretValue`.
    pub fn with_secret_sink(mut self, secrets: crate::server::SecretSink) -> Self {
        self.secrets = Some(secrets);
        self
    }

    fn register_secret(&self, key: &str) {
        if let Some(secrets) = &self.secrets {
            secrets(key);
        }
    }

    pub fn load(&self) -> VoiceResult<()> {
        let sealed = read_json(&self.path)?.and_then(|parsed| {
            let record = version_one(&parsed)?;
            record.get("key").and_then(Value::as_str).map(str::to_owned)
        });
        let Some(sealed) = sealed else { return Ok(()) };
        let decrypted = self.cipher.decrypt(&bytes::node_base64(&sealed));
        let key = decrypted.ok().filter(|key| !key.is_empty());
        if let Some(key) = &key {
            self.register_secret(key);
        }
        *self.key.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = key;
        Ok(())
    }

    pub fn get(&self) -> Option<String> {
        self.key.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clone()
    }

    pub async fn set(&self, key: Option<String>) -> Result<(), KeySaveFailure> {
        let _write = self.writes.lock().await;
        let path = self.path.clone();
        match &key {
            None => blocking(move || {
                codebot_services::fsutil::remove_file(&path).map_err(|error| VoiceError::io(&error, "rm", &path))
            })
            .await
            .map_err(KeySaveFailure::File)?,
            Some(key) => {
                if !self.cipher.can_persist() {
                    return Err(KeySaveFailure::File(VoiceError::text("error.app.secretStorageUnavailable")));
                }
                self.register_secret(key);
                let sealed = self.cipher.encrypt(key).map_err(|error| KeySaveFailure::Cipher(VoiceError::new(error.message)))?;
                let file = json!({ "version": 1, "key": STANDARD.encode(sealed) });
                blocking(move || write_json(&path, &file)).await.map_err(KeySaveFailure::File)?;
            }
        }
        *self.key.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = key;
        Ok(())
    }
}

/// `savedKeyError(cause, provider)`.
pub fn saved_key_error(failure: &KeySaveFailure, provider: &str) -> VoiceError {
    let failure = match failure {
        KeySaveFailure::Cipher(error) => return error.clone(),
        KeySaveFailure::File(error) => error,
    };
    let unavailable = crate::text::text("error.app.secretStorageUnavailable");
    if failure.message == unavailable {
        return VoiceError::new(unavailable);
    }
    VoiceError::text_with("error.voice.cloud.keySaveFailed", &[("provider", contract::provider_name(provider))])
}

/// Runs file work off the async threads.
pub async fn blocking<T: Send + 'static>(work: impl FnOnce() -> VoiceResult<T> + Send + 'static) -> VoiceResult<T> {
    tokio::task::spawn_blocking(work).await.unwrap_or_else(|error| Err(VoiceError::new(error.to_string())))
}

/// `APP_LANGUAGES` (app-language.ts).
const APP_LANGUAGES: [&str; 16] =
    ["system", "en", "ar", "de", "es", "fr", "he", "it", "ja", "ko", "nl", "pl", "pt", "ru", "tr", "zh"];

/// The app language of `codebot-language-preference-v1.json`, `system` when it has none.
pub fn app_language(user_data: &Path) -> String {
    let parsed = read_json(&user_data.join("codebot-language-preference-v1.json")).ok().flatten();
    parsed
        .as_ref()
        .and_then(version_one)
        .and_then(|record| record.get("language").and_then(Value::as_str))
        .filter(|language| APP_LANGUAGES.contains(language))
        .unwrap_or("system")
        .to_owned()
}

/// `app.getLocale()` from the process environment: `LC_ALL`, `LC_MESSAGES` or `LANG` (`de_DE.UTF-8` gives `de-DE`),
/// else `en-US`.
pub fn system_locale() -> String {
    ["LC_ALL", "LC_MESSAGES", "LANG"]
        .iter()
        .filter_map(|name| std::env::var(name).ok())
        .map(|value| value.split(['.', '@']).next().unwrap_or_default().replace('_', "-"))
        .find(|value| !value.is_empty() && value != "C" && value != "POSIX")
        .unwrap_or_else(|| "en-US".to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// RP-017: `VoiceApiKeyStore` calls `registerSecretValue` for the loaded key and for each saved key (not for a
    /// removal, and not when the key cannot be stored).
    #[tokio::test]
    async fn api_keys_reach_the_log_redaction() {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("voice-api-key.json");
        let seen: Arc<Mutex<Vec<String>>> = Arc::default();
        let store = |persist: bool| {
            let sink = Arc::clone(&seen);
            ApiKeyStore::new(path.clone(), Arc::new(codebot_services::FakeCipher { persist }))
                .with_secret_sink(Arc::new(move |key: &str| sink.lock().unwrap().push(key.to_owned())))
        };
        let first = store(true);
        first.load().unwrap();
        assert!(seen.lock().unwrap().is_empty(), "no file, nothing to register");
        first.set(Some("sk-saved-1".into())).await.unwrap();
        assert!(store(false).set(Some("sk-refused".into())).await.is_err());
        let second = store(true);
        second.load().unwrap();
        assert_eq!(second.get().as_deref(), Some("sk-saved-1"));
        second.set(None).await.unwrap();
        assert_eq!(*seen.lock().unwrap(), ["sk-saved-1", "sk-saved-1"]);
    }
}
