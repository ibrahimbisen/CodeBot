//! The app's secret cipher (`secret-storage-cipher.ts`: Electron `safeStorage` plus the `secret-storage.key` file) in
//! Rust, for the stores of this crate. The byte work is `codebot_os::safe_storage`.
//!
//! The Electron app passes a `storage` object with each call (`StorageParams`): the platform, `app.getName()`,
//! the user data folder, the key file path, `app.isReady()` and what `safeStorage.isEncryptionAvailable()` said
//! (hosted mode: Rust never makes a Keychain item, `Local State` key or keyring password then). One `SecretStorage`
//! per app and key file lives for the process, so the Keychain or keyring is read at most once, like Electron.
//!
//! When Rust cannot get the key that Electron has (for example the macOS Keychain prompt for the Rust binary was
//! denied), calls fail with [`NOT_RUN`] before anything changed, and the app runs its TypeScript code.
use crate::{Cipher, NOT_RUN, ServiceError};
use codebot_os::safe_storage::keyring::LinuxBackend;
use codebot_os::safe_storage::secret_storage::{SecretStorage, SecretStorageError};
use codebot_os::safe_storage::{self as safe, HostState, KeyLoader, Platform, SafeStorage, SystemKeys};
use serde_json::Value;
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, LazyLock, Mutex, OnceLock};

/// Where the keys come from. Only the entry points of the app choose the system key store
/// (`codebot_core::channels::use_system_keys`, which also turns on `codebot_os::system_key_store`); `services-probe`
/// and the tests use a fixed password, so that no test ever reads a real Keychain item or keyring (review W-11).
#[derive(Debug, Clone)]
pub enum KeySource {
    System,
    /// `codebot_os::safe_storage::test_keys(platform, password)`; `None`: no key at all (every derivation fails).
    Test(Option<String>),
}

static KEY_SOURCE: OnceLock<KeySource> = OnceLock::new();

/// Chooses the key source for this process, before the first key is read. Returns false when a source was chosen
/// already (the first choice stays).
pub fn set_key_source(source: KeySource) -> bool {
    KEY_SOURCE.set(source).is_ok()
}

/// The key source of this process, once chosen or used. A process that chose none has no key at all
/// (`KeySource::Test(None)`): a test, tool or recorder never reaches a real key store by default.
pub fn chosen_key_source() -> Option<&'static KeySource> {
    KEY_SOURCE.get()
}

fn key_source() -> &'static KeySource {
    KEY_SOURCE.get_or_init(|| KeySource::Test(None))
}

/// The `storage` parameter of the store methods.
#[derive(Debug, Clone, PartialEq)]
pub struct StorageParams {
    pub platform: Platform,
    pub app_name: String,
    pub user_data: PathBuf,
    pub key_path: PathBuf,
    pub linux_backend: Option<LinuxBackend>,
    pub host: HostState,
    /// The text the app throws when no secret can be kept (`error.app.secretStorageUnavailable`).
    pub unavailable_message: String,
}

fn invalid(text: &str) -> ServiceError {
    ServiceError::invalid(text)
}

impl StorageParams {
    pub fn parse(value: &Value) -> Result<Self, ServiceError> {
        let text = |name: &str| value.get(name).and_then(Value::as_str).ok_or_else(|| invalid(&format!("Parameter storage.{name} must be text.")));
        let absolute = |name: &str| -> Result<PathBuf, ServiceError> {
            let path = PathBuf::from(text(name)?);
            if path.is_absolute() { Ok(path) } else { Err(invalid(&format!("Parameter storage.{name} must be an absolute path."))) }
        };
        let platform = Platform::parse(text("platform")?).ok_or_else(|| invalid("Parameter storage.platform is not darwin, win32 or linux."))?;
        let linux_backend = match value.get("linuxBackend") {
            None | Some(Value::Null) => None,
            Some(Value::String(name)) => LinuxBackend::parse(name),
            Some(_) => return Err(invalid("Parameter storage.linuxBackend must be text.")),
        };
        let available = match value.get("available") {
            None | Some(Value::Null) => None,
            Some(Value::Bool(on)) => Some(*on),
            Some(_) => return Err(invalid("Parameter storage.available must be true, false or null.")),
        };
        Ok(Self {
            platform,
            app_name: text("appName")?.to_owned(),
            user_data: absolute("userData")?,
            key_path: absolute("keyPath")?,
            linux_backend,
            host: HostState { ready: value.get("ready").and_then(Value::as_bool).unwrap_or(false), available },
            unavailable_message: value.get("unavailableMessage").and_then(Value::as_str).unwrap_or_default().to_owned(),
        })
    }
}

