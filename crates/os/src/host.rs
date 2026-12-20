//! Line-JSON host: request `{"id":1,"method":"idle.seconds","params":{}}`, reply
//! `{"id":1,"ok":true,"result":...}` or `{"id":1,"ok":false,"error":{"code":"...","message":"..."}}`.
//! Launcher events are pushed as `{"event":"launcher","payload":{"kind":"stdout",...}}`.
//! Secret values are never logged or echoed except in the reply that asked for them.

use crate::launcher::{Launcher, LauncherEvent, LauncherRequest};
use crate::{idle, machine, notify, resource, secrets};
use base64::Engine;
use base64::engine::general_purpose::STANDARD as B64;
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use tokio::sync::mpsc;

#[derive(Debug, Deserialize)]
pub struct Request {
    pub id: Value,
    pub method: String,
    #[serde(default)]
    pub params: Value,
}

pub struct HostError {
    pub code: &'static str,
    pub message: String,
}

fn bad(message: impl Into<String>) -> HostError {
    HostError { code: "INVALID_PARAMS", message: message.into() }
}

impl From<secrets::SecretError> for HostError {
    fn from(error: secrets::SecretError) -> Self {
        let code = match error {
            secrets::SecretError::NotFound => "NOT_FOUND",
            secrets::SecretError::Decrypt | secrets::SecretError::UnknownFormat => "DECRYPT_FAILED",
            secrets::SecretError::Unavailable(_) => "UNAVAILABLE",
            _ => "SECRET_STORAGE",
        };
        HostError { code, message: error.to_string() }
    }
}

pub struct Host {
    launcher: Launcher,
    /// One machine sampler per data folder (each keeps its own CPU start reading).
    samplers: tokio::sync::Mutex<HashMap<PathBuf, std::sync::Arc<machine::MachineSampler>>>,
}

/// More data folders than this means a caller passes changing paths; the oldest samplers are dropped.
const MAX_SAMPLERS: usize = 8;

fn str_param<'a>(params: &'a Value, key: &str) -> Result<&'a str, HostError> {
    params.get(key).and_then(Value::as_str).ok_or_else(|| bad(format!("missing string `{key}`")))
}

fn blob_param(params: &Value) -> Result<Vec<u8>, HostError> {
    B64.decode(str_param(params, "blob")?).map_err(|_| bad("`blob` is not base64"))
}

impl Host {
    pub fn new(events: mpsc::Sender<LauncherEvent>) -> Self {
        Self { launcher: Launcher::new(events), samplers: tokio::sync::Mutex::default() }
    }

    async fn sampler(&self, data_path: &str) -> std::sync::Arc<machine::MachineSampler> {
        let path = PathBuf::from(data_path);
        let mut samplers = self.samplers.lock().await;
        if !samplers.contains_key(&path) && samplers.len() >= MAX_SAMPLERS {
            samplers.clear();
        }
        samplers.entry(path.clone()).or_insert_with(|| std::sync::Arc::new(machine::MachineSampler::new(path))).clone()
    }

    pub fn launcher(&self) -> &Launcher {
        &self.launcher
    }

