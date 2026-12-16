//! The person's own Chrome (`client-browser-hub.ts` and `route-client-browser.ts`). The CodeBot browser extension of a
//! member posts which tabs it shares (`/v1/client-browser/presence`, every 25 to 30 s) and the answer of each command
//! (`/v1/client-browser/result`). The hub keeps the presence of each team session (it ends after 75 s without a post,
//! or when the last event socket of the session closes), sends a command as the event `client-browser-command` to the
//! event socket of that session, and waits for its answer (120 s). The browser tools of the agents use the hub through
//! the runtime's [`ClientBrowser`] port.
use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError};
use std::time::Duration;

use codebot_runtime::tools::net::BoxFuture;
use codebot_runtime::tools::net::browser::client::{
    ClientAgent, ClientBrowser, ClientBrowserFailed, ClientBrowserResult, ClientFailureCode, SharedChrome,
};
use codebot_team::error::HttpError;
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use tokio::sync::oneshot;

use super::{RouteAnswer, RouteRequest};
use crate::texts::text;

pub const CAPABILITY: &str = "client-browser-v1";
pub const PRESENCE_ROUTE: &str = "/v1/client-browser/presence";
pub const RESULT_ROUTE: &str = "/v1/client-browser/result";
const EVENT: &str = "client-browser-command";
/// `CLIENT_BROWSER_PRESENCE_TTL_MS` and `CLIENT_BROWSER_COMMAND_TIMEOUT_MS`.
const PRESENCE_TTL: Duration = Duration::from_millis(75_000);
const COMMAND_TIMEOUT: Duration = Duration::from_millis(120_000);
/// `CLIENT_BROWSER_LIMITS.agentName`.
const AGENT_NAME_LIMIT: usize = 200;

/// Sends the event to the event socket of a member's session; says whether a socket got it.
type Deliver = Arc<dyn Fn(&str, &str, &Value) -> bool + Send + Sync>;

/// `chromeKey(sessionId)`: the first 6 hex digits of the SHA-256 of the session id.
fn chrome_key(session_id: &str) -> String {
    Sha256::digest(session_id.as_bytes()).iter().take(3).map(|byte| format!("{byte:02x}")).collect()
}

struct Presence {
    member_id: String,
    tabs: Vec<Map<String, Value>>,
    order: u64,
    /// A newer post makes the timer of an older one do nothing.
    generation: u64,
}

struct Pending {
    member_id: String,
    session_id: String,
    answer: oneshot::Sender<Result<ClientBrowserResult, ClientBrowserFailed>>,
}

#[derive(Default)]
struct State {
    presence: HashMap<String, Presence>,
    pending: HashMap<String, Pending>,
    order: u64,
    generation: u64,
}

fn refused(code: ClientFailureCode) -> ClientBrowserFailed {
    ClientBrowserFailed { code, message: String::new() }
}

/// `ClientBrowserHub`.
pub struct ClientBrowserHub {
    state: Mutex<State>,
    deliver: OnceLock<Deliver>,
    command_timeout: Duration,
    presence_ttl: Duration,
}

impl Default for ClientBrowserHub {
    fn default() -> Self {
        Self::with_timing(COMMAND_TIMEOUT, PRESENCE_TTL)
    }
}

/// Takes the pending command out when the call ends, also when the agent stops the call.
struct PendingGuard<'a> {
    hub: &'a ClientBrowserHub,
    id: String,
}

impl Drop for PendingGuard<'_> {
    fn drop(&mut self) {
        self.hub.lock().pending.remove(&self.id);
    }
}

