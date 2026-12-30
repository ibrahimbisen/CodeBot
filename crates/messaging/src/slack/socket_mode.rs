//! Direct mode: Slack Socket Mode with the app-level token (`xapp-...`) on this computer, no relay.
//!
//! [`SlackSocketMode::run`] opens a websocket with `apps.connections.open`, acknowledges every envelope, and
//! hands events and button clicks to the transport in the shape the relay's HTTP delivery had: the event JSON
//! for events, and a `payload=<json>` form body for interactivity. It starts no task of its own.
//!
//! A connection that goes silent (a half-open TCP link after sleep or a network change) is noticed as the app's
//! relay socket notices it (`signal-ingress.ts`): a ping every 30 s, and no pong within 10 s ends the connection, so
//! a new one opens.
use crate::backoff::{Backoff, ClientEnd};
use crate::http::{HttpBody, HttpClient, HttpRequest, Method};
use crate::types::{IngressDelivery, IngressState, MessagingTransport, SlackDeliveryKind};
use crate::ws::{Message, WsStream, connect};
use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use std::sync::Arc;
use std::time::Duration;
use tokio::time::{Instant, MissedTickBehavior};
use tokio_tungstenite::tungstenite::Bytes;
use tokio_util::sync::CancellationToken;

/// `PING_INTERVAL_MS` of the app's relay socket.
pub const PING_INTERVAL: Duration = Duration::from_secs(30);
/// `PONG_TIMEOUT_MS` of the app's relay socket.
pub const PONG_TIMEOUT: Duration = Duration::from_secs(10);

#[derive(Debug, Clone)]
pub struct SocketModeOptions {
    pub api_origin: String,
    /// The first wait after a failed connection. It doubles after each failure, up to `max_retry_delay`.
    pub retry_delay: Duration,
    pub max_retry_delay: Duration,
    /// How often an open connection is pinged.
    pub ping_interval: Duration,
    /// How long a ping waits for its pong before the connection counts as gone.
    pub pong_timeout: Duration,
}

impl Default for SocketModeOptions {
    fn default() -> Self {
        Self {
            api_origin: super::web_api::SLACK_API_ORIGIN.to_string(),
            retry_delay: Duration::from_secs(2),
            max_retry_delay: crate::backoff::DEFAULT_MAX_DELAY,
            ping_interval: PING_INTERVAL,
            pong_timeout: PONG_TIMEOUT,
        }
    }
}

pub struct SlackSocketMode {
    app_token: String,
    transport: Arc<dyn MessagingTransport>,
    report: Arc<dyn Fn(IngressState) + Send + Sync>,
    options: SocketModeOptions,
    http: HttpClient,
}

enum Ended {
    Cancelled,
    /// `true`: the connection said hello before it ended, so the next failure waits the shortest time again.
    Reconnect(bool),
    /// The app token is refused: retrying does not help.
    Refused,
}

impl SlackSocketMode {
    pub fn new(
        app_token: &str,
        transport: Arc<dyn MessagingTransport>,
        report: Arc<dyn Fn(IngressState) + Send + Sync>,
        options: SocketModeOptions,
    ) -> Self {
        Self {
            app_token: app_token.into(),
            transport,
            report,
            options,
            http: HttpClient::new(),
        }
    }

    pub async fn run(&self, cancel: CancellationToken) -> ClientEnd {
        let mut backoff = Backoff::new(self.options.retry_delay, self.options.max_retry_delay);
        loop {
            (self.report)(IngressState::Connecting);
            let ended = match self.open().await {
                Ok(socket) => self.session(socket, &cancel).await,
                Err(refused) => {
                    tracing::warn!(
                        "slack socket mode: {}",
                        if refused {
                            "token refused"
                        } else {
                            "could not connect"
                        }
                    );
                    if refused {
                        Ended::Refused
                    } else {
                        Ended::Reconnect(false)
                    }
                }
            };
            (self.report)(IngressState::Unavailable);
            match ended {
                Ended::Cancelled => return ClientEnd::Cancelled,
                Ended::Refused => return ClientEnd::Refused,
                Ended::Reconnect(worked) => {
                    if worked {
                        backoff.reset();
                    }
                }
            }
            tokio::select! {
                () = cancel.cancelled() => return ClientEnd::Cancelled,
                () = tokio::time::sleep(backoff.next_delay()) => {}
            }
        }
    }

