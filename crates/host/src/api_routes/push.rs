use std::sync::Arc;

use codebot_team::error::HttpError;
use serde_json::{Value, json};

use super::{RouteAnswer, RouteRequest};
use crate::ports::BoxFuture;
use crate::texts::text;

pub const PUSH_NOTIFICATIONS_CAPABILITY: &str = "push-notifications-v1";
pub const ANDROID_PUSH_NOTIFICATIONS_CAPABILITY: &str = "push-notifications-android-v1";
pub const PUSH_NOTIFICATION_THREADS_CAPABILITY: &str = "push-notification-threads-v1";
pub const PUSH_NOTIFICATION_WORKFLOWS_CAPABILITY: &str = "push-notification-workflows-v1";
pub const COMPUTER_ACTIVITY_CAPABILITY: &str = "computer-activity-v1";
const COMPUTER_ACTIVITY_ROUTE: &str = "/v1/client/activity";
pub const LIVE_ACTIVITY_CAPABILITY: &str = "live-activity-push-v1";
const LIVE_ACTIVITY_REGISTER: &str = "/v1/live-activity/registration";
const LIVE_ACTIVITY_REMOVE: &str = "/v1/live-activity/registration/remove";
const LIVE_ACTIVITY_COMPUTER: &str = "/v1/live-activity/computer";

pub const CAPABILITIES: &[&str] = &[
    PUSH_NOTIFICATIONS_CAPABILITY,
    ANDROID_PUSH_NOTIFICATIONS_CAPABILITY,
    PUSH_NOTIFICATION_THREADS_CAPABILITY,
    COMPUTER_ACTIVITY_CAPABILITY,
];

pub struct PushViewer {
    pub member_id: String,
    pub protocol: i64,
    pub capabilities: Vec<String>,
}

pub trait TeamPush: Send + Sync {
    fn register(&self, session_id: &str, viewer: PushViewer, android: bool, value: &Value) -> bool;
    fn remove(&self, session_id: &str);
    fn set_thread_replies(&self, session_id: &str, replies: bool);
    fn disconnected(&self, session_id: &str);
    fn reconnected(&self, session_id: &str);
    /// `computerInput(sessionId, memberId, idleSeconds)`: whether the member has a phone for notifications.
    fn computer_input(&self, session_id: &str, member_id: &str, idle_seconds: f64) -> bool;
    /// `pushLeftover(memberId, event)`.
    fn leftover(&self, member_id: &str, event: &Value);
}

struct PushRoute {
    capability: &'static str,
    android: bool,
    remove: bool,
}

fn push_route(path: &str) -> Option<PushRoute> {
    let (capability, android, remove) = match path {
        "/v1/push-notifications/registration" => (PUSH_NOTIFICATIONS_CAPABILITY, false, false),
        "/v1/push-notifications/registration/remove" => (PUSH_NOTIFICATIONS_CAPABILITY, false, true),
        "/v1/push-notifications/android-registration" => (ANDROID_PUSH_NOTIFICATIONS_CAPABILITY, true, false),
        "/v1/push-notifications/android-registration/remove" => (ANDROID_PUSH_NOTIFICATIONS_CAPABILITY, true, true),
        _ => return None,
    };
    Some(PushRoute { capability, android, remove })
}

fn unsupported() -> HttpError {
    HttpError::new(400, text("error.team.pushNotificationsUnsupported"))
}

