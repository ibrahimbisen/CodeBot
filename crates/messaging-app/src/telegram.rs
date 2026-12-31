//! The Telegram flows of `MessagingService`: the link of a chat to this host (`connectTelegramChat`, the link lease,
//! `#linkTelegramChat`), the end of a chat (`disconnectTelegramChat`) and the relay deliveries of Telegram
//! (`#deliverTelegram`, with the removal of the bot from a chat).
use codebot_messaging::ingress::{Ingress as _, Release};
use codebot_messaging::store::ConnectionChanges;
use codebot_messaging::telegram::updates::{parse_telegram_update, telegram_link, telegram_removal};
use codebot_messaging::types::{IngressDelivery, IngressState, MessageBody, MessageTarget, Platform};
use serde_json::{Value, json};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use crate::app::{MessagingApp, warn};
use crate::credentials::{CredentialState, Values};
use crate::error::{AppError, AppResult};
use crate::flows::{ConnectPage, adapter_error, store_error};
use crate::inputs::TelegramPlace;
use crate::texts;

/// `TELEGRAM_LINK_CODE_TTL_SECONDS`: the link code, and the hold on the Telegram route that waits for it.
pub const TELEGRAM_LINK_CODE_TTL: Duration = Duration::from_secs(15 * 60);
/// `TELEGRAM_READY_TIMEOUT_MS`.
pub const TELEGRAM_READY_TIMEOUT: Duration = Duration::from_secs(15);

/// `#telegramLinkLease`: the relay socket keeps the Telegram route while a link code waits for its chat.
pub(crate) struct LinkLease {
    /// Which lease this is: the end of a code's time ends only its own lease (`clearTimeout` of the TypeScript).
    id: u64,
    _release: Release,
    timer: Option<tokio::task::JoinHandle<()>>,
}

impl Drop for LinkLease {
    fn drop(&mut self) {
        if let Some(timer) = self.timer.take() {
            timer.abort();
        }
    }
}

static NEXT_LEASE: AtomicU64 = AtomicU64::new(1);

/// `telegramLinkUrl`: `https://t.me/<bot>?startgroup=<code>` (a group) or `?start=<code>` (a direct chat).
pub fn telegram_link_url(bot_username: &str, code: &str, place: TelegramPlace) -> String {
    let base = format!("https://t.me/{}", encode_uri_component(bot_username));
    let Ok(mut url) = url::Url::parse(&base) else {
        return base;
    };
    url.query_pairs_mut().append_pair(if place == TelegramPlace::Group { "startgroup" } else { "start" }, code);
    url.to_string()
}

