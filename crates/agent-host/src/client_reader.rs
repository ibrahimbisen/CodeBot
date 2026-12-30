//! `hooks.bindClient` of the provider runtime (`agent-service.ts`, `new ProviderRuntime({ hooks: { bindClient } })`):
//! the reader of each provider client. It takes the client's events in stream order and gives each to the service, as
//! the TypeScript listeners of `bindClient` do, then to the provider runtime (`ProviderRuntime::client_event`).
//!
//! - A notification: a Codex `turn/started` or `turn/completed` marks the session busy or idle
//!   ([`crate::idle_sessions`]); the slash commands may take it; `codebot/sessionSettings/updated` sends
//!   `agent-session-settings-changed`; a streaming delta goes to `handleStreamingDelta`, every other notification to
//!   `handleNotification` of the turn route.
//! - A request: after the earlier events (`afterEarlierEvents`), the tool router handles it ([`RequestHandler`]).
//! - The abort of a request (`request.signal`): at once, also before its request runs ([`CancelHandler`]).
//! - One reader thread per client waits for events ([`crate::providers::runtime::ProviderRuntime::wait_client_event`])
//!   and hands each batch to the agent thread, where the events are handled one after the other. The reader ends when
//!   the client's stream ends or the host is gone.
//!
//! Owner: RT-WIRE3.
use crate::host::AgentHost;
use crate::ports::SharedClient;
use crate::providers::client::{ClientWait, ReaderEvent};
use codebot_runtime::agent_client::{ClientEvent, Notification, RequestId, ServerRequest};
use serde_json::{Value, json};
use std::sync::{Arc, Mutex, OnceLock, PoisonError, Weak};
use std::time::Duration;

/// How long the reader waits for an event before it checks that the host is still there.
const WAIT: Duration = Duration::from_millis(500);

/// `#tools.handle(client, request)`: the tool router (AGENT-TOOLS).
pub type RequestHandler = Arc<dyn Fn(&Arc<AgentHost>, &SharedClient, ServerRequest) + Send + Sync>;
/// The `abort` listener of a request: its id, and whether the provider stopped waiting (`PROVIDER_STOPPED_WAITING`).
pub type CancelHandler = Arc<dyn Fn(&Arc<AgentHost>, &SharedClient, &RequestId, bool) + Send + Sync>;
/// `#slashCommands.handleNotification(client, notification)`: true when the slash commands took the notification.
pub type NotificationTaker = Arc<dyn Fn(&Arc<AgentHost>, &SharedClient, &Notification) -> bool + Send + Sync>;

/// The parts that the readers give events to. Each part sets its hook at the host setup.
#[derive(Default)]
pub struct ClientReaders {
    requests: OnceLock<RequestHandler>,
    cancellations: OnceLock<CancelHandler>,
    slash_commands: OnceLock<NotificationTaker>,
}

impl ClientReaders {
    /// Sets the tool router.
    pub fn set_request_handler(&self, handler: RequestHandler) {
        if self.requests.set(handler).is_err() {
            tracing::warn!("The request handler of the client readers was already set.");
        }
    }

    /// Sets the abort listener of the tool router.
    pub fn set_cancel_handler(&self, handler: CancelHandler) {
        if self.cancellations.set(handler).is_err() {
            tracing::warn!("The cancel handler of the client readers was already set.");
        }
    }