/// One `SecretStorage` per app, user data folder, key file, Linux backend and mode, for the life of the process.
type StorageKey = (Platform, String, PathBuf, PathBuf, Option<LinuxBackend>, bool);
static STORAGES: LazyLock<Mutex<HashMap<StorageKey, Arc<SecretStorage>>>> = LazyLock::new(|| Mutex::new(HashMap::new()));

fn loader(params: &StorageParams) -> KeyLoader {
    let platform = params.platform;
    match key_source().clone() {
        KeySource::System => SystemKeys {
            platform,
            app_name: params.app_name.clone(),
            user_data: params.user_data.clone(),
            linux_backend: params.linux_backend,
            // Hosted mode (the app said what Electron has): never make a key.
            create: params.host.available.is_none(),
        }
        .loader(),
        KeySource::Test(Some(password)) => Box::new(move || Ok(safe::test_keys(platform, &password))),
        KeySource::Test(None) => Box::new(|| Err("This process has no key source.".to_owned())),
    }
}

fn storage_for(params: &StorageParams) -> Arc<SecretStorage> {
    let key = (params.platform, params.app_name.clone(), params.user_data.clone(), params.key_path.clone(), params.linux_backend, params.host.available.is_some());
    let mut storages = STORAGES.lock().unwrap_or_else(|e| e.into_inner());
    storages
        .entry(key)
        .or_insert_with(|| Arc::new(SecretStorage::new(params.key_path.clone(), params.platform, Arc::new(SafeStorage::new(loader(params))))))
        .clone()
}

fn service_error(error: SecretStorageError) -> ServiceError {
    match error {
        SecretStorageError::Failed(text) => ServiceError::failed(text),
        SecretStorageError::NotRun(reason) => ServiceError::new(NOT_RUN, reason),
    }
}

/// The cipher of one call: `SecretStorage.cipher(unavailableMessage)` with the host state of the call.
#[derive(Clone)]
pub struct AppCipher {
    storage: Arc<SecretStorage>,
    host: HostState,
    unavailable_message: String,
}

impl AppCipher {
    pub fn open(params: &StorageParams) -> Self {
        Self { storage: storage_for(params), host: params.host, unavailable_message: params.unavailable_message.clone() }
    }
    pub fn from_value(storage: Option<&Value>) -> Result<Self, ServiceError> {
        Ok(Self::open(&StorageParams::parse(storage.ok_or_else(|| invalid("Missing parameter storage."))?)?))
    }
    /// Hosted mode: gets Electron's key now when Electron has one; `Err` with the reason when Rust cannot.
    pub fn prepare(&self) -> Result<(), String> {
        self.storage.prepare(self.host)
    }

    pub fn read_again(&self) {
        self.storage.read_again();
    }

    pub fn store_silent(&self) -> bool {
        self.storage.store_silent()
    }

    /// The key file was made during this call: `"unavailable"` or `"decrypt"` (the app logs its warning then).
    pub fn key_file_made(&self) -> Value {
        self.storage.take_made_key_file().map_or(Value::Null, |reason| Value::String(reason.name().to_owned()))
    }
}