impl ClientBrowserHub {
    pub fn with_timing(command_timeout: Duration, presence_ttl: Duration) -> Self {
        Self { state: Mutex::default(), deliver: OnceLock::new(), command_timeout, presence_ttl }
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// `subscribe(deliver)`: where the commands go (the event sockets of the Team API host).
    pub fn set_deliver(&self, deliver: impl Fn(&str, &str, &Value) -> bool + Send + Sync + 'static) {
        let _ = self.deliver.set(Arc::new(deliver));
    }

    /// The host advertises `client-browser-v1` only when the commands have a way to the sockets.
    pub fn is_wired(&self) -> bool {
        self.deliver.get().is_some()
    }

    /// `setPresence(memberId, sessionId, presence)`.
    pub fn set_presence(self: &Arc<Self>, member_id: &str, session_id: &str, sharing: bool, tabs: Vec<Map<String, Value>>) {
        let other_member = self.lock().presence.get(session_id).is_some_and(|current| current.member_id != member_id);
        if !sharing || other_member {
            self.session_ended(session_id);
        }
        if !sharing {
            return;
        }
        let generation = {
            let mut state = self.lock();
            state.generation += 1;
            let generation = state.generation;
            let order = match state.presence.get(session_id) {
                Some(kept) => kept.order,
                None => {
                    state.order += 1;
                    state.order
                }
            };
            state.presence.insert(session_id.to_string(), Presence { member_id: member_id.to_string(), tabs, order, generation });
            generation
        };
        let hub = Arc::downgrade(self);
        let session_id = session_id.to_string();
        let ttl = self.presence_ttl;
        tokio::spawn(async move {
            tokio::time::sleep(ttl).await;
            let Some(hub) = hub.upgrade() else { return };
            let current = hub.lock().presence.get(&session_id).is_some_and(|presence| presence.generation == generation);
            if current {
                hub.session_ended(&session_id);
            }
        });
    }

    /// `sessionEnded(sessionId)`: the presence goes, and each command that waits for this session fails as not shared.
    pub fn session_ended(&self, session_id: &str) {
        let ended: Vec<Pending> = {
            let mut state = self.lock();
            state.presence.remove(session_id);
            let ids: Vec<String> =
                state.pending.iter().filter(|(_, pending)| pending.session_id == session_id).map(|(id, _)| id.clone()).collect();
            ids.into_iter().filter_map(|id| state.pending.remove(&id)).collect()
        };
        for pending in ended {
            let _ = pending.answer.send(Err(refused(ClientFailureCode::NotShared)));
        }
    }

    /// `shares(sessionId)`.
    pub fn shares(&self, session_id: &str) -> bool {
        self.lock().presence.contains_key(session_id)
    }

    /// `resolve(memberId, sessionId, answer)`: false when no command of this member and session waits for it.
    /// `answer` is a decoded `ClientBrowserAnswer`.
    pub fn resolve(&self, member_id: &str, session_id: &str, answer: &Map<String, Value>) -> bool {
        let Some(id) = answer.get("id").and_then(Value::as_str) else { return false };
        let pending = {
            let mut state = self.lock();
            if !state.pending.get(id).is_some_and(|pending| pending.member_id == member_id && pending.session_id == session_id) {
                return false;
            }
            state.pending.remove(id)
        };
        let Some(pending) = pending else { return false };
        let _ = pending.answer.send(answer_of(answer));
        true
    }

    /// `dispose()`.
    pub fn dispose(&self) {
        let (sessions, pending): (Vec<String>, Vec<Pending>) = {
            let mut state = self.lock();
            (state.presence.keys().cloned().collect(), state.pending.drain().map(|(_, pending)| pending).collect())
        };
        for session_id in sessions {
            self.session_ended(&session_id);
        }
        for pending in pending {
            let _ = pending.answer.send(Err(refused(ClientFailureCode::NotShared)));
        }
    }

    /// The sessions of a member, the newest first.
    fn sessions(&self, member_id: &str) -> Vec<(String, Vec<Map<String, Value>>)> {
        let state = self.lock();
        let mut sessions: Vec<(u64, String, Vec<Map<String, Value>>)> = state
            .presence
            .iter()
            .filter(|(_, presence)| presence.member_id == member_id)
            .map(|(session_id, presence)| (presence.order, session_id.clone(), presence.tabs.clone()))
            .collect();
        sessions.sort_by(|left, right| right.0.cmp(&left.0));
        sessions.into_iter().map(|(_, session_id, tabs)| (session_id, tabs)).collect()
    }

    async fn run(&self, member_id: &str, chrome: &str, agent: &ClientAgent, command: &Value) -> Result<ClientBrowserResult, ClientBrowserFailed> {
        let sessions = self.sessions(member_id);
        if sessions.is_empty() {
            return Err(refused(ClientFailureCode::NotShared));
        }
        let Some((session_id, _)) = sessions.into_iter().find(|(session_id, _)| chrome_key(session_id) == chrome) else {
            return Err(refused(ClientFailureCode::NotFound));
        };
        let id = uuid::Uuid::new_v4().to_string();
        let event = json!({
            "type": EVENT,
            "id": id,
            "agentId": agent.id,
            "agentName": super::js_slice(&agent.name, AGENT_NAME_LIMIT),
            "command": command,
        });
        // The event goes out only when the contract decoder takes it (the extension would drop it with no answer).
        let event = match codebot_team::events::optional_team_event(&event, false) {
            Ok(Some(valid)) => valid,
            _ => {
                return Err(ClientBrowserFailed {
                    code: ClientFailureCode::Failed,
                    message: "The command is not valid for Chrome.".into(),
                });
            }
        };
        let (answer, waiting) = oneshot::channel();
        self.lock().pending.insert(
            id.clone(),
            Pending { member_id: member_id.to_string(), session_id: session_id.clone(), answer },
        );
        let _guard = PendingGuard { hub: self, id };
        let delivered = self.deliver.get().is_some_and(|deliver| deliver(member_id, &session_id, &event));
        if !delivered {
            return Err(refused(ClientFailureCode::NotShared));
        }
        match tokio::time::timeout(self.command_timeout, waiting).await {
            Ok(Ok(answer)) => answer,
            Ok(Err(_)) => Err(refused(ClientFailureCode::NotShared)),
            Err(_) => Err(refused(ClientFailureCode::Timeout)),
        }
    }
}

/// A decoded `ClientBrowserAnswer` as the port's result.
fn answer_of(answer: &Map<String, Value>) -> Result<ClientBrowserResult, ClientBrowserFailed> {
    if answer.get("ok") == Some(&Value::Bool(true)) {
        let result = answer.get("result");
        let field = |name: &str| result.and_then(|result| result.get(name));
        return Ok(ClientBrowserResult {
            tab: field("tab").and_then(Value::as_object).cloned(),
            text: field("text").and_then(Value::as_str).map(str::to_string),
            image: field("image").and_then(Value::as_str).map(str::to_string),
        });
    }
    let code = answer.get("code").and_then(Value::as_str).and_then(ClientFailureCode::parse).unwrap_or(ClientFailureCode::Failed);
    let message = answer.get("error").and_then(Value::as_str).unwrap_or_default().to_string();
    Err(ClientBrowserFailed { code, message })
}

impl ClientBrowser for ClientBrowserHub {
    fn tabs(&self, member_id: &str) -> Option<Vec<SharedChrome>> {
        let chromes: Vec<SharedChrome> = self
            .sessions(member_id)
            .into_iter()
            .map(|(session_id, tabs)| SharedChrome { chrome: chrome_key(&session_id), tabs })
            .collect();
        (!chromes.is_empty()).then_some(chromes)
    }

