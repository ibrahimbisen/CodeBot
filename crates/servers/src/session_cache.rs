//! `remote-session-cache.ts`: the logical sessions of the `webrtc-v2` servers between runs of the app
//! (`codebot-remote-sessions-v1.bin`, encrypted with the app's secret cipher, base64). A restart connects again with
//! the kept session (no new session at the account service) while it has more than 30 s left. The preference
//! `keepBetweenRuns` (`app:set-remote-session-reuse`) turns it off; off, the file is removed.
use crate::store::TokenCipher;
use base64::Engine;
use serde_json::{Map, Value, json};
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

/// `REMOTE_SESSIONS_FILE` (application-services.ts).
pub const REMOTE_SESSIONS_FILE: &str = "codebot-remote-sessions-v1.bin";
const CACHE_VERSION: i64 = 1;

/// `CachedRemoteSession`.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct CachedSession {
    pub session_id: String,
    pub expires_at: f64,
}

#[derive(Debug, Clone, PartialEq)]
struct CacheState {
    principal_id: String,
    signal_url: Option<String>,
    sessions: BTreeMap<String, CachedSession>,
}

struct Inner {
    path: PathBuf,
    cipher: Arc<dyn TokenCipher>,
    enabled: bool,
    loaded: bool,
    state: Option<CacheState>,
}

/// `RemoteSessionCache`. Cheap to clone.
#[derive(Clone)]
pub(crate) struct SessionCache {
    inner: Arc<Mutex<Inner>>,
    /// `#writes`: one change at a time.
    writes: Arc<tokio::sync::Mutex<()>>,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

impl SessionCache {
    pub(crate) fn new(path: PathBuf, cipher: Arc<dyn TokenCipher>, enabled: bool) -> Self {
        Self {
            inner: Arc::new(Mutex::new(Inner { path, cipher, enabled, loaded: false, state: None })),
            writes: Arc::new(tokio::sync::Mutex::new(())),
        }
    }

    /// `canPersist()`: on, and the cipher works.
    pub(crate) fn can_persist(&self) -> bool {
        let inner = lock(&self.inner);
        inner.enabled && inner.cipher.encrypt("").is_ok()
    }

    /// `load()`: the file is read once (off: it is removed).
    pub(crate) async fn load(&self) {
        let (path, cipher, enabled) = {
            let inner = lock(&self.inner);
            if inner.loaded {
                return;
            }
            (inner.path.clone(), Arc::clone(&inner.cipher), inner.enabled)
        };
        let read = tokio::task::spawn_blocking(move || {
            if !enabled {
                let _ = std::fs::remove_file(&path);
                return None;
            }
            let encrypted = std::fs::read_to_string(&path).ok()?;
            let bytes = base64::engine::general_purpose::STANDARD.decode(encrypted.trim()).ok()?;
            let text = cipher.decrypt(&bytes).ok()?;
            decode_cache(&serde_json::from_str(&text).ok()?)
        })
        .await
        .ok()
        .flatten();
        let mut inner = lock(&self.inner);
        if !inner.loaded {
            inner.loaded = true;
            if inner.state.is_none() {
                inner.state = read;
            }
        }
    }

    /// `get(principalId, hostId)`.
    pub(crate) fn get(&self, principal_id: &str, host_id: &str) -> Option<CachedSession> {
        let inner = lock(&self.inner);
        let state = inner.state.as_ref().filter(|state| inner.enabled && state.principal_id == principal_id)?;
        state.sessions.get(host_id).cloned()
    }

    /// `signalUrl(principalId)`.
    pub(crate) fn signal_url(&self, principal_id: &str) -> Option<String> {
        let inner = lock(&self.inner);
        inner.state.as_ref().filter(|state| inner.enabled && state.principal_id == principal_id)?.signal_url.clone()
    }

    /// `set(principalId, hostId, session, signalUrl)`.
    pub(crate) async fn set(&self, principal_id: &str, host_id: &str, session: CachedSession, signal_url: &str) {
        self.change(|state| {
            if state.as_ref().is_none_or(|state| state.principal_id != principal_id) {
                *state = Some(CacheState { principal_id: principal_id.to_string(), signal_url: None, sessions: BTreeMap::new() });
            }
            let Some(state) = state.as_mut() else { return false };
            if state.signal_url.as_deref() == Some(signal_url) && state.sessions.get(host_id) == Some(&session) {
                return false;
            }
            state.signal_url = Some(signal_url.to_string());
            state.sessions.insert(host_id.to_string(), session);
            true
        })
        .await;
    }

    /// `delete(hostId)` without the file: no new connection uses the session from now on. [`Self::save`] writes the file.
    pub(crate) fn forget(&self, host_id: &str) -> bool {
        lock(&self.inner).state.as_mut().is_some_and(|state| state.sessions.remove(host_id).is_some())
    }

