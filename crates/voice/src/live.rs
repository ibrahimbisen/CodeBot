//! Owned by VOICE-B: live voice (`voice:start-live`, `voice:stop-live`, `voice:keep-recording`, `voice:live-event`),
//! the live voice part of `src/main/ipc/voice-handlers.ts` and its event forwarding (`forwardVoiceLiveEvent` of
//! `renderer-forwarders.ts`, wired in `src/main/index.ts`).
//!
//! The sessions run in the agent service (`AgentService.startLiveVoice`, `stopLiveVoice`, `prepareVoiceRecording`) on
//! this computer, and through the team API (`live-voice-v1`) on a joined server. Both are the shared services of
//! `codebot_app_services`, read at each call: until their owners install them, the calls answer as a not-ready
//! Electron app (`error.app.notReady`; no session to stop; no server).
//!
//! Owners: Electron stops the sessions of a renderer (`WebContents`) when it is destroyed, its renderer process is
//! gone, or its main frame starts a cross-document navigation, and fails a start whose renderer was destroyed
//! meanwhile. The shell tells which window called in the `sender` field of the call (its web view label; the shell
//! sets it and drops a field of the page), and reports windows with [`LiveVoice::release_owner`] (navigation, renderer
//! gone) and [`LiveVoice::owner_destroyed`] (window closed). A call without `sender` counts as one window, `""`.
use crate::contract;
use crate::error::{VoiceError, VoiceResult};
use crate::events::{self, Events};
use crate::inputs;
use crate::js;
use crate::prefs::SpeechPreferenceStore;
use codebot_app_services::{AppServices, RemoteRequestInit, ServiceError, Subscription};
use serde_json::{Map, Value, json};
use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, Weak};

/// `LOCAL_SERVER_ID`.
const LOCAL_SERVER_ID: &str = "local";
/// `LIVE_VOICE_CAPABILITY`.
pub const LIVE_VOICE_CAPABILITY: &str = "live-voice-v1";
/// `LIVE_VOICE_ROUTES.start`.
pub const LIVE_VOICE_START_ROUTE: &str = "/v1/live-voice/start";
/// `LIVE_VOICE_ROUTES.stop`.
pub const LIVE_VOICE_STOP_ROUTE: &str = "/v1/live-voice/stop";
/// `REMOTE_LIVE_START_TIMEOUT_MS`.
const REMOTE_LIVE_START_TIMEOUT_MS: u64 = 60_000;
/// The SDP limit of the team protocol (`SDP_LIMIT` of `live-voice-v1.ts`).
const SDP_LIMIT: usize = 65_536;
/// The field of a call that names the calling window (set by the shell).
pub const SENDER_FIELD: &str = "sender";

/// `isLiveVoiceName(value)`: `LIVE_VOICE_NAMES` of the team protocol (the same names as `CODEX_LIVE_VOICES`).
fn is_live_voice_name(voice: &str) -> bool {
    contract::CODEX_LIVE_VOICES.contains(&voice)
}

fn is_identifier(value: Option<&Value>) -> bool {
    js::string(value).is_some_and(|text| !text.is_empty() && js::length(text) <= 128)
}

/// `decodeLiveVoiceSessionResponse(value)`.
fn decode_session_response(value: &Value) -> Result<Value, String> {
    let record = value.as_object().ok_or("Invalid live voice session.")?;
    let sdp = js::string(record.get("sdp")).filter(|sdp| js::length(sdp) <= SDP_LIMIT);
    match (is_identifier(record.get("sessionId")), sdp) {
        (true, Some(sdp)) => Ok(json!({ "sessionId": record.get("sessionId"), "sdp": sdp })),
        _ => Err("Invalid live voice session.".to_owned()),
    }
}

/// `voiceLiveEventFromWire(event)` of a decoded team `LiveVoiceEvent`.
fn event_from_wire(event: &Value) -> Value {
    let field = |name: &str| event.get(name).cloned().unwrap_or(Value::Null);
    if event.get("kind").and_then(Value::as_str) == Some("transcript") {
        json!({
            "type": "transcript",
            "sessionId": field("sessionId"),
            "role": field("role"),
            "text": field("text"),
            "final": field("final"),
        })
    } else {
        json!({ "type": "ended", "sessionId": field("sessionId"), "error": field("error") })
    }
}