    /// Sets the slash commands' look at each notification.
    pub fn set_slash_commands(&self, taker: NotificationTaker) {
        if self.slash_commands.set(taker).is_err() {
            tracing::warn!("The slash commands of the client readers were already set.");
        }
    }
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// `bindClient(client)`: starts the reader of a new client (before its first event can be read).
pub fn bind(host: &Arc<AgentHost>, client: &SharedClient) {
    let weak = Arc::downgrade(host);
    let client = SharedClient::clone(client);
    let started = std::thread::Builder::new().name("codebot-client-reader".into()).spawn(move || read(&weak, &client));
    if let Err(error) = started {
        tracing::error!(%error, "The reader of a provider client could not start.");
    }
}

/// The reader loop of one client.
fn read(host: &Weak<AgentHost>, client: &SharedClient) {
    loop {
        let Some(providers) = host.upgrade().map(|host| Arc::clone(host.providers())) else { return };
        match providers.wait_client_event(client, WAIT) {
            ClientWait::Idle => continue,
            ClientWait::Closed => return,
            ClientWait::Ready => {}
        }
        let Some(live) = host.upgrade() else { return };
        let batch = SharedClient::clone(client);
        if live.run_blocking(move |host| take_events(&host, &batch)).is_err() {
            return;
        }
    }
}

/// Handles every event that is in the client's stream now, in order, on the agent thread.
fn take_events(host: &Arc<AgentHost>, client: &SharedClient) {
    while let Some(item) = host.providers().next_reader_event(client) {
        match item {
            ReaderEvent::Event(event) => {
                handle(host, client, &event);
                host.providers().client_event(client, &event);
            }
            ReaderEvent::RequestCancelled { id, provider_stopped_waiting } => {
                if let Some(cancel) = host.client_readers().cancellations.get().cloned() {
                    cancel(host, client, &id, provider_stopped_waiting);
                }
            }
        }
    }
}

/// The `bindClient` listeners for one event.
fn handle(host: &Arc<AgentHost>, client: &SharedClient, event: &ClientEvent) {
    match event {
        ClientEvent::Notification(notification) => notify(host, client, notification),
        ClientEvent::Request(request) => {
            let Some(handler) = host.client_readers().requests.get().cloned() else {
                tracing::error!(method = %request.method, "A provider request came, and the app has no tool router.");
                return;
            };
            let (client, request) = (SharedClient::clone(client), request.clone());
            host.turns().after_earlier_events(host, move |host| handler(&host, &client, request));
        }
        ClientEvent::Diagnostic { .. } | ClientEvent::Exit { .. } => {}
    }
}

/// The `notification` listener of `bindClient`.
fn notify(host: &Arc<AgentHost>, client: &SharedClient, notification: &Notification) {
    let provider = lock(client).capabilities().provider.clone();
    let started = notification.method == "turn/started";
    host.turn_origins().note(&notification.method, &notification.params);
    if provider == "codex" && (started || notification.method == "turn/completed") {
        let thread = notification.params.get("threadId").and_then(Value::as_str).filter(|thread| !thread.is_empty());
        if let Some(thread) = thread {
            if started {
                host.idle_sessions().busy(host, thread, client);
            } else {
                host.idle_sessions().idle(host, thread, client);
            }
        }
    }
    if let Some(taker) = host.client_readers().slash_commands.get().cloned()
        && taker(host, client, notification)
    {
        return;
    }
    if notification.method == crate::rewind::BACKGROUND_RESULT_METHOD {
        crate::rewind::take_background_result(host, &notification.params);
        return;
    }
    if notification.method == "codebot/sessionSettings/updated" {
        let thread = notification.params.get("threadId").and_then(Value::as_str).filter(|thread| !thread.is_empty());
        let agent = thread.and_then(|thread| crate::conversation::agent_for_thread(host, thread));
        if let Some(agent) = agent {
            host.emit(json!({ "type": "agent-session-settings-changed", "agentId": agent }));
        }
        return;
    }
    if notification.method == "item/completed"
        && let Some(item) = notification.params.get("item")
        && item.get("type").and_then(Value::as_str) == Some("agentMessage")
        && let Some(text) = item.get("text").and_then(Value::as_str)
    {
        // A local page that the agent links in its reply is the page of that dev server.
        crate::dev_servers::dev_servers().note_reply_text(text);
    }
    if codebot_runtime::turn_lifecycle::is_streaming_delta(&notification.method) {
        host.turns().handle_streaming_delta(host, notification.clone());
        return;
    }
    // `Effect.runFork(handleNotification(..))`: nothing waits for the event's end.
    drop(host.turns().handle_notification(host, notification.clone(), SharedClient::clone(client)));
}
