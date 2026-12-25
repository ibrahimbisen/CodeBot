//! A voice call with an agent of this computer from another one (`route-live-voice.ts`). The sound goes straight between
//! the other computer and the provider: this host starts and ends the call, and sends its text to the person who calls.
//! The call ends with the last event connection of the session, and when the person may not write to the agent any more.
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError};

use codebot_team::error::HttpError;
use serde_json::{Value, json};

use super::agent_view::AgentView;
use super::agents::member_sender;
use super::{RouteAnswer, RouteRequest, ServiceFailure, js_slice};
use crate::ports::BoxFuture;
use crate::texts::text;

pub const CAPABILITY: &str = "live-voice-v1";
pub const EVENT: &str = "live-voice";
const START: &str = "/v1/live-voice/start";
const STOP: &str = "/v1/live-voice/stop";
const TRANSCRIPT_LIMIT: usize = 100_000;
const REASON_LIMIT: usize = 4_000;

/// `options.liveVoice`: the calls of the agent service.
pub trait TeamLiveVoice: Send + Sync {
    fn ready(&self) -> bool;
    /// `startLiveVoice(input, voice, owner)`: `{ sessionId, sdp }`, or the reason why there is no call.
    fn start(&self, input: Value, voice: Option<String>, owner: Value) -> BoxFuture<'static, Result<Value, String>>;
    /// `stopLiveVoice(sessionId, memberId)`: it ends only a call of this member.
    fn stop(&self, call: String, member_id: String) -> BoxFuture<'static, ()>;
}

type Connected = Box<dyn Fn(&str, &str) -> bool + Send + Sync>;

struct Call {
    id: String,
    member_id: String,
    agent_id: String,
    session_id: String,
}

/// `TeamLiveVoiceSessions` with the calls of the app.
#[derive(Default)]
pub struct LiveVoiceCalls {
    app: OnceLock<Arc<dyn TeamLiveVoice>>,
    connected: OnceLock<Connected>,
    calls: Mutex<Vec<Call>>,
}

impl LiveVoiceCalls {
    pub fn set_app(&self, app: Arc<dyn TeamLiveVoice>) {
        let _ = self.app.set(app);
    }

    /// `hasEventConnection`: a connection of the member and the session that takes the events of a call.
    pub fn set_connected(&self, connected: impl Fn(&str, &str) -> bool + Send + Sync + 'static) {
        let _ = self.connected.set(Box::new(connected));
    }

    pub fn served(&self) -> bool {
        self.app.get().is_some_and(|app| app.ready())
    }

    fn lock(&self) -> MutexGuard<'_, Vec<Call>> {
        self.calls.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The app ended a call.
    pub fn observe(&self, event: &Value) {
        if event["type"] == "ended" {
            self.lock().retain(|call| event["sessionId"] != call.id.as_str());
        }
    }

    /// The last event connection of a session is gone.
    pub fn session_ended(&self, session_id: &str) {
        self.end(|call| call.session_id == session_id);
    }

    /// `agentAccessChanged()`: `lost(member, agent)` says that the member may not write to the agent any more. It reads
    /// the access store, so no lock is held here.
    pub fn access_changed(&self, lost: impl Fn(&str, &str) -> bool) {
        let people: Vec<(String, String)> =
            self.lock().iter().map(|call| (call.member_id.clone(), call.agent_id.clone())).collect();
        for (member, agent) in people {
            if lost(&member, &agent) {
                self.end(|call| call.member_id == member && call.agent_id == agent);
            }
        }
    }

    fn end(&self, ends: impl Fn(&Call) -> bool) {
        let mut calls = self.lock();
        let (ended, kept) = std::mem::take(&mut *calls).into_iter().partition::<Vec<_>, _>(ends);
        *calls = kept;
        drop(calls);
        let Some(app) = self.app.get() else { return };
        for call in ended {
            tokio::spawn(app.stop(call.id, call.member_id));
        }
    }
}

/// `liveVoiceWireEvent(event)`.
pub fn wire_event(event: &Value) -> Value {
    let cut = |name: &str, limit: usize| event[name].as_str().map(|text| js_slice(text, limit));
    if event["type"] == "transcript" {
        json!({
            "type": EVENT,
            "kind": "transcript",
            "sessionId": event["sessionId"],
            "role": event["role"],
            "text": cut("text", TRANSCRIPT_LIMIT),
            "final": event["final"],
        })
    } else {
        json!({ "type": EVENT, "kind": "ended", "sessionId": event["sessionId"], "error": cut("error", REASON_LIMIT) })
    }
}

/// The routes; `None` when no route matches.
pub async fn route_live_voice(
    request: &RouteRequest<'_>,
    calls: &LiveVoiceCalls,
    view: &AgentView,
) -> Result<Option<RouteAnswer>, HttpError> {
    if request.method != "POST" || !matches!(request.path, START | STOP) {
        return Ok(None);
    }
    let Some(app) = calls.app.get().filter(|app| app.ready() && request.has(CAPABILITY)) else {
        return Err(HttpError::new(400, text("error.team.liveVoiceUnsupported")));
    };
    let body = request.body()?;
    let field = |name: &str| body.get(name).and_then(Value::as_str).filter(|value| !value.is_empty());
    let invalid = || HttpError::new(400, text("error.team.requestFailed"));
    let member = request.member;
    if request.path == STOP {
        app.stop(field("sessionId").ok_or_else(invalid)?.to_owned(), member.id.clone()).await;
        return Ok(Some(RouteAnswer::Json(200, json!({}))));
    }
    let (agent, sdp) = (field("agentId").ok_or_else(invalid)?, field("sdp").ok_or_else(invalid)?);
    if view.hidden.contains(agent) || !view.listed.contains(agent) {
        return Err(HttpError::new(404, text("error.team.agentNotFound")));
    }
    view.require_level(agent, "chat")?;
    let session = request.session_id().unwrap_or_default();
    let connected = || {
        let connected = calls.connected.get().is_some_and(|connected| connected(&member.id, session));
        if connected { Ok(()) } else { Err(HttpError::new(409, text("error.voice.live.disconnected"))) }
    };
    connected()?;
    let owner = json!({ "memberId": member.id, "sender": member_sender(member) });
    let voice = field("voice").map(str::to_owned);
    let started = app.start(json!({ "agentId": agent, "sdp": sdp }), voice, owner).await;
    let started = started.map_err(|reason| ServiceFailure::Failed(reason).own_text(409))?;
    let id = started["sessionId"].as_str().unwrap_or_default().to_owned();
    calls.lock().push(Call {
        id: id.clone(),
        member_id: member.id.clone(),
        agent_id: agent.to_owned(),
        session_id: session.to_owned(),
    });
    // The start takes some seconds: the person can be gone or lose the agent meanwhile.
    if let Err(refused) = connected().and_then(|()| view.require_level(agent, "chat")) {
        calls.end(|call| call.id == id);
        return Err(refused);
    }
    Ok(Some(RouteAnswer::Json(200, json!({ "sessionId": id, "sdp": started["sdp"] }))))
}