pub(crate) fn service_error(error: ServiceError) -> VoiceError {
    VoiceError { message: error.message, reference: error.reference }
}

/// JavaScript falsiness of a JSON value.
fn falsy(value: &Value) -> bool {
    match value {
        Value::Null => true,
        Value::Bool(flag) => !flag,
        Value::Number(number) => number.as_f64().is_none_or(|number| number == 0.0),
        Value::String(text) => text.is_empty(),
        _ => false,
    }
}

fn sender_of(input: &Value) -> String {
    js::string(input.get(SENDER_FIELD)).unwrap_or_default().to_owned()
}

#[derive(Default)]
struct LiveState {
    /// `liveSessions`: the sessions of each window, in start order.
    owners: HashMap<String, Vec<String>>,
    /// How often each window was destroyed (`event.sender.isDestroyed()` after a start).
    destroyed: HashMap<String, u64>,
    /// `remoteSessions`: the sessions on joined servers and their server, in start order.
    remote: Vec<(String, String)>,
}

struct Inner {
    services: AppServices,
    speech: Arc<SpeechPreferenceStore>,
    events: Events,
    state: Mutex<LiveState>,
    runtime: Option<tokio::runtime::Handle>,
}

impl Inner {
    fn state(&self) -> MutexGuard<'_, LiveState> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn spawn(self: &Arc<Self>, work: impl Future<Output = ()> + Send + 'static) {
        match tokio::runtime::Handle::try_current().ok().or_else(|| self.runtime.clone()) {
            Some(runtime) => {
                runtime.spawn(work);
            }
            None => tracing::warn!("live voice could not stop a session: no async runtime"),
        }
    }

    /// `remoteSessions.get(sessionId)` and its removal.
    fn take_remote(&self, session_id: &str) -> Option<String> {
        let mut state = self.state();
        let at = state.remote.iter().position(|(session, _)| session == session_id)?;
        Some(state.remote.remove(at).1)
    }

    /// `stopLive(sessionId)`.
    async fn stop_live(&self, session_id: &str) -> VoiceResult<()> {
        let server = self.take_remote(session_id);
        self.stop_on(session_id, server).await
    }

    async fn stop_on(&self, session_id: &str, server: Option<String>) -> VoiceResult<()> {
        match server {
            None => self.services.agents().stop_live_voice(session_id, None).await.map_err(service_error),
            Some(server) => self
                .services
                .servers()
                .request(&server, LIVE_VOICE_STOP_ROUTE, RemoteRequestInit::post(json!({ "sessionId": session_id })))
                .await
                .map(drop)
                .map_err(service_error),
        }
    }

    /// `void stopLive(sessionId).catch(() => undefined)`: the remote session is forgotten at once.
    fn stop_in_background(self: &Arc<Self>, session_id: String) {
        let server = self.take_remote(&session_id);
        let inner = Arc::clone(self);
        self.spawn(async move {
            let _ = inner.stop_on(&session_id, server).await;
        });
    }

    /// `stopLiveSessions(owner)`.
    fn stop_owner_sessions(self: &Arc<Self>, owner: &str) {
        let sessions = self.state().owners.get_mut(owner).map(std::mem::take).unwrap_or_default();
        for session in sessions {
            self.stop_in_background(session);
        }
    }

    /// `remoteServers.on("liveVoice", (serverId, event) => ...)`.
    fn remote_event(&self, event: &Value) {
        if event.get("kind").and_then(Value::as_str) == Some("ended")
            && let Some(session) = event.get("sessionId").and_then(Value::as_str)
        {
            self.take_remote(session);
        }
        self.events.emit(events::LIVE_EVENT, event_from_wire(event));
    }

    /// `remoteServers.on("changed", (servers) => ...)`: the sessions of servers that are not online end.
    fn servers_changed(self: &Arc<Self>, servers: &Value) {
        let online: Vec<&str> = servers
            .as_array()
            .into_iter()
            .flatten()
            .filter(|server| server.get("state").and_then(Value::as_str) == Some("online"))
            .filter_map(|server| server.get("id").and_then(Value::as_str))
            .collect();
        let offline: Vec<String> = self
            .state()
            .remote
            .iter()
            .filter(|(_, server)| !online.contains(&server.as_str()))
            .map(|(session, _)| session.clone())
            .collect();
        for session in offline {
            self.stop_in_background(session.clone());
            self.events.emit(events::LIVE_EVENT, json!({ "type": "ended", "sessionId": session, "error": null }));
        }
    }
}