impl Cipher for AppCipher {
    fn can_persist(&self) -> bool {
        self.storage.can_persist(self.host)
    }
    fn encrypt(&self, plain: &str) -> Result<Vec<u8>, ServiceError> {
        self.storage.encrypt(plain, self.host, &self.unavailable_message).map_err(service_error)
    }
    fn decrypt(&self, sealed: &[u8]) -> Result<String, ServiceError> {
        self.storage.decrypt(sealed, self.host).map_err(service_error)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn params(folder: &std::path::Path, platform: &str, available: Value) -> Value {
        json!({
            "platform": platform, "appName": "CodeBot Cipher Test", "userData": folder, "keyPath": folder.join("secret-storage.key"),
            "ready": true, "available": available, "linuxBackend": null, "unavailableMessage": "No secure storage.",
        })
    }

    #[test]
    fn parses_the_storage_parameter() {
        let folder = tempfile::tempdir().unwrap();
        let parsed = StorageParams::parse(&params(folder.path(), "linux", json!(true))).unwrap();
        assert_eq!(parsed.platform, Platform::Linux);
        assert_eq!(parsed.host, HostState { ready: true, available: Some(true) });
        assert_eq!(parsed.unavailable_message, "No secure storage.");
        let mut relative = params(folder.path(), "darwin", Value::Null);
        relative["keyPath"] = json!("secret-storage.key");
        assert_eq!(StorageParams::parse(&relative).unwrap_err().message, "Parameter storage.keyPath must be an absolute path.");
        assert!(StorageParams::parse(&params(folder.path(), "aix", Value::Null)).is_err());
        let mut backend = params(folder.path(), "linux", Value::Null);
        backend["linuxBackend"] = json!("kwallet6");
        assert_eq!(StorageParams::parse(&backend).unwrap().linux_backend, Some(LinuxBackend::Kwallet6));
    }

    #[test]
    fn hosted_mode_without_a_key_is_not_run_and_writes_nothing() {
        // A process that chose no key source has no key (`KeySource::Test(None)`), like a denied Keychain prompt.
        let folder = tempfile::tempdir().unwrap();
        let cipher = AppCipher::from_value(Some(&params(folder.path(), "darwin", json!(true)))).unwrap();
        assert!(cipher.can_persist());
        let error = cipher.encrypt("x").unwrap_err();
        assert_eq!(error.code, NOT_RUN);
        assert_eq!(cipher.decrypt(b"v10abcdefghijklmnop").unwrap_err().code, NOT_RUN);
        assert!(!folder.path().join("secret-storage.key").exists());
        assert_eq!(cipher.key_file_made(), Value::Null);
    }

    #[test]
    fn the_stores_stop_with_not_run_instead_of_dropping_values() {
        let folder = tempfile::tempdir().unwrap();
        let agents = folder.path().join("custom-agents.json");
        let agents_file = r#"{"version":1,"agents":[{"id":"custom-a","name":"A","command":"a","args":[],"envNames":["K"],"usagePrompt":null,"secret":"djEwAAAAAAAAAAAAAAAAAAAAAAA="}]}"#;
        std::fs::write(&agents, agents_file).unwrap();
        let hosted = params(folder.path(), "darwin", json!(true));
        let call = |method: &str, extra: Value| {
            let mut params = extra;
            params["storage"] = hosted.clone();
            crate::dispatch::call(method, &params)
        };
        // Electron has the key, Rust does not: the app must read the file itself (values would be lost otherwise).
        assert_eq!(call("services:agents.load", json!({ "path": agents })).unwrap_err().code, NOT_RUN);
        // The state the TypeScript store read itself; a new value needs the cipher.
        let state = json!({ "readOnly": false, "entries": [{
            "stored": { "id": "custom-a", "name": "A", "command": "a", "args": [], "envNames": ["K"], "usagePrompt": null, "secret": "djEwAAAAAAAAAAAAAAAAAAAAAAA=" },
            "values": { "K": "v" },
        }] });
        let input = json!({ "id": "custom-b", "name": "B", "command": "b", "args": [], "env": [{ "name": "K2", "value": "x" }], "usagePrompt": null });
        assert_eq!(call("services:agents.save", json!({ "path": agents, "state": state, "input": input })).unwrap_err().code, NOT_RUN);
        assert_eq!(std::fs::read_to_string(&agents).unwrap(), agents_file, "nothing written");
        let github = folder.path().join("github.json");
        std::fs::write(&github, r#"{"version":1,"record":"djEwAAAAAAAAAAAAAAAAAAAAAAA="}"#).unwrap();
        assert_eq!(call("services:connectors.load", json!({ "kind": "github", "path": github })).unwrap_err().code, NOT_RUN);
        let record = json!({ "token": "t", "accountId": null, "connectedAt": 1 });
        assert_eq!(call("services:connectors.write", json!({ "kind": "onepassword", "path": folder.path().join("op.json"), "record": record })).unwrap_err().code, NOT_RUN);
        assert!(!folder.path().join("op.json").exists());
        // Electron has no key either: Electron's own failure, so the values are null and the record unreadable.
        let off = params(folder.path(), "darwin", json!(false));
        let loaded = crate::dispatch::call("services:agents.load", &json!({ "path": agents, "storage": off })).unwrap();
        assert_eq!(loaded["entries"][0]["values"], Value::Null);
        let github_off = crate::dispatch::call("services:connectors.load", &json!({ "kind": "github", "path": github, "storage": off })).unwrap();
        assert_eq!(github_off["error"], "The GitHub connection file is unreadable.");
    }
}
