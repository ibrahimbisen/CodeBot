//! Telegram updates into a connection (`telegram-transport.ts`).
use super::chats::TelegramChatState;
use super::updates::{TelegramUpdateEvent, parse_telegram_update, telegram_update_event};
use crate::ingress::{Ingress, Release};
use crate::types::{
    ConnectionIdentity, ConnectionState, IngressAnswer, IngressDelivery, IngressState,
    MessagingTransport, Platform, TransportSink,
};
use async_trait::async_trait;
use serde_json::json;
use std::collections::{HashSet, VecDeque};
use std::sync::{Arc, Mutex};

const RECENT_UPDATES: usize = 2_000;

/// The ids seen last, oldest forgotten first.
#[derive(Default)]
pub(crate) struct Seen<T: std::hash::Hash + Eq + Clone> {
    set: HashSet<T>,
    order: VecDeque<T>,
}

impl<T: std::hash::Hash + Eq + Clone> Seen<T> {
    /// `true` when the id was there before.
    pub(crate) fn remember(&mut self, id: T, limit: usize) -> bool {
        if self.set.contains(&id) {
            return true;
        }
        self.set.insert(id.clone());
        self.order.push_back(id);
        if self.set.len() > limit
            && let Some(oldest) = self.order.pop_front()
        {
            self.set.remove(&oldest);
        }
        false
    }

    pub(crate) fn forget(&mut self, id: &T) {
        if self.set.remove(id) {
            self.order.retain(|known| known != id);
        }
    }
}

struct Inner {
    identity: ConnectionIdentity,
    ingress: Arc<dyn Ingress>,
    state: Arc<TelegramChatState>,
    chat_id: String,
    parts: Mutex<Parts>,
}

#[derive(Default)]
struct Parts {
    sink: Option<Arc<dyn TransportSink>>,
    release: Option<Release>,
    unsubscribe: Option<Release>,
    unsubscribe_routes: Option<Release>,
    linked: Option<bool>,
    seen: Seen<i64>,
}

pub struct TelegramTransport {
    inner: Arc<Inner>,
}

impl TelegramTransport {
    pub fn new(
        identity: ConnectionIdentity,
        ingress: Arc<dyn Ingress>,
        state: Arc<TelegramChatState>,
        chat_id: &str,
    ) -> Self {
        Self {
            inner: Arc::new(Inner {
                identity,
                ingress,
                state,
                chat_id: chat_id.into(),
                parts: Mutex::default(),
            }),
        }
    }
}

impl Inner {
    fn report(&self, state: IngressState) {
        let (sink, linked) = {
            let parts = self.parts.lock().unwrap();
            (parts.sink.clone(), parts.linked.unwrap_or(true))
        };
        let Some(sink) = sink else { return };
        let reported = if state == IngressState::Online && self.ingress.telegram().available() {
            if linked {
                ConnectionState::Connected
            } else {
                ConnectionState::NotLinked
            }
        } else if state == IngressState::Connecting {
            ConnectionState::Connecting
        } else {
            ConnectionState::RelayUnavailable
        };
        sink.state(reported, None);
    }
}

#[async_trait]
impl MessagingTransport for TelegramTransport {
    fn start(&self, sink: Arc<dyn TransportSink>) {
        let inner = &self.inner;
        inner.parts.lock().unwrap().sink = Some(sink);
        if inner.parts.lock().unwrap().unsubscribe_routes.is_none() {
            let weak = Arc::downgrade(inner);
            let chat_id = inner.chat_id.clone();
            let release = inner.ingress.on_linked_routes(
                Platform::Telegram,
                Arc::new(move |ids| {
                    let Some(inner) = weak.upgrade() else { return };
                    inner.parts.lock().unwrap().linked =
                        Some(ids.is_none_or(|ids| ids.contains(&chat_id)));
                    inner.report(inner.ingress.state());
                }),
            );
            inner.parts.lock().unwrap().unsubscribe_routes = Some(release);
        }
        if inner.parts.lock().unwrap().release.is_none() {
            let hold = inner.ingress.acquire(Platform::Telegram);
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
        parts.linked = None;
        parts.release = None;
    }

    async fn deliver(&self, delivery: IngressDelivery) -> IngressAnswer {
        let inner = &self.inner;
        let sink = inner.parts.lock().unwrap().sink.clone();
        let (Some(sink), IngressDelivery::Telegram { body, .. }) = (sink, &delivery) else {
            return IngressAnswer::status(503);
        };
        let Some(update) = parse_telegram_update(body) else {
            return IngressAnswer::status(400);
        };
        let update_id = update.get("update_id").and_then(serde_json::Value::as_i64);
        if let Some(update_id) = update_id
            && inner
                .parts
                .lock()
                .unwrap()
                .seen
                .remember(update_id, RECENT_UPDATES)
        {
            return IngressAnswer::OK;
        }
        let Some(event) = telegram_update_event(
            &update,
            &inner.identity.bot_user_id,
            &inner.chat_id,
            &inner.state,
        ) else {
            return IngressAnswer::OK;
        };
        match event {
            TelegramUpdateEvent::Removed => sink.state(ConnectionState::Removed, None),
            TelegramUpdateEvent::Renamed { title } => sink.renamed(&title),
            TelegramUpdateEvent::Message(message) => {
                if !sink.take(*message).await {
                    if let Some(update_id) = update_id {
                        inner.parts.lock().unwrap().seen.forget(&update_id);
                    }
                    return IngressAnswer::status(503);
                }
            }
            TelegramUpdateEvent::Action {
                callback_query_id,
                action,
            } => {
                let _ = inner
                    .ingress
                    .telegram()
                    .call(
                        &inner.identity.bot_user_id,
                        "answerCallbackQuery",
                        json!({ "callback_query_id": callback_query_id }),
                    )
                    .await;
                if let Some(action) = action {
                    sink.action(action);
                }
            }
        }
        IngressAnswer::OK
    }
}