/// The live voice channels.
pub struct LiveVoice {
    inner: Arc<Inner>,
    _subscriptions: Vec<Subscription>,
}

impl LiveVoice {
    /// `services`: the agent service and the remote servers; `speech`: the speech settings (`codexLive`, the voice).
    /// Listens to the live voice events of the agent service and of the remote servers until it is dropped.
    pub fn new(services: AppServices, speech: Arc<SpeechPreferenceStore>, events: Events) -> Self {
        let inner = Arc::new(Inner {
            services: services.clone(),
            speech,
            events,
            state: Mutex::default(),
            runtime: tokio::runtime::Handle::try_current().ok(),
        });
        let weak: Weak<Inner> = Arc::downgrade(&inner);
        let local = services.agent_events().subscribe(move |name, args| {
            // `service.on("liveVoice", forwardVoiceLiveEvent)`: only the events of this computer's user.
            if name != "liveVoice" || !args.get(1).is_none_or(Value::is_null) {
                return;
            }
            if let (Some(inner), Some(event)) = (weak.upgrade(), args.get(0)) {
                inner.events.emit(events::LIVE_EVENT, event.clone());
            }
        });
        let weak: Weak<Inner> = Arc::downgrade(&inner);
        let remote = services.server_events().subscribe(move |name, args| {
            let Some(inner) = weak.upgrade() else { return };
            match name {
                "liveVoice" => {
                    if let Some(event) = args.get(1) {
                        inner.remote_event(event);
                    }
                }
                "changed" => inner.servers_changed(args.get(0).unwrap_or(&Value::Null)),
                _ => {}
            }
        });
        Self { inner, _subscriptions: vec![local, remote] }
    }

    /// `voice:start-live`: a `VoiceLiveSession` (`{ sessionId, sdp }`) for `agentRequest(parseVoiceLiveStart)`.
    pub async fn start(&self, input: &Value) -> VoiceResult<Value> {
        let owner = sender_of(input);
        let (server_id, (agent_id, sdp)) = inputs::agent_request(input, inputs::voice_live_start)?;
        let settings = self.inner.speech.get();
        if !settings.codex_live {
            return Err(VoiceError::text("error.voice.live.off"));
        }
        let voice = contract::live_voice_of(&settings);
        let destroyed = self.destroyed_count(&owner);
        let session = if server_id == LOCAL_SERVER_ID {
            let start = json!({ "agentId": agent_id, "sdp": sdp });
            self.inner
                .services
                .agents()
                .start_live_voice(start, voice.as_deref(), Value::Null)
                .await
                .map_err(service_error)?
        } else {
            let servers = self.inner.services.servers();
            if !servers.supports_capability(&server_id, LIVE_VOICE_CAPABILITY).await {
                return Err(VoiceError::text("error.team.liveVoiceUnsupported"));
            }
            let mut body = Map::new();
            body.insert("agentId".into(), json!(agent_id));
            body.insert("sdp".into(), json!(sdp));
            if let Some(voice) = voice.filter(|voice| is_live_voice_name(voice)) {
                body.insert("voice".into(), json!(voice));
            }
            let init = RemoteRequestInit {
                method: Some("POST".to_owned()),
                body: Some(Value::Object(body)),
                timeout_ms: Some(REMOTE_LIVE_START_TIMEOUT_MS),
            };
            let started = servers
                .request_decoded(&server_id, LIVE_VOICE_START_ROUTE, init, decode_session_response)
                .await
                .map_err(service_error)?;
            let session = js::string(started.get("sessionId")).unwrap_or_default().to_owned();
            // `remoteSessions.set(sessionId, target)`: a known session keeps its place and takes the new server.
            let mut state = self.inner.state();
            match state.remote.iter_mut().find(|(known, _)| *known == session) {
                Some(entry) => entry.1 = server_id,
                None => state.remote.push((session, server_id)),
            }
            drop(state);
            started
        };
        let session_id = js::string(session.get("sessionId")).unwrap_or_default().to_owned();
        if self.destroyed_count(&owner) != destroyed {
            self.inner.stop_live(&session_id).await?;
            return Err(VoiceError::text("error.voice.live.disconnected"));
        }
        // `liveSessions.get(owner).add(sessionId)`: a set, in insertion order.
        let mut state = self.inner.state();
        let sessions = state.owners.entry(owner).or_default();
        if !sessions.contains(&session_id) {
            sessions.push(session_id);
        }
        drop(state);
        Ok(session)
    }