    pub async fn call(&self, method: &str, params: Value) -> Result<Value, HostError> {
        match method {
            "host.ping" => Ok(json!({ "pong": true, "platform": std::env::consts::OS })),

            "secrets.keyFile.encrypt" => {
                let cipher = secrets::KeyFileCipher::in_dir(&PathBuf::from(str_param(&params, "userData")?));
                Ok(json!({ "blob": B64.encode(cipher.encrypt(str_param(&params, "value")?)?) }))
            }
            "secrets.keyFile.decrypt" => {
                let cipher = secrets::KeyFileCipher::in_dir(&PathBuf::from(str_param(&params, "userData")?));
                Ok(json!({ "value": cipher.decrypt(&blob_param(&params)?)? }))
            }
            "secrets.osCrypt.decrypt" => {
                let crypt = os_crypt(&params).await?;
                Ok(json!({ "value": crypt.decrypt(&blob_param(&params)?)? }))
            }
            "secrets.osCrypt.encrypt" => {
                let crypt = os_crypt(&params).await?;
                Ok(json!({ "blob": B64.encode(crypt.encrypt(str_param(&params, "value")?)) }))
            }
            "secrets.keyring.set" => {
                secrets::keyring_set(str_param(&params, "service")?, str_param(&params, "account")?, str_param(&params, "value")?).await?;
                Ok(Value::Null)
            }
            "secrets.keyring.get" => {
                let value = secrets::keyring_get(str_param(&params, "service")?, str_param(&params, "account")?).await?;
                Ok(json!({ "value": value }))
            }
            "secrets.keyring.delete" => {
                let deleted = secrets::keyring_delete(str_param(&params, "service")?, str_param(&params, "account")?).await?;
                Ok(json!({ "deleted": deleted }))
            }
            "secrets.claudeCredentials.read" => {
                let suffix = params.get("suffix").and_then(Value::as_str).unwrap_or("").to_owned();
                let account = str_param(&params, "account")?.to_owned();
                // Keychain and Credential Manager calls can wait, so they run off the async workers.
                let text = tokio::task::spawn_blocking(move || secrets::claude_credentials_text(&suffix, &account))
                    .await
                    .map_err(|e| HostError { code: "INTERNAL", message: e.to_string() })??;
                Ok(json!({ "text": text }))
            }

            "notify.show" => {
                let request: notify::NotificationRequest = serde_json::from_value(params).map_err(|e| bad(e.to_string()))?;
                tokio::task::spawn_blocking(move || notify::show(&request))
                    .await
                    .map_err(|e| HostError { code: "INTERNAL", message: e.to_string() })?
                    .map_err(|e| HostError { code: "NOTIFY_FAILED", message: e.to_string() })?;
                Ok(Value::Null)
            }
            "notify.isSupported" => Ok(json!({ "supported": notify::is_supported() })),
            "notify.permission" => {
                let permission = tokio::task::spawn_blocking(notify::permission)
                    .await
                    .map_err(|e| HostError { code: "INTERNAL", message: e.to_string() })?;
                Ok(json!({ "permission": permission, "failure": notify::take_failure() }))
            }
            "notify.settingsUrl" => Ok(json!({ "url": notify::notification_settings_url(str_param(&params, "platform")?) })),

            "idle.seconds" => {
                let seconds = idle::idle_seconds().map_err(|e| HostError { code: "UNAVAILABLE", message: e.to_string() })?;
                Ok(json!({ "seconds": seconds }))
            }
            "idle.state" => {
                let threshold = params.get("thresholdSeconds").and_then(Value::as_u64).ok_or_else(|| bad("missing `thresholdSeconds`"))?;
                let seconds = idle::idle_seconds().map_err(|e| HostError { code: "UNAVAILABLE", message: e.to_string() })?;
                Ok(json!({ "state": idle::idle_state(threshold, seconds), "seconds": seconds }))
            }

            "launcher.request" => {
                let request: LauncherRequest = serde_json::from_value(params).map_err(|e| bad(e.to_string()))?;
                self.launcher.handle(request).await;
                Ok(Value::Null)
            }

            "machine.metrics" => {
                let sampler = self.sampler(str_param(&params, "dataPath")?).await;
                Ok(serde_json::to_value(sampler.read().await).expect("serialize"))
            }
            "machine.load" => {
                let sampler = self.sampler(str_param(&params, "dataPath")?).await;
                Ok(serde_json::to_value(machine::load_reading(&sampler.read().await)).expect("serialize"))
            }

            "resource.system" => Ok(serde_json::to_value(resource::system_memory()).expect("serialize")),
            "resource.processes" => {
                let processes = tokio::task::spawn_blocking(resource::list_processes)
                    .await
                    .map_err(|e| HostError { code: "INTERNAL", message: e.to_string() })?;
                Ok(json!({ "processes": processes }))
            }
            "resource.parsePs" => Ok(json!({ "processes": resource::parse_ps_output(str_param(&params, "text")?) })),
            "resource.providerTrees" => {
                let processes: Vec<resource::OsProcess> =
                    serde_json::from_value(params.get("processes").cloned().unwrap_or_default()).map_err(|e| bad(e.to_string()))?;
                let excluded: HashSet<u32> = serde_json::from_value(params.get("excludedPids").cloned().unwrap_or(json!([]))).map_err(|e| bad(e.to_string()))?;
                let registry: HashMap<u32, String> = params
                    .get("registry")
                    .and_then(Value::as_object)
                    .map(|map| map.iter().filter_map(|(k, v)| Some((k.parse().ok()?, v.as_str()?.to_string()))).collect())
                    .unwrap_or_default();
                let previous: Option<HashMap<u32, f64>> = params
                    .get("previousCpuSeconds")
                    .and_then(Value::as_object)
                    .map(|map| map.iter().filter_map(|(k, v)| Some((k.parse().ok()?, v.as_f64()?))).collect());
                let result = resource::provider_trees(&resource::ProviderTreeInput {
                    processes: &processes,
                    root_pid: params.get("rootPid").and_then(Value::as_u64).ok_or_else(|| bad("missing `rootPid`"))? as u32,
                    excluded_pids: &excluded,
                    registry: &registry,
                    previous_cpu_seconds: previous.as_ref(),
                    elapsed_seconds: params.get("elapsedSeconds").and_then(Value::as_f64).unwrap_or(0.0),
                });
                let cpu: serde_json::Map<String, Value> = result.cpu_seconds.iter().map(|(k, v)| (k.to_string(), json!(v))).collect();
                Ok(json!({ "usage": result.usage, "cpuSeconds": cpu }))
            }
            "resource.deviceClass" => Ok(resource::device_class(
                params.get("totalMemoryBytes").and_then(Value::as_u64).ok_or_else(|| bad("missing `totalMemoryBytes`"))?,
                params.get("cpuCount").and_then(Value::as_u64).ok_or_else(|| bad("missing `cpuCount`"))? as usize,
                str_param(&params, "arch")?,
                params.get("server").and_then(Value::as_bool).unwrap_or(false),
            )),

            other => Err(HostError { code: "METHOD_NOT_FOUND", message: format!("unknown method {other}") }),
        }
    }