pub async fn route_push(request: &RouteRequest<'_>, port: Option<&Arc<dyn TeamPush>>) -> Result<Option<RouteAnswer>, HttpError> {
    if request.method != "POST" {
        return Ok(None);
    }
    // `routeComputerActivity`: another computer of the member reports its last input.
    if request.path == COMPUTER_ACTIVITY_ROUTE {
        let Some(port) = port.filter(|_| request.has(COMPUTER_ACTIVITY_CAPABILITY)) else { return Ok(None) };
        let body = request.body()?;
        let Some(idle_seconds) = body.get("idleSeconds").and_then(Value::as_f64) else { return Ok(None) };
        let Some(session_id) = request.session_id() else { return Ok(None) };
        let phones = port.computer_input(session_id, &request.member.id, idle_seconds);
        return Ok(Some(RouteAnswer::Json(200, json!({ "phones": phones }))));
    }
    if request.path == "/v1/push-notifications/threads" {
        let Some(port) = port.filter(|_| request.has(PUSH_NOTIFICATION_THREADS_CAPABILITY)) else { return Err(unsupported()) };
        let choice = request.body()?;
        if let Some(session_id) = request.session_id() {
            port.set_thread_replies(session_id, choice.get("replies") == Some(&Value::Bool(true)));
        }
        return Ok(Some(RouteAnswer::Json(200, json!({}))));
    }
    let Some(route) = push_route(request.path) else { return Ok(None) };
    let Some(port) = port.filter(|_| request.has(route.capability)) else { return Err(unsupported()) };
    let body = Value::Object(request.body()?);
    let Some(session_id) = request.session_id() else { return Err(unsupported()) };
    if route.remove {
        port.remove(session_id);
        return Ok(Some(RouteAnswer::Json(200, json!({}))));
    }
    let viewer = PushViewer {
        member_id: request.member.id.clone(),
        protocol: request.protocol,
        capabilities: request.capabilities().iter().cloned().collect(),
    };
    if !port.register(session_id, viewer, route.android, &body) {
        return Err(unsupported());
    }
    Ok(Some(RouteAnswer::Json(200, json!({}))))
}

/// The Live Activities of the phones (`LiveActivityPushService`).
pub trait TeamLiveActivity: Send + Sync {
    /// `register(sessionId, viewer, registration(body))`: an error is the text of a refused registration.
    fn register(&self, session_id: &str, viewer: PushViewer, body: &Value) -> Result<(), String>;
    fn remove(&self, session_id: &str);
    fn disconnected(&self, session_id: &str);
    fn reconnected(&self, session_id: &str);
    /// The computer of this host as the summary Live Activity shows it (`LiveActivityComputer` or `null`), for the
    /// phone app while it is open. Its text is the same as the text of a push.
    fn computer<'a>(&'a self, session_id: Option<&'a str>, viewer: PushViewer, body: &'a Value) -> BoxFuture<'a, Value>;
}

/// `routeLiveActivityPush`.
pub async fn route_live_activity(
    request: &RouteRequest<'_>,
    port: Option<&Arc<dyn TeamLiveActivity>>,
) -> Result<Option<RouteAnswer>, HttpError> {
    let known = [LIVE_ACTIVITY_REGISTER, LIVE_ACTIVITY_REMOVE, LIVE_ACTIVITY_COMPUTER];
    if request.method != "POST" || !known.contains(&request.path) {
        return Ok(None);
    }
    let Some(port) = port.filter(|_| request.has(LIVE_ACTIVITY_CAPABILITY)) else {
        return Err(HttpError::new(400, text("error.team.liveActivityUnsupported")));
    };
    let body = Value::Object(request.body()?);
    if request.path == LIVE_ACTIVITY_COMPUTER {
        let viewer = PushViewer {
            member_id: request.member.id.clone(),
            protocol: request.protocol,
            capabilities: request.capabilities().iter().cloned().collect(),
        };
        let computer = port.computer(request.session_id(), viewer, &body).await;
        return Ok(Some(RouteAnswer::Json(200, json!({ "computer": computer }))));
    }
    let Some(session_id) = request.session_id() else {
        return Err(HttpError::new(400, text("error.team.liveActivityUnsupported")));
    };
    if request.path == LIVE_ACTIVITY_REMOVE {
        port.remove(session_id);
        return Ok(Some(RouteAnswer::Json(200, json!({}))));
    }
    let viewer = PushViewer {
        member_id: request.member.id.clone(),
        protocol: request.protocol,
        capabilities: request.capabilities().iter().cloned().collect(),
    };
    port.register(session_id, viewer, &body).map_err(|message| HttpError::new(400, message))?;
    Ok(Some(RouteAnswer::Json(200, json!({}))))
}
