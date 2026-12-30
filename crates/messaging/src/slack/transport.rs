//! Slack deliveries into a connection (`slack-events-transport.ts`).
use super::events::{slack_inbound_action, slack_inbound_message};
use crate::ingress::{Ingress, Release};
use crate::telegram::transport::Seen;
use crate::types::{
    ConnectionIdentity, ConnectionState, IngressAnswer, IngressDelivery, IngressState,
    MessagingTransport, Platform, SlackDeliveryKind, TransportSink,
};
use async_trait::async_trait;
use serde_json::Value;
use std::sync::{Arc, Mutex};

const RECENT_EVENTS: usize = 2_000;

struct Inner {
    identity: ConnectionIdentity,
    ingress: Arc<dyn Ingress>,
    parts: Mutex<Parts>,
}

struct Parts {
    sink: Option<Arc<dyn TransportSink>>,
    release: Option<Release>,
    unsubscribe: Option<Release>,
    unsubscribe_routes: Option<Release>,
    linked: bool,
    seen: Seen<String>,
}

pub struct SlackEventsTransport {
    inner: Arc<Inner>,
}

impl SlackEventsTransport {
    pub fn new(identity: ConnectionIdentity, ingress: Arc<dyn Ingress>) -> Self {
        Self {
            inner: Arc::new(Inner {
                identity,
                ingress,
                parts: Mutex::new(Parts {
                    sink: None,
                    release: None,
                    unsubscribe: None,
                    unsubscribe_routes: None,
                    linked: true,
                    seen: Seen::default(),
                }),
            }),
        }
    }
}

impl Inner {
    fn report(&self, state: IngressState) {
        let (sink, linked) = {
            let parts = self.parts.lock().unwrap();
            (parts.sink.clone(), parts.linked)
        };
        let Some(sink) = sink else { return };
        sink.state(
            match state {
                IngressState::Online if linked => ConnectionState::Connected,
                IngressState::Online => ConnectionState::NotLinked,
                IngressState::Connecting => ConnectionState::Connecting,
                _ => ConnectionState::RelayUnavailable,
            },
            None,
        );
    }
}

fn parse_record(text: &str) -> Option<Value> {
    serde_json::from_str::<Value>(text)
        .ok()
        .filter(Value::is_object)
}

/// The `payload` field of an interactivity body (`application/x-www-form-urlencoded`).
fn interactivity_payload(body: &str) -> Option<Value> {
    let payload = url::form_urlencoded::parse(body.as_bytes())
        .find(|(key, _)| key == "payload")?
        .1
        .into_owned();
    parse_record(&payload)
}

#[async_trait]
impl MessagingTransport for SlackEventsTransport {
    fn start(&self, sink: Arc<dyn TransportSink>) {
        let inner = &self.inner;
        inner.parts.lock().unwrap().sink = Some(sink);
        if inner.parts.lock().unwrap().unsubscribe_routes.is_none() {
            let weak = Arc::downgrade(inner);
            let release = inner.ingress.on_linked_routes(
                Platform::Slack,
                Arc::new(move |ids| {
                    let Some(inner) = weak.upgrade() else { return };
                    inner.parts.lock().unwrap().linked =
                        ids.is_none_or(|ids| ids.contains(&inner.identity.workspace_id));
                    inner.report(inner.ingress.state());
                }),
            );
            inner.parts.lock().unwrap().unsubscribe_routes = Some(release);
        }
        if inner.parts.lock().unwrap().release.is_none() {
            let hold = inner.ingress.acquire(Platform::Slack);
            inner.parts.lock().unwrap().release = Some(hold);
        }
        if inner.parts.lock().unwrap().unsubscribe.is_none() {
            let weak = Arc::downgrade(inner);
            let release = inner.ingress.on_state(Arc::new(move |state| {
                if let Some(inner) = weak.upgrade() {
                    inner.report(state);
                }
            }));
            inner.parts.lock().unwrap().unsubscribe = Some(release);
        }
        inner.report(inner.ingress.state());
    }

    async fn stop(&self) {
        let mut parts = self.inner.parts.lock().unwrap();
        parts.sink = None;
        parts.unsubscribe = None;
        parts.unsubscribe_routes = None;
        parts.linked = true;
        parts.release = None;
    }

    async fn deliver(&self, delivery: IngressDelivery) -> IngressAnswer {
        let inner = &self.inner;
        let sink = inner.parts.lock().unwrap().sink.clone();
        let Some(sink) = sink else {
            return IngressAnswer::status(503);
        };
        let IngressDelivery::Slack { kind, body, .. } = delivery else {
            return IngressAnswer::status(400);
        };
        let text = String::from_utf8_lossy(&body).into_owned();
        let identity = &inner.identity;
        if kind == SlackDeliveryKind::Interactivity {
            let Some(payload) = interactivity_payload(&text) else {
                return IngressAnswer::status(400);
            };
            if payload
                .get("api_app_id")
                .is_some_and(|id| id.as_str() != Some(identity.app_id.as_str()))
            {
                return IngressAnswer::status(404);
            }
            if let Some(action) = slack_inbound_action(&payload, &identity.workspace_id) {
                sink.action(action);
            }
            return IngressAnswer::OK;
        }
        let Some(event_body) = parse_record(&text) else {
            return IngressAnswer::status(400);
        };
        if event_body.get("type").and_then(Value::as_str) != Some("event_callback") {
            return IngressAnswer::OK;
        }
        if event_body.get("api_app_id").and_then(Value::as_str) != Some(identity.app_id.as_str()) {
            return IngressAnswer::status(404);
        }
        let event_id = event_body.get("event_id").and_then(Value::as_str);
        if let Some(event_id) = event_id
            && inner
                .parts
                .lock()
                .unwrap()
                .seen
                .remember(event_id.to_string(), RECENT_EVENTS)
        {
            return IngressAnswer::OK;
        }
        let event = event_body.get("event").filter(|e| e.is_object());
        match event.and_then(|e| e.get("type")).and_then(Value::as_str) {
            Some("app_uninstalled" | "tokens_revoked") => {
                sink.state(ConnectionState::InvalidToken, None);
                return IngressAnswer::OK;
            }
            Some("channel_created") => {
                if let Some(id) = event
                    .and_then(|e| e.get("channel"))
                    .and_then(|c| c.get("id"))
                    .and_then(Value::as_str)
                {
                    sink.place_created(id);
                }
                return IngressAnswer::OK;
            }
            _ => {}
        }
        if let Some(message) =
            slack_inbound_message(&event_body, &identity.workspace_id, &identity.bot_user_id)
            && !sink.take(message).await
        {
            if let Some(event_id) = event_id {
                inner
                    .parts
                    .lock()
                    .unwrap()
                    .seen
                    .forget(&event_id.to_string());
            }
            return IngressAnswer::status(503);
        }
        IngressAnswer::OK
    }
}
