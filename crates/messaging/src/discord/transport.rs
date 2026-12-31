//! Discord deliveries into a connection (`discord-transport.ts`).
use super::api::DiscordDelivery;
use super::events::{discord_inbound_action, discord_inbound_message};
use crate::ingress::{Ingress, Release};
use crate::telegram::transport::Seen;
use crate::types::{
    ConnectionState, IngressAnswer, IngressDelivery, IngressState, MessagingTransport, Platform,
    TransportSink,
};
use async_trait::async_trait;
use std::sync::{Arc, Mutex};

const RECENT_EVENTS: usize = 2_000;

struct Inner {
    ingress: Arc<dyn Ingress>,
    guild_id: String,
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

pub struct DiscordTransport {
    inner: Arc<Inner>,
}

impl DiscordTransport {
    pub fn new(ingress: Arc<dyn Ingress>, guild_id: &str) -> Self {
        Self {
            inner: Arc::new(Inner {
                ingress,
                guild_id: guild_id.into(),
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

#[async_trait]
impl MessagingTransport for DiscordTransport {
    fn start(&self, sink: Arc<dyn TransportSink>) {
        let inner = &self.inner;
        inner.parts.lock().unwrap().sink = Some(sink);
        if inner.parts.lock().unwrap().unsubscribe_routes.is_none() {
            let weak = Arc::downgrade(inner);
            let release = inner.ingress.on_discord_routes(Arc::new(move |guilds| {
                let Some(inner) = weak.upgrade() else { return };
                inner.parts.lock().unwrap().linked = guilds.contains(&inner.guild_id);
                inner.report(inner.ingress.state());
            }));
            inner.parts.lock().unwrap().unsubscribe_routes = Some(release);
        }
        if inner.parts.lock().unwrap().release.is_none() {
            let hold = inner.ingress.acquire(Platform::Discord);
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
        let sink = self.inner.parts.lock().unwrap().sink.clone();
        let Some(sink) = sink else {
            return IngressAnswer::status(503);
        };
        let IngressDelivery::Discord(event) = delivery else {
            return IngressAnswer::status(400);
        };
        match event {
            DiscordDelivery::Removed => sink.state(ConnectionState::InvalidToken, None),
            DiscordDelivery::Interaction { interaction } => {
                if self.remember(format!("interaction:{}", interaction.id)) {
                    return IngressAnswer::OK;
                }
                if let Some(action) = discord_inbound_action(&interaction) {
                    sink.action(action);
                }
            }
            DiscordDelivery::Message { message } => {
                let key = format!("message:{}", message.id);
                if self.remember(key.clone()) {
                    return IngressAnswer::OK;
                }
                if !sink.take(discord_inbound_message(&message)).await {
                    self.inner.parts.lock().unwrap().seen.forget(&key);
                    return IngressAnswer::status(503);
                }
            }
        }
        IngressAnswer::OK
    }
}

impl DiscordTransport {
    fn remember(&self, key: String) -> bool {
        self.inner
            .parts
            .lock()
            .unwrap()
            .seen
            .remember(key, RECENT_EVENTS)
    }
}