    /// `voice:stop-live`: `parseVoiceLiveStop(input)`; the window stops watching the session, which then stops.
    pub async fn stop(&self, input: &Value) -> VoiceResult<Value> {
        let owner = sender_of(input);
        let session_id = inputs::voice_live_stop(input)?;
        if let Some(sessions) = self.inner.state().owners.get_mut(&owner) {
            sessions.retain(|session| *session != session_id);
        }
        self.inner.stop_live(&session_id).await?;
        Ok(Value::Null)
    }

    /// `voice:keep-recording`: the draft attachment that the agent service makes of a WebM recording.
    pub async fn keep_recording(&self, input: &Value) -> VoiceResult<Value> {
        let audio = inputs::voice_recording(input)?;
        let drafts = self.inner.services.agents().prepare_voice_recording(audio).await.map_err(service_error)?;
        match drafts.into_iter().next() {
            Some(draft) if !falsy(&draft) => Ok(draft),
            _ => Err(VoiceError::text("error.voice.recordingNotKept")),
        }
    }

    /// The window loaded another page (main frame, another document) or its renderer process is gone: its sessions
    /// stop.
    pub fn release_owner(&self, owner: &str) {
        self.inner.stop_owner_sessions(owner);
    }

    /// The window closed: its sessions stop, and a start that it is still waiting for fails.
    pub fn owner_destroyed(&self, owner: &str) {
        *self.inner.state().destroyed.entry(owner.to_owned()).or_default() += 1;
        self.inner.stop_owner_sessions(owner);
    }

    /// Every window closed (the app stops): stops every watched session and waits for the stops.
    pub async fn stop_all(&self) {
        let sessions: Vec<String> = {
            let mut state = self.inner.state();
            let owners: Vec<String> = state.owners.keys().cloned().collect();
            for owner in &owners {
                *state.destroyed.entry(owner.clone()).or_default() += 1;
            }
            state.owners.drain().flat_map(|(_, sessions)| sessions).collect()
        };
        for session in sessions {
            let _ = self.inner.stop_live(&session).await;
        }
    }

    fn destroyed_count(&self, owner: &str) -> u64 {
        self.inner.state().destroyed.get(owner).copied().unwrap_or_default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_session_answer_is_checked_like_the_team_decoder() {
        assert_eq!(
            decode_session_response(&json!({ "sessionId": "s", "sdp": "v=0", "extra": 1 })),
            Ok(json!({ "sessionId": "s", "sdp": "v=0" }))
        );
        assert!(decode_session_response(&json!({ "sessionId": "", "sdp": "v=0" })).is_err());
        assert!(decode_session_response(&json!({ "sessionId": "s".repeat(129), "sdp": "" })).is_err());
        assert!(decode_session_response(&json!({ "sessionId": "s", "sdp": "x".repeat(65_537) })).is_err());
        assert!(decode_session_response(&json!(["s"])).is_err());
    }

    #[test]
    fn wire_events_become_renderer_events() {
        let transcript = json!({
            "type": "live-voice", "kind": "transcript", "sessionId": "s", "role": "user", "text": "hi", "final": true
        });
        assert_eq!(
            event_from_wire(&transcript),
            json!({ "type": "transcript", "sessionId": "s", "role": "user", "text": "hi", "final": true })
        );
        let ended = json!({ "type": "live-voice", "kind": "ended", "sessionId": "s", "error": null });
        assert_eq!(event_from_wire(&ended), json!({ "type": "ended", "sessionId": "s", "error": null }));
    }
}