    /// `Err(true)`: Slack refused the token. `Err(false)`: a failure that may pass.
    async fn open(&self) -> Result<WsStream, bool> {
        let request = HttpRequest::new(
            Method::Post,
            format!(
                "{}/api/apps.connections.open",
                self.options.api_origin.trim_end_matches('/')
            ),
        )
        .header("Authorization", format!("Bearer {}", self.app_token))
        .body(HttpBody::Form(Vec::new()))
        .timeout(Duration::from_secs(20));
        let response = self.http.send(request).await.map_err(|_| false)?;
        let payload = response.json().ok_or(false)?;
        if payload["ok"].as_bool() != Some(true) {
            let refused = matches!(
                payload["error"].as_str(),
                Some(
                    "invalid_auth"
                        | "not_authed"
                        | "token_revoked"
                        | "account_inactive"
                        | "invalid_token"
                )
            );
            return Err(refused);
        }
        let url = payload["url"].as_str().ok_or(false)?;
        connect(url).await.map_err(|_| false)
    }

    async fn session(&self, mut socket: WsStream, cancel: &CancellationToken) -> Ended {
        let mut hello = false;
        let interval = self.options.ping_interval;
        let mut pings = tokio::time::interval_at(Instant::now() + interval, interval);
        pings.set_missed_tick_behavior(MissedTickBehavior::Delay);
        // The time the last ping's pong is due by, while it has not come.
        let mut pong_due: Option<Instant> = None;
        loop {
            let due = pong_due;
            let pong_deadline = async move {
                match due {
                    Some(due) => tokio::time::sleep_until(due).await,
                    None => std::future::pending().await,
                }
            };
            tokio::select! {
                // Frames first: a pong that came while a delivery was handled counts before its deadline does.
                biased;
                () = cancel.cancelled() => {
                    let _ = socket.close(None).await;
                    return Ended::Cancelled;
                }
                frame = socket.next() => {
                    let text = match frame {
                        Some(Ok(Message::Text(text))) => text,
                        Some(Ok(Message::Pong(_))) => {
                            pong_due = None;
                            continue;
                        }
                        Some(Ok(Message::Close(_)) | Err(_)) | None => return Ended::Reconnect(hello),
                        Some(Ok(_)) => continue,
                    };
                    let Ok(envelope) = serde_json::from_str::<Value>(text.as_str()) else { continue };
                    let receipt = envelope["envelope_id"]
                        .as_str()
                        .map(|id| Message::text(json!({"envelope_id": id}).to_string()));
                    let is_event = envelope["type"].as_str() == Some("events_api");
                    if !is_event
                        && let Some(receipt) = &receipt
                        && socket.send(receipt.clone()).await.is_err()
                    {
                        return Ended::Reconnect(hello);
                    }
                    match envelope["type"].as_str() {
                        Some("hello") => {
                            hello = true;
                            (self.report)(IngressState::Online);
                        }
                        Some("disconnect") => return Ended::Reconnect(hello),
                        Some("events_api") => {
                            let body = envelope["payload"].to_string().into_bytes();
                            let retry_num = envelope["retry_attempt"].as_u64().map(|n| n as u32);
                            let answer = self.transport
                                .deliver(IngressDelivery::Slack { kind: SlackDeliveryKind::Events, retry_num, body })
                                .await;
                            if answer.status < 500
                                && let Some(receipt) = receipt
                                && socket.send(receipt).await.is_err()
                            {
                                return Ended::Reconnect(hello);
                            }
                        }
                        Some("interactive") => {
                            let form = url::form_urlencoded::Serializer::new(String::new())
                                .append_pair("payload", &envelope["payload"].to_string())
                                .finish();
                            self.transport
                                .deliver(IngressDelivery::Slack {
                                    kind: SlackDeliveryKind::Interactivity,
                                    retry_num: None,
                                    body: form.into_bytes(),
                                })
                                .await;
                        }
                        _ => {}
                    }
                }
                () = pong_deadline => {
                    // No pong in time: the link is gone without a close (TS: `socket.terminate()`).
                    tracing::warn!("slack socket mode: no pong in time, opening a new connection");
                    return Ended::Reconnect(hello);
                }
                _ = pings.tick() => {
                    if pong_due.is_none() {
                        if socket.send(Message::Ping(Bytes::new())).await.is_err() {
                            return Ended::Reconnect(hello);
                        }
                        pong_due = Some(Instant::now() + self.options.pong_timeout);
                    }
                }
            }
        }
    }
}