    fn call<'a>(
        &'a self,
        member_id: &'a str,
        chrome: &'a str,
        agent: &'a ClientAgent,
        command: &'a Value,
    ) -> BoxFuture<'a, Result<ClientBrowserResult, ClientBrowserFailed>> {
        Box::pin(self.run(member_id, chrome, agent, command))
    }
}

/// `routeClientBrowser`: the presence and the answers of the extension. `None` when the route is not one of these.
pub async fn route_client_browser(
    request: &RouteRequest<'_>,
    hub: &Arc<ClientBrowserHub>,
) -> Result<Option<RouteAnswer>, HttpError> {
    if request.method != "POST" || (request.path != PRESENCE_ROUTE && request.path != RESULT_ROUTE) {
        return Ok(None);
    }
    if !hub.is_wired() || !request.has(CAPABILITY) {
        return Err(HttpError::new(400, text("error.team.clientBrowserUnsupported")));
    }
    let body = request.body()?;
    let Some(session_id) = request.session_id() else {
        return Err(HttpError::new(400, text("error.team.requestFailed")));
    };
    if request.path == PRESENCE_ROUTE {
        let sharing = body.get("sharing").and_then(Value::as_bool).unwrap_or(false);
        let tabs = body
            .get("tabs")
            .and_then(Value::as_array)
            .map(|tabs| tabs.iter().filter_map(|tab| tab.as_object().cloned()).collect())
            .unwrap_or_default();
        hub.set_presence(&request.member.id, session_id, sharing, tabs);
    } else if !hub.resolve(&request.member.id, session_id, &body) {
        return Err(HttpError::new(404, text("error.team.clientBrowserCommandUnknown")));
    }
    Ok(Some(RouteAnswer::Json(200, json!({}))))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tab(id: &str) -> Map<String, Value> {
        json!({ "id": id, "url": "https://example.com/", "title": "Example", "active": true }).as_object().cloned().unwrap()
    }

    fn agent() -> ClientAgent {
        ClientAgent { id: "agent-1".into(), name: "Ada".into() }
    }

    /// A hub whose commands go to `sent` (none when `delivers` is false).
    fn hub(command_ms: u64, presence_ms: u64, delivers: bool) -> (Arc<ClientBrowserHub>, Arc<Mutex<Vec<(String, String, Value)>>>) {
        let hub = Arc::new(ClientBrowserHub::with_timing(Duration::from_millis(command_ms), Duration::from_millis(presence_ms)));
        let sent = Arc::new(Mutex::new(Vec::new()));
        let log = Arc::clone(&sent);
        hub.set_deliver(move |member, session, event| {
            log.lock().unwrap().push((member.to_string(), session.to_string(), event.clone()));
            delivers
        });
        (hub, sent)
    }

    fn ok_answer(id: &str) -> Map<String, Value> {
        json!({ "id": id, "ok": true, "result": { "text": "page text", "image": "QUJD", "tab": tab("t1") } }).as_object().cloned().unwrap()
    }

    #[tokio::test]
    async fn a_command_goes_to_the_session_and_its_answer_comes_back() {
        let (hub, sent) = hub(5_000, 5_000, true);
        assert!(hub.tabs("m1").is_none());
        hub.set_presence("m1", "s1", true, vec![tab("t1")]);
        assert!(hub.shares("s1"));
        let chromes = hub.tabs("m1").expect("a shared Chrome");
        assert_eq!(chromes.len(), 1);
        assert_eq!(chromes[0].chrome, chrome_key("s1"));
        assert_eq!(chromes[0].chrome.len(), 6);
        assert_eq!(chromes[0].tabs, vec![tab("t1")]);

        let command = json!({ "kind": "snapshot", "tabId": "t1" });
        let caller = Arc::clone(&hub);
        let chrome = chromes[0].chrome.clone();
        let call = tokio::spawn(async move { caller.call("m1", &chrome, &agent(), &command).await });
        let id = loop {
            if let Some((_, _, event)) = sent.lock().unwrap().first() {
                break event["id"].as_str().unwrap().to_string();
            }
            tokio::task::yield_now().await;
        };
        let (member, session, event) = sent.lock().unwrap()[0].clone();
        assert_eq!((member.as_str(), session.as_str()), ("m1", "s1"));
        assert_eq!(event["type"], json!("client-browser-command"));
        assert_eq!(event["agentId"], json!("agent-1"));
        assert_eq!(event["agentName"], json!("Ada"));
        assert_eq!(event["command"], json!({ "kind": "snapshot", "tabId": "t1" }));

        // Another member, or another session, cannot answer; the right one can, once.
        assert!(!hub.resolve("m2", "s1", &ok_answer(&id)));
        assert!(!hub.resolve("m1", "s2", &ok_answer(&id)));
        assert!(hub.resolve("m1", "s1", &ok_answer(&id)));
        assert!(!hub.resolve("m1", "s1", &ok_answer(&id)));
        let result = call.await.unwrap().expect("a result");
        assert_eq!(result.text.as_deref(), Some("page text"));
        assert_eq!(result.image.as_deref(), Some("QUJD"));
        assert_eq!(result.tab, Some(tab("t1")));
    }

    #[tokio::test]
    async fn a_refusal_of_the_extension_keeps_its_code_and_text() {
        let (hub, sent) = hub(5_000, 5_000, true);
        hub.set_presence("m1", "s1", true, vec![]);
        let chrome = chrome_key("s1");
        let caller = Arc::clone(&hub);
        let call = tokio::spawn(async move { caller.call("m1", &chrome, &agent(), &json!({ "kind": "open", "url": "https://example.com/" })).await });
        let id = loop {
            if let Some((_, _, event)) = sent.lock().unwrap().first() {
                break event["id"].as_str().unwrap().to_string();
            }
            tokio::task::yield_now().await;
        };
        let denied = json!({ "id": id, "ok": false, "code": "denied", "error": "The person said no." }).as_object().cloned().unwrap();
        assert!(hub.resolve("m1", "s1", &denied));
        let failure = call.await.unwrap().expect_err("a refusal");
        assert_eq!(failure, ClientBrowserFailed { code: ClientFailureCode::Denied, message: "The person said no.".into() });
    }

    #[tokio::test]
    async fn a_call_fails_when_no_chrome_is_shared_or_the_chrome_is_unknown_or_the_command_is_bad() {
        let (hub, sent) = hub(5_000, 5_000, true);
        let snapshot = json!({ "kind": "snapshot", "tabId": "t1" });
        let failure = hub.call("m1", "abcdef", &agent(), &snapshot).await.expect_err("not shared");
        assert_eq!(failure.code, ClientFailureCode::NotShared);
        hub.set_presence("m1", "s1", true, vec![]);
        let failure = hub.call("m1", "abcdef", &agent(), &snapshot).await.expect_err("not found");
        assert_eq!(failure.code, ClientFailureCode::NotFound);
        // The decoder of the contract refuses a `javascript:` URL; the extension would drop it with no answer.
        let bad = json!({ "kind": "open", "url": "javascript:alert(1)" });
        let failure = hub.call("m1", &chrome_key("s1"), &agent(), &bad).await.expect_err("an invalid command");
        assert_eq!(failure.code, ClientFailureCode::Failed);
        assert!(sent.lock().unwrap().is_empty());
        // A member sees only the Chromes of its own sessions.
        assert!(hub.tabs("m2").is_none());
    }

    #[tokio::test]
    async fn a_command_with_no_open_socket_is_not_shared() {
        let (hub, sent) = hub(5_000, 5_000, false);
        hub.set_presence("m1", "s1", true, vec![]);
        let failure = hub.call("m1", &chrome_key("s1"), &agent(), &json!({ "kind": "snapshot", "tabId": "t1" })).await.expect_err("no socket");
        assert_eq!(failure.code, ClientFailureCode::NotShared);
        assert_eq!(sent.lock().unwrap().len(), 1);
        assert!(hub.lock().pending.is_empty());
    }

    #[tokio::test]
    async fn a_command_that_gets_no_answer_times_out_and_leaves_nothing_pending() {
        let (hub, _) = hub(40, 5_000, true);
        hub.set_presence("m1", "s1", true, vec![]);
        let failure = hub.call("m1", &chrome_key("s1"), &agent(), &json!({ "kind": "snapshot", "tabId": "t1" })).await.expect_err("a timeout");
        assert_eq!(failure.code, ClientFailureCode::Timeout);
        assert!(hub.lock().pending.is_empty());
    }

    #[tokio::test]
    async fn the_end_of_a_session_fails_its_waiting_commands() {
        let (hub, sent) = hub(5_000, 5_000, true);
        hub.set_presence("m1", "s1", true, vec![]);
        let chrome = chrome_key("s1");
        let caller = Arc::clone(&hub);
        let call = tokio::spawn(async move { caller.call("m1", &chrome, &agent(), &json!({ "kind": "snapshot", "tabId": "t1" })).await });
        while sent.lock().unwrap().is_empty() {
            tokio::task::yield_now().await;
        }
        hub.session_ended("s1");
        assert_eq!(call.await.unwrap().expect_err("ended").code, ClientFailureCode::NotShared);
        assert!(!hub.shares("s1"));
    }

    #[tokio::test]
    async fn a_presence_ends_after_its_time_unless_a_new_post_comes() {
        let (hub, _) = hub(5_000, 80, true);
        hub.set_presence("m1", "s1", true, vec![tab("t1")]);
        tokio::time::sleep(Duration::from_millis(50)).await;
        hub.set_presence("m1", "s1", true, vec![tab("t2")]);
        tokio::time::sleep(Duration::from_millis(50)).await;
        // The first timer ran out, but the second post keeps the presence.
        assert!(hub.shares("s1"));
        assert_eq!(hub.tabs("m1").unwrap()[0].tabs, vec![tab("t2")]);
        tokio::time::sleep(Duration::from_millis(80)).await;
        assert!(!hub.shares("s1"));
    }

    #[tokio::test]
    async fn sharing_off_and_a_new_member_on_a_session_clear_the_old_presence() {
        let (hub, _) = hub(5_000, 5_000, true);
        hub.set_presence("m1", "s1", true, vec![tab("t1")]);
        hub.set_presence("m1", "s1", false, vec![]);
        assert!(!hub.shares("s1"));
        hub.set_presence("m1", "s1", true, vec![tab("t1")]);
        hub.set_presence("m2", "s1", true, vec![tab("t9")]);
        assert!(hub.tabs("m1").is_none());
        assert_eq!(hub.tabs("m2").unwrap()[0].tabs, vec![tab("t9")]);
    }

    #[tokio::test]
    async fn the_newest_session_of_a_member_is_the_first_chrome() {
        let (hub, _) = hub(5_000, 5_000, true);
        hub.set_presence("m1", "old", true, vec![]);
        hub.set_presence("m1", "new", true, vec![]);
        hub.set_presence("m1", "old", true, vec![tab("t1")]);
        let chromes = hub.tabs("m1").unwrap();
        assert_eq!(chromes.iter().map(|chrome| chrome.chrome.clone()).collect::<Vec<_>>(), [chrome_key("new"), chrome_key("old")]);
    }

    #[tokio::test]
    async fn dispose_ends_every_session() {
        let (hub, _) = hub(5_000, 5_000, true);
        hub.set_presence("m1", "s1", true, vec![]);
        hub.dispose();
        assert!(!hub.shares("s1"));
    }
}
