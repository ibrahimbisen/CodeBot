//! `RemoteDesktopManager` (`src/main/remote-desktop-manager.ts`): the remote desktop sessions that this app has
//! opened, one per server at most, and the `changed` event with the list. The sessions of the local server are the
//! host's local test sessions; the others go to the joined server (`application-services.ts`, the
//! `RemoteDesktopServers` of the manager).
use crate::LOCAL_SERVER_ID;
use crate::decode::REMOTE_DESKTOP_ERROR_CODES;
use crate::error::{Failure, Outcome};
use crate::host_borrow::handlers::service_failure;
use crate::texts::text;
use crate::urls::encode_uri_component;
use codebot_app_services::{AppServices, RemoteRequestInit};
use serde_json::{Map, Value, json};
use std::sync::{Arc, Mutex, PoisonError};

/// `TEAM_API_ROUTES.remoteScreen` (the routes of the sessions).
pub mod routes {
    pub const SETUP: &str = "/v1/remote-screen/setup";
    pub const TEST: &str = "/v1/remote-screen/test";
    pub const SESSIONS: &str = "/v1/remote-screen/sessions";
    pub const DISPLAY: &str = "/v1/remote-screen/display";
    pub const LOCKED_ACCESS: &str = "/v1/remote-screen/locked-access";
    pub const LOCKED_ACCESS_STATUS: &str = "/v1/remote-screen/locked-access/status";

    /// `remoteScreen.session(sessionId)`.
    pub fn session(session_id: &str) -> String {
        format!("{SESSIONS}/{}", crate::urls::encode_uri_component(session_id))
    }
}

const SESSION_CLOSE_TIMEOUT_MS: u64 = 5_000;

/// The listener of the `changed` event: the new list of sessions.
pub type Changed = Arc<dyn Fn(Value) + Send + Sync>;

/// `decodeVoid` (`remote-host-decoding.ts`): an empty answer.
pub fn decode_void(value: &Value) -> Result<Value, String> {
    if value.is_null() { Ok(Value::Null) } else { Err("The remote server returned data.".to_string()) }
}

/// `RemoteDesktopManager`.
pub struct RemoteDesktopManager {
    services: AppServices,
    /// Session id to `RemoteDesktopSession`, in the order they were added (a JavaScript `Map`).
    sessions: Mutex<Map<String, Value>>,
    changed: Changed,
}

impl RemoteDesktopManager {
    pub fn new(services: AppServices, changed: Changed) -> Arc<Self> {
        Arc::new(Self { services, sessions: Mutex::new(Map::new()), changed })
    }

    fn sessions(&self) -> std::sync::MutexGuard<'_, Map<String, Value>> {
        self.sessions.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// `list()`.
    pub fn list(&self) -> Value {
        Value::Array(self.sessions().values().cloned().collect())
    }

    fn emit_changed(&self) {
        (self.changed)(self.list());
    }

    /// `connect(input)`: the open session of the server, else a new one. A host that refuses with a code of
    /// `REMOTE_DESKTOP_ERROR_CODES` gives `{ status: "refused", errorCode, message }`.
    pub async fn connect(&self, server_id: &str) -> Outcome<Value> {
        let existing = self
            .sessions()
            .values()
            .find(|session| session.get("serverId").and_then(Value::as_str) == Some(server_id))
            .cloned();
        if let Some(session) = existing {
            return Ok(json!({ "status": "connected", "session": session }));
        }
        let session = if server_id == LOCAL_SERVER_ID {
            self.services.host().create_local_remote_desktop_test_session().await.map_err(service_failure)?
        } else {
            match self.services.servers().create_remote_desktop_session(server_id).await {
                Ok(session) => session,
                Err(failure) => {
                    let refused = failure
                        .request_code
                        .as_deref()
                        .and_then(|code| REMOTE_DESKTOP_ERROR_CODES.iter().find(|known| **known == code));
                    return match refused {
                        Some(code) => {
                            Ok(json!({ "status": "refused", "errorCode": code, "message": failure.error.message }))
                        }
                        None => Err(service_failure(failure.error)),
                    };
                }
            }
        };
        let id = session.get("id").and_then(Value::as_str).unwrap_or_default().to_string();
        self.sessions().insert(id, session.clone());
        self.emit_changed();
        Ok(json!({ "status": "connected", "session": session }))
    }

    /// `disconnect(sessionId)`: the session leaves the list at once; closing it on the server may fail silently.
    pub async fn disconnect(&self, session_id: &str) {
        let Some(session) = self.sessions().shift_remove(session_id) else { return };
        self.emit_changed();
        let server_id = session.get("serverId").and_then(Value::as_str).unwrap_or_default();
        let id = session.get("id").and_then(Value::as_str).unwrap_or_default();
        let closed = if server_id == LOCAL_SERVER_ID {
            self.services.host().close_local_remote_desktop_test_session(id).await.map(|_| ())
        } else {
            let init = RemoteRequestInit {
                method: Some("DELETE".to_string()),
                body: None,
                timeout_ms: Some(SESSION_CLOSE_TIMEOUT_MS),
            };
            self.services.servers().request_decoded(server_id, &routes::session(id), init, decode_void).await.map(|_| ())
        };
        if let Err(error) = closed {
            tracing::debug!(error = %error, "a remote desktop session did not close on its server");
        }
    }

    /// `selectDisplay(serverId, displayId)`: the server shows the display; the server's sessions keep it.
    pub async fn select_display(&self, server_id: &str, display_id: &str) -> Outcome<()> {
        if server_id == LOCAL_SERVER_ID {
            return Err(Failure::plain(text("error.app.finishLocalTest")));
        }
        let init = RemoteRequestInit {
            method: Some("PUT".to_string()),
            body: Some(json!({ "displayId": display_id })),
            timeout_ms: None,
        };
        self.services
            .servers()
            .request_decoded(server_id, routes::DISPLAY, init, decode_void)
            .await
            .map_err(service_failure)?;
        for session in self.sessions().values_mut() {
            if session.get("serverId").and_then(Value::as_str) != Some(server_id) {
                continue;
            }
            if let Some(session) = session.as_object_mut() {
                session.insert("selectedDisplayId".to_string(), Value::String(display_id.to_string()));
            }
        }
        self.emit_changed();
        Ok(())
    }

    /// `stop()`: disconnects every session (at the app's stop, `TEARDOWN_ORDER.remoteDesktop`).
    pub async fn stop(&self) {
        let ids: Vec<String> = self.sessions().keys().cloned().collect();
        futures_util::future::join_all(ids.iter().map(|id| self.disconnect(id))).await;
    }
}

/// `encodeURIComponent` of a session id (for tests of the route).
pub fn segment(value: &str) -> String {
    encode_uri_component(value)
}