/// JavaScript's `encodeURIComponent`: everything but `A-Z a-z 0-9 - _ . ! ~ * ' ( )` as UTF-8 percent escapes.
pub fn encode_uri_component(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for byte in text.bytes() {
        let keep = byte.is_ascii_alphanumeric() || b"-_.!~*'()".contains(&byte);
        if keep {
            out.push(byte as char);
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

/// `telegramNotReady`: the text for the state of the relay socket when Telegram is not there.
fn telegram_not_ready(state: IngressState) -> AppError {
    AppError::new(match state {
        IngressState::Online => texts::TELEGRAM_SERVICE_UNAVAILABLE,
        IngressState::SignedOut | IngressState::NoHost => texts::TELEGRAM_RELAY_UNAVAILABLE,
        _ => texts::TELEGRAM_RELAY_UNREACHABLE,
    })
}

/// JavaScript's `Number(text)` as JSON: an integer, a finite number, or `null` (NaN).
fn js_number(text: &str) -> Value {
    let trimmed = codebot_messaging::js::js_trim(text);
    if trimmed.is_empty() {
        return json!(0);
    }
    if let Ok(integer) = trimmed.parse::<i64>() {
        return json!(integer);
    }
    trimmed
        .parse::<f64>()
        .ok()
        .filter(|number| number.is_finite())
        .and_then(serde_json::Number::from_f64)
        .map_or(Value::Null, Value::Number)
}

/// The reference of the account's `telegram_not_configured` answer.
fn not_configured(error: &AppError) -> bool {
    error.reference.as_deref().is_some_and(|reference| reference.ends_with("/telegram_not_configured"))
}

impl MessagingApp {
    /// `connectTelegramChat`: a link code from the account, and the t.me page that gives it to the bot in a group or
    /// a direct chat. The relay socket keeps the Telegram route until the chat is linked or the code ends.
    pub(crate) async fn connect_telegram_chat(&self, place: TelegramPlace, opens_page: bool) -> AppResult<ConnectPage> {
        self.end_telegram_lease();
        let release = self.ingress().acquire(Platform::Telegram);
        let id = NEXT_LEASE.fetch_add(1, Ordering::Relaxed);
        let me = self.me.clone();
        let timer = tokio::spawn(async move {
            tokio::time::sleep(TELEGRAM_LINK_CODE_TTL).await;
            if let Some(app) = me.upgrade() {
                app.end_telegram_lease_at_time(id);
            }
        });
        *self.telegram_lease.lock().unwrap_or_else(std::sync::PoisonError::into_inner) =
            Some(LinkLease { id, _release: release, timer: Some(timer) });
        // `Effect.all([ready, createLink], { concurrency: "unbounded" })`: the first failure ends the other step.
        let (bot_username, code) = match tokio::try_join!(self.telegram_ready(), self.create_telegram_link()) {
            Ok(((), link)) => link,
            Err(error) => {
                self.end_telegram_lease();
                return Err(error);
            }
        };
        let url = telegram_link_url(&bot_username, &code, place);
        if opens_page {
            self.bindings.open_link(&url).await?;
        }
        Ok(ConnectPage { url, nonce: None })
    }

    /// `telegramApp.createLink()`: the account's link code for this host.
    async fn create_telegram_link(&self) -> AppResult<(String, String)> {
        let Some(host_id) = self.bindings.host_id().await else {
            return Err(AppError::new(texts::TELEGRAM_RELAY_UNAVAILABLE));
        };
        let link = self.bindings.create_telegram_link(&host_id).await.map_err(|error| {
            if not_configured(&error) { AppError::new(texts::TELEGRAM_SERVICE_UNAVAILABLE) } else { error }
        })?;
        let text = |field: &str| link.get(field).and_then(Value::as_str).map(str::to_owned);
        match (text("botUsername"), text("code")) {
            (Some(bot_username), Some(code)) => Ok((bot_username, code)),
            _ => Err(AppError::new("The Telegram link is invalid.")),
        }
    }

    /// `#telegramReady`: the relay socket has the Telegram route (an online socket without it fails at once), or the
    /// state's error after 15 seconds.
    pub(crate) async fn telegram_ready(&self) -> AppResult<()> {
        let ingress = self.ingress();
        let gateway = ingress.telegram();
        let settled = |state: IngressState| -> Option<AppResult<()>> {
            if gateway.available() {
                Some(Ok(()))
            } else if state == IngressState::Online {
                Some(Err(telegram_not_ready(state)))
            } else {
                None
            }
        };
        if let Some(done) = settled(ingress.state()) {
            return done;
        }
        let (sender, mut states) = tokio::sync::mpsc::unbounded_channel();
        let _listening = ingress.on_state(std::sync::Arc::new(move |state| {
            let _ = sender.send(state);
        }));
        let deadline = tokio::time::sleep(TELEGRAM_READY_TIMEOUT);
        tokio::pin!(deadline);
        loop {
            tokio::select! {
                state = states.recv() => {
                    // An ingress that stopped reporting: the state stays until the time is up.
                    let Some(state) = state else {
                        (&mut deadline).await;
                        break;
                    };
                    if let Some(done) = settled(state) {
                        return done;
                    }
                }
                () = &mut deadline => break,
            }
        }
        if gateway.available() { Ok(()) } else { Err(telegram_not_ready(ingress.state())) }
    }

    /// `#endTelegramLinkLease`.
    pub(crate) fn end_telegram_lease(&self) {
        let lease = self.telegram_lease.lock().unwrap_or_else(std::sync::PoisonError::into_inner).take();
        drop(lease);
    }

    /// The end of a link code's time: its lease ends, when it is still the current one. The timer is this task, so
    /// its handle is let go instead of aborted.
    fn end_telegram_lease_at_time(&self, id: u64) {
        let lease = {
            let mut slot = self.telegram_lease.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            if slot.as_ref().is_some_and(|lease| lease.id == id) { slot.take() } else { None }
        };
        // The hold ends after the lock is let go.
        if let Some(mut lease) = lease {
            lease.timer = None;
        }
    }

    /// `disconnectTelegramChat`: the bot leaves the chat, its messages and credentials go, and the relay link ends.
    pub(crate) async fn disconnect_telegram_chat(&self, chat_id: &str) -> AppResult<()> {
        if let Some(record) = self.store.connection_for_workspace(Platform::Telegram, chat_id)
            && self.is_direct(&record.connection_id)
        {
            return self.disconnect_direct(&record).await;
        }
        let record = self.require_connection(Platform::Telegram, chat_id)?;
        let orphan = self.orphaned_orchestrator(&record).await?;
        let bot_id = self
            .credentials
            .get(&record.connection_id)
            .and_then(|values| values.get("botId").cloned())
            .filter(|bot_id| !bot_id.is_empty());
        {
            let ingress = self.ingress();
            let _hold = ingress.acquire(Platform::Telegram);
            self.stop_connection(&record.connection_id).await;
            if let Some(bot_id) = bot_id
                && record.last_error_code.as_deref() != Some("removed")
                && let Err(error) =
                    ingress.telegram().call(&bot_id, "leaveChat", json!({ "chat_id": js_number(chat_id) })).await
            {
                warn(&adapter_error(&error));
            }
        }
        self.forget_history(&record.connection_id).await;
        self.credentials.clear(&record.connection_id).await?;
        self.store.update_connection(
            &record.connection_id,
            ConnectionChanges { enabled: Some(false), last_error_code: Some(None), ..ConnectionChanges::default() },
        );
        if let Err(error) = self.unlink_relay("telegram", chat_id).await {
            warn(&error);
        }
        if let Some(orphan) = orphan {
            self.delete_orchestrator(&orphan).await;
        }
        Ok(())
    }

    /// `#deliverTelegram`: the update of a link code links the chat; any other goes to the chat's connection. When
    /// nothing takes it and the update says the bot left the chat, the connection is marked removed.
    pub(crate) async fn deliver_telegram(
        &self,
        chat_id: &str,
        delivery: IngressDelivery,
        queued: bool,
    ) -> AppResult<bool> {
        let IngressDelivery::Telegram { bot_id, body, linked } = &delivery else {
            return Ok(true);
        };
        let Some(update) = parse_telegram_update(body) else {
            return Ok(true);
        };
        let bot_id = bot_id.clone();
        if *linked && let Some(link) = telegram_link(&update) {
            if let Err(error) = self.link_telegram_chat(&bot_id, chat_id, &link.title).await {
                warn(&error);
            }
            return Ok(true);
        }
        let Some(record) =
            self.store.try_connection_for_workspace(Platform::Telegram, chat_id).map_err(store_error)?
        else {
            return Ok(true);
        };
        if record.app_id.as_deref().is_some_and(|app_id| !app_id.is_empty() && app_id != bot_id) {
            return Ok(true);
        }
        if let Some(answer) = self.engine.deliver_to_transport(&record, delivery, queued).await {
            return Ok(answer.status < 500);
        }
        if record.last_error_code.as_deref() == Some("removed")
            || self.credentials.status(&record.connection_id) == CredentialState::Missing
        {
            return Ok(true);
        }
        if !telegram_removal(&update, &bot_id, chat_id) {
            return Ok(!record.enabled);
        }
        self.stop_connection(&record.connection_id).await;
        self.store.update_connection(
            &record.connection_id,
            ConnectionChanges {
                enabled: Some(true),
                last_error_code: Some(Some("removed".to_owned())),
                ..ConnectionChanges::default()
            },
        );
        if let Err(error) = self.unlink_relay("telegram", chat_id).await {
            warn(&error);
        }
        Ok(true)
    }

    /// `#linkTelegramChat`: the chat of a link code becomes a connection of this host and the bot says so there.
    async fn link_telegram_chat(&self, bot_id: &str, chat_id: &str, title: &str) -> AppResult<()> {
        let record = self.store.ensure_connection(Platform::Telegram, chat_id, title).map_err(store_error)?;
        self.stop_connection(&record.connection_id).await;
        let bot_username = self
            .relay
            .telegram()
            .call(bot_id, "getMe", json!({}))
            .await
            .ok()
            .and_then(|me| me.username)
            .filter(|username| !username.is_empty());
        let mut values = Values::from([
            ("botId".to_owned(), bot_id.to_owned()),
            ("chatId".to_owned(), chat_id.to_owned()),
            ("chatTitle".to_owned(), title.to_owned()),
        ]);
        if let Some(username) = &bot_username {
            values.insert("botUsername".to_owned(), username.clone());
        }
        self.credentials.set(&record.connection_id, values).await?;
        let orchestrator = self.orchestrator_for(&record).await?;
        self.store.update_connection(
            &record.connection_id,
            ConnectionChanges {
                enabled: Some(true),
                workspace_name: Some(title.to_owned()),
                bot_user_id: Some(Some(bot_id.to_owned())),
                app_id: Some(Some(bot_id.to_owned())),
                last_error_code: Some(None),
                orchestrator_agent_id: Some(orchestrator),
            },
        );
        if let Some(updated) = self.store.connection(&record.connection_id) {
            self.start_connection(updated).await;
        }
        self.end_telegram_lease();
        if let Some(adapter) = self.engine.live_adapter(&record.connection_id) {
            let bot = bot_username.map_or_else(|| "CodeBot".to_owned(), |username| format!("@{username}"));
            let target = MessageTarget { platform_channel_id: chat_id.to_owned(), reply_thread_id: None };
            if let Err(error) = adapter.post(&target, &MessageBody::text(texts::telegram_linked(&bot))).await {
                warn(&adapter_error(&error));
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn link_urls_match_the_typescript() {
        assert_eq!(telegram_link_url("CodeBot_bot", "abc-123", TelegramPlace::Group), "https://t.me/CodeBot_bot?startgroup=abc-123");
        assert_eq!(telegram_link_url("CodeBot_bot", "a b+c", TelegramPlace::Direct), "https://t.me/CodeBot_bot?start=a+b%2Bc");
        assert_eq!(encode_uri_component("a/b ü!"), "a%2Fb%20%C3%BC!");
    }

    #[test]
    fn numbers_as_javascript_reads_them() {
        assert_eq!(js_number("-1001234"), json!(-1001234));
        assert_eq!(js_number(" 12 "), json!(12));
        assert_eq!(js_number(""), json!(0));
        assert_eq!(js_number("abc"), Value::Null);
    }

    #[test]
    fn not_ready_texts_follow_the_socket_state() {
        assert_eq!(telegram_not_ready(IngressState::Online).message, texts::TELEGRAM_SERVICE_UNAVAILABLE);
        assert_eq!(telegram_not_ready(IngressState::SignedOut).message, texts::TELEGRAM_RELAY_UNAVAILABLE);
        assert_eq!(telegram_not_ready(IngressState::NoHost).message, texts::TELEGRAM_RELAY_UNAVAILABLE);
        assert_eq!(telegram_not_ready(IngressState::Connecting).message, texts::TELEGRAM_RELAY_UNREACHABLE);
    }
}
