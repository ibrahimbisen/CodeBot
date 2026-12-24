//! The parts of the app that other streams own, as the manager and the handlers use them.
//!
//! The host (`HostService`) and the account (`CentralAuthManager`) are the shared services of `codebot_app_services`,
//! read at each call. This module has what they do not: the status of the local server before the host service is
//! installed ([`local_host_status`]), the servers that run on this computer ([`LocalServers`]) and the app's token
//! cipher ([`AppTokenCipher`]).
use crate::error::{Failure, Outcome};
use crate::store::TokenCipher;
use codebot_app_services::{AppServices, ServiceError};
use codebot_services::Cipher;
use serde_json::{Value, json};
use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::Mutex;

/// A boxed future of a port.
pub type Fut<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

impl From<ServiceError> for Failure {
    fn from(error: ServiceError) -> Self {
        Failure::Referenced { message: error.message, reference: error.reference }
    }
}

pub struct LocalChatSources {
    pub agents: Value,
    pub reads: Value,
    pub channels: Value,
    pub hidden: Value,
    pub snapshot: Value,
}

pub trait LocalChats: Send + Sync {
    fn read(&self) -> Fut<'_, Option<LocalChatSources>>;
}

pub struct NoLocalChats;

impl LocalChats for NoLocalChats {
    fn read(&self) -> Fut<'_, Option<LocalChatSources>> {
        Box::pin(async { None })
    }
}

/// `initialHostStatus(identity, false)` (`host-service.ts`).
pub fn initial_host_status(identity: Option<&codebot_team::store::TeamIdentity>) -> Value {
    json!({
        "phase": if identity.is_some() { "idle" } else { "unconfigured" },
        "configured": identity.is_some(),
        "enabledOnLaunch": identity.is_some_and(|identity| identity.enabled_on_launch),
        "serverId": identity.map(|identity| identity.server_id.clone()),
        "serverName": identity.map(|identity| identity.server_name.clone()),
        "logoUrl": identity
            .and_then(|identity| identity.logo_version.as_deref())
            .filter(|version| !version.is_empty())
            .map(|version| format!("codebot-server-logo://local/logo?v={}", crate::urls::encode_uri_component(version))),
        "appearance": identity.and_then(|identity| identity.appearance.clone()),
        "apiUrl": null,
        "apiOnline": false,
        "remoteDesktopReady": false,
        "remoteDesktopScreenRecordingDenied": false,
        "remoteDesktopNeedsX11Session": false,
        "remoteDesktopUnattended": false,
        "remoteDesktopActiveSessions": 0,
        "remoteDesktopMaxSessions": 4,
        "message": null,
    })
}

/// The team identity of this computer, read only (`codebot-team-server-v2.json`).
pub fn team_identity(user_data: &Path) -> Option<codebot_team::store::TeamIdentity> {
    let mut store = codebot_team::store::TeamStore::open(user_data.join(codebot_team::store::TEAM_STORE_FILE));
    store.load_read_only();
    store.identity()
}

/// `host.getStatus()`. Until the host service is installed, the status of a host that has not started yet, from the
/// team identity of this computer: what Electron's host gives before its start.
pub async fn local_host_status(services: &AppServices, user_data: Option<&Path>) -> Value {
    match services.host().get_status().await {
        Ok(status) => status,
        Err(_) => {
            let identity = match user_data {
                Some(folder) => {
                    let folder = folder.to_path_buf();
                    tokio::task::spawn_blocking(move || team_identity(&folder)).await.ok().flatten()
                }
                None => None,
            };
            initial_host_status(identity.as_ref())
        }
    }
}

/// `LocalServers` (the servers that run on this computer, `local-servers.ts`).
pub trait LocalServers: Send + Sync {
    /// `startStopped(serverId)`: the summary of a stopped server of this computer that was started, else `None`.
    fn start_stopped(&self, server_id: String) -> Fut<'_, Outcome<Option<Value>>>;
}

/// No servers on this computer.
pub struct NoLocalServers;

impl LocalServers for NoLocalServers {
    fn start_stopped(&self, _server_id: String) -> Fut<'_, Outcome<Option<Value>>> {
        Box::pin(async { Ok(None) })
    }
}

/// `safeStorageCipher("error.app.macSecureStorageUnavailable")`: the app's secret cipher, as the core gives it
/// (`channels::Context::cipher`). Calls may block on the system key store.
pub struct AppTokenCipher {
    cipher: Mutex<codebot_services::secret_cipher::AppCipher>,
}

impl AppTokenCipher {
    pub fn new(cipher: codebot_services::secret_cipher::AppCipher) -> Self {
        Self { cipher: Mutex::new(cipher) }
    }
}

impl TokenCipher for AppTokenCipher {
    fn encrypt(&self, value: &str) -> Outcome<Vec<u8>> {
        let cipher = self.cipher.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        cipher.encrypt(value).map_err(|error| Failure::plain(error.message))
    }

    fn decrypt(&self, value: &[u8]) -> Outcome<String> {
        let cipher = self.cipher.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        cipher.decrypt(value).map_err(|error| Failure::plain(error.message))
    }
}

/// The path of the server list in the app data folder.
pub fn servers_file(user_data: &Path) -> PathBuf {
    user_data.join(crate::REMOTE_SERVERS_FILE)
}
