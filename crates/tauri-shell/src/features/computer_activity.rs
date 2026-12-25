use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use codebot_app_services::{AppServices, RemoteRequestInit};
use serde_json::{Value, json};
use tauri::{AppHandle, Manager};

const AWAY_AFTER: Duration = Duration::from_secs(30);
const CHECK_EVERY: Duration = Duration::from_secs(5);
const NO_PHONE_PAUSE: Duration = Duration::from_secs(5 * 60);
const SEND_LIMIT: Duration = Duration::from_secs(15);
const CAPABILITY: &str = "computer-activity-v1";
const ROUTE: &str = "/v1/client/activity";

#[derive(Default)]
struct Reports {
    sent_at: HashMap<String, Instant>,
    paused_until: HashMap<String, Instant>,
}

impl Reports {
    fn due(&mut self, server_id: &str, idle: Duration, now: Instant) -> bool {
        if self.paused_until.get(server_id).is_some_and(|until| *until > now) {
            return false;
        }
        self.paused_until.remove(server_id);
        !self.sent_at.get(server_id).is_some_and(|sent| idle >= now.saturating_duration_since(*sent))
    }

    fn keep_only(&mut self, servers: &[String]) {
        self.sent_at.retain(|id, _| servers.contains(id));
        self.paused_until.retain(|id, _| servers.contains(id));
    }
}

fn text<'a>(server: &'a Value, key: &str) -> Option<&'a str> {
    server.get(key).and_then(Value::as_str)
}

fn shows_events(server: &Value, focused: bool, desktop_notifications: bool) -> bool {
    focused
        || (desktop_notifications
            && server.get("notificationsMuted").and_then(Value::as_bool) != Some(true)
            && text(server, "notificationLevel").is_some_and(|level| level != "nothing"))
}

async fn targets(app: &AppHandle, services: &AppServices) -> Vec<String> {
    let focused = super::agent_replies::app_focused(app);
    let desktop_notifications = match app.try_state::<Arc<crate::routes::Routes>>() {
        Some(routes) => routes.notification_preference().await.desktop_notifications,
        None => false,
    };
    let mut targets = Vec::new();
    for server in services.servers().list().await {
        let Some(id) = text(&server, "id") else { continue };
        if id == codebot_app_services::servers::LOCAL_SERVER_ID || text(&server, "state") != Some("online") {
            continue;
        }
        if !shows_events(&server, focused, desktop_notifications) || !services.servers().supports_capability(id, CAPABILITY).await {
            continue;
        }
        targets.push(id.to_owned());
    }
    targets
}

async fn check(app: &AppHandle, reports: &mut Reports) {
    let Some(core) = app.try_state::<Arc<crate::core::Core>>() else { return };
    let services = core.app_services();
    let servers = targets(app, &services).await;
    reports.keep_only(&servers);
    if servers.is_empty() {
        return;
    }
    let Ok(Ok(seconds)) = tokio::task::spawn_blocking(codebot_os::idle::presence_seconds).await else { return };
    let idle = Duration::from_secs(seconds);
    if idle >= AWAY_AFTER {
        return;
    }
    let now = Instant::now();
    for server_id in servers {
        if !reports.due(&server_id, idle, now) {
            continue;
        }
        reports.sent_at.insert(server_id.clone(), now);
        let init = RemoteRequestInit { timeout_ms: Some(SEND_LIMIT.as_millis() as u64), ..RemoteRequestInit::post(json!({ "idleSeconds": seconds })) };
        match services.servers().request(&server_id, ROUTE, init).await {
            Ok(answer) if answer.get("phones") == Some(&Value::Bool(false)) => {
                reports.paused_until.insert(server_id, Instant::now() + NO_PHONE_PAUSE);
            }
            Ok(_) => {}
            Err(_) => {
                reports.sent_at.remove(&server_id);
            }
        }
    }
}

pub fn start(app: &AppHandle) {
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        let mut reports = Reports::default();
        loop {
            tokio::time::sleep(CHECK_EVERY).await;
            check(&app, &mut reports).await;
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_report_goes_once_for_each_new_input_and_waits_after_no_phone() {
        let mut reports = Reports::default();
        let start = Instant::now();
        assert!(reports.due("s1", Duration::from_secs(0), start));
        reports.sent_at.insert("s1".into(), start);
        let later = start + Duration::from_secs(5);
        assert!(!reports.due("s1", Duration::from_secs(6), later), "no input since the last report");
        assert!(reports.due("s1", Duration::from_secs(1), later), "new input after the last report");
        reports.paused_until.insert("s1".into(), later + NO_PHONE_PAUSE);
        assert!(!reports.due("s1", Duration::from_secs(0), later), "the member has no phone");
        assert!(reports.due("s1", Duration::from_secs(0), later + NO_PHONE_PAUSE + Duration::from_secs(1)));
    }

    #[test]
    fn only_a_server_that_shows_events_gets_reports() {
        let server = json!({ "notificationsMuted": false, "notificationLevel": "all" });
        assert!(shows_events(&server, false, true));
        assert!(!shows_events(&server, false, false));
        assert!(shows_events(&server, true, false));
        assert!(!shows_events(&json!({ "notificationsMuted": true, "notificationLevel": "all" }), false, true));
        assert!(!shows_events(&json!({ "notificationsMuted": false, "notificationLevel": "nothing" }), false, true));
    }
}