    pub(crate) async fn save(&self) {
        let _permit = self.writes.lock().await;
        self.write().await;
    }

    /// `delete(hostId)`.
    pub(crate) async fn delete(&self, host_id: &str) {
        self.change(|state| state.as_mut().is_some_and(|state| state.sessions.remove(host_id).is_some())).await;
    }

    /// `clear()`.
    pub(crate) async fn clear(&self) {
        self.change(|state| {
            *state = None;
            true
        })
        .await;
    }

    /// `setEnabled(enabled)`: the file is written again (off: removed).
    pub(crate) async fn set_enabled(&self, enabled: bool) {
        let _permit = self.writes.lock().await;
        self.load().await;
        lock(&self.inner).enabled = enabled;
        self.write().await;
    }

    /// `#change(update)`.
    async fn change(&self, update: impl FnOnce(&mut Option<CacheState>) -> bool) {
        let _permit = self.writes.lock().await;
        self.load().await;
        let write = {
            let mut inner = lock(&self.inner);
            update(&mut inner.state) && inner.enabled
        };
        if write {
            self.write().await;
        }
    }

    /// `#write()`: no session or no persistence removes the file.
    async fn write(&self) {
        let persist = self.can_persist();
        let (path, content) = {
            let inner = lock(&self.inner);
            let content = inner.state.as_ref().filter(|state| persist && !state.sessions.is_empty()).and_then(|state| {
                let sessions: Map<String, Value> = state
                    .sessions
                    .iter()
                    .map(|(host_id, session)| {
                        (host_id.clone(), json!({ "sessionId": session.session_id, "expiresAt": session.expires_at }))
                    })
                    .collect();
                let text = json!({
                    "version": CACHE_VERSION,
                    "principalId": state.principal_id,
                    "signalUrl": state.signal_url,
                    "sessions": sessions,
                })
                .to_string();
                inner.cipher.encrypt(&text).ok().map(|bytes| base64::engine::general_purpose::STANDARD.encode(bytes))
            });
            (inner.path.clone(), content)
        };
        let _ = tokio::task::spawn_blocking(move || match content {
            Some(content) => {
                let _ = codebot_services::fsutil::write_atomically(&path, &content, true);
            }
            None => {
                let _ = std::fs::remove_file(&path);
            }
        })
        .await;
    }
}

/// `decodeCache(value)`.
fn decode_cache(value: &Value) -> Option<CacheState> {
    let record = value.as_object()?;
    if record.get("version").and_then(Value::as_i64) != Some(CACHE_VERSION) {
        return None;
    }
    let principal_id = record.get("principalId").and_then(Value::as_str)?.to_string();
    let sessions = record
        .get("sessions")?
        .as_object()?
        .iter()
        .filter_map(|(host_id, session)| {
            let session_id = session.get("sessionId").and_then(Value::as_str).filter(|id| !id.is_empty())?;
            let expires_at = session.get("expiresAt").and_then(Value::as_f64).filter(|at| at.is_finite())?;
            Some((host_id.clone(), CachedSession { session_id: session_id.to_string(), expires_at }))
        })
        .collect();
    let signal_url = record
        .get("signalUrl")
        .and_then(Value::as_str)
        .filter(|url| url::Url::parse(url).is_ok_and(|url| matches!(url.scheme(), "wss" | "ws")))
        .map(str::to_string);
    Some(CacheState { principal_id, signal_url, sessions })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::error::Outcome;

    struct Plain;

    impl TokenCipher for Plain {
        fn encrypt(&self, value: &str) -> Outcome<Vec<u8>> {
            Ok(value.as_bytes().to_vec())
        }
        fn decrypt(&self, value: &[u8]) -> Outcome<String> {
            Ok(String::from_utf8_lossy(value).into_owned())
        }
    }

    #[tokio::test]
    async fn a_session_is_kept_for_the_next_run_and_removed_when_off() {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join(REMOTE_SESSIONS_FILE);
        let cache = SessionCache::new(path.clone(), Arc::new(Plain), true);
        let session = CachedSession { session_id: "s1".into(), expires_at: 9e12 };
        cache.set("p", "h", session.clone(), "wss://signal.example/").await;
        let next = SessionCache::new(path.clone(), Arc::new(Plain), true);
        next.load().await;
        assert_eq!(next.get("p", "h"), Some(session));
        assert_eq!(next.get("other", "h"), None);
        assert_eq!(next.signal_url("p").as_deref(), Some("wss://signal.example/"));
        next.set_enabled(false).await;
        assert!(!path.exists());
        assert_eq!(next.get("p", "h"), None);
    }
}