    pub async fn respond(&self, request: Request) -> Value {
        match self.call(&request.method, request.params).await {
            Ok(result) => json!({ "id": request.id, "ok": true, "result": result }),
            Err(error) => json!({ "id": request.id, "ok": false, "error": { "code": error.code, "message": error.message } }),
        }
    }
}

fn unsupported(scheme: &str) -> HostError {
    HostError { code: "UNSUPPORTED", message: format!("the scheme {scheme} is not available on this platform") }
}

/// The Chromium os_crypt scheme named by `params.scheme`:
/// - `macos` (password), `linux` (password), `linux-v10` (the fixed "peanuts"), `windows` (raw `masterKey`);
/// - `macos-keychain`: password read from the login Keychain (may ask the user), macOS only;
/// - `linux-secret-service`: password from the Secret Service (`application`, default "OpenBot Code"), else "peanuts"; Linux only;
/// - `windows-local-state`: master key unwrapped with DPAPI from `localState` (a path) or `<userData>/Local State`; Windows only.
async fn os_crypt(params: &Value) -> Result<secrets::OsCrypt, HostError> {
    let scheme = str_param(params, "scheme")?;
    match scheme {
        "macos" => Ok(secrets::OsCrypt::macos_from_password(str_param(params, "password")?)),
        "linux" => Ok(secrets::OsCrypt::linux_from_password(str_param(params, "password")?)),
        "linux-v10" => Ok(secrets::OsCrypt::linux_v10()),
        "windows" => {
            let key = B64.decode(str_param(params, "masterKey")?).map_err(|_| bad("`masterKey` is not base64"))?;
            let key = <[u8; 32]>::try_from(key.as_slice()).map_err(|_| bad("`masterKey` must be 32 bytes"))?;
            Ok(secrets::OsCrypt::windows_from_master_key(key))
        }
        "macos-keychain" => {
            #[cfg(target_os = "macos")]
            {
                let service = params.get("service").and_then(Value::as_str).unwrap_or(secrets::MACOS_SAFE_STORAGE_SERVICE).to_owned();
                // A named account is read as it is; else Electron's order (the " Key" account, then the legacy one).
                let account = params.get("account").and_then(Value::as_str).map(str::to_owned);
                let password = tokio::task::spawn_blocking(move || match account {
                    Some(account) => secrets::keychain_safe_storage_password(&service, &account),
                    None => secrets::electron_safe_storage_password(&service),
                })
                .await
                .map_err(|e| HostError { code: "INTERNAL", message: e.to_string() })??;
                Ok(secrets::OsCrypt::macos_from_password(&password))
            }
            #[cfg(not(target_os = "macos"))]
            Err(unsupported(scheme))
        }
        "linux-secret-service" => {
            #[cfg(any(target_os = "linux", feature = "linux-secrets"))]
            {
                let application = params.get("application").and_then(Value::as_str).unwrap_or(crate::linux::APPLICATION);
                Ok(match crate::linux::chromium_safe_storage_password(application).await? {
                    Some(password) => secrets::OsCrypt::linux_from_password(&password),
                    None => secrets::OsCrypt::linux_v10(),
                })
            }
            #[cfg(not(any(target_os = "linux", feature = "linux-secrets")))]
            Err(unsupported(scheme))
        }
        "windows-local-state" => {
            #[cfg(windows)]
            {
                let path = match params.get("localState").and_then(Value::as_str) {
                    Some(path) => PathBuf::from(path),
                    None => PathBuf::from(str_param(params, "userData")?).join("Local State"),
                };
                Ok(secrets::OsCrypt::windows_from_local_state(&path)?)
            }
            #[cfg(not(windows))]
            Err(unsupported(scheme))
        }
        other => Err(bad(format!("unknown scheme {other}"))),
    }
}
