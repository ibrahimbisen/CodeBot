//! The `MessagingDriver` of direct connections.
//!
//! A direct connection uses the same adapter and transport as a relay connection of its platform. The difference is
//! the ingress: a [`LocalIngress`] per connection (per bot for Telegram) whose platform access is the direct client
//! (`DiscordRest`, `BotApiGateway`; Slack's adapter calls the Web API itself), and whose deliveries come from the
//! direct event client (Slack Socket Mode, Discord gateway, Telegram long poll) that [`DirectTransport`] runs.
//!
//! States: the client's connecting/online/offline become `connecting`/`connected`/`reconnecting` (there is no relay,
//! so `relay_unavailable` never shows); a refused token becomes `invalid_token`; Telegram's 429 becomes
//! `rate_limited` with the time, and its 409 (a webhook is set, or another program reads the updates) `error`.
//! The client loops retry with exponential backoff (`crate::backoff`).
//!
//! Credentials of a direct connection (the host adds the tokens from the vault): `connectionId`, `botToken`, and
//! Slack `appToken`; Discord `guildId`, `guildName`, `appId`; Telegram `chatId`, `chatTitle`, `botUsername`.
use super::DirectOrigins;
use crate::backoff::ClientEnd;
use crate::discord::api::{DiscordApi, DiscordApiRequest, DiscordUploadFile};
use crate::discord::gateway::{DiscordGateway, GatewayOptions};
use crate::discord::rest::DiscordRest;
use crate::history::MessagingHistoryStore;
use crate::ingress::{Ingress, LocalIngress};
use crate::slack::socket_mode::{SlackSocketMode, SocketModeOptions};
use crate::telegram::bot_api::{BotApiGateway, PollOptions, PollState, TelegramPoller};
use crate::telegram::gateway::{TelegramCallResult, TelegramGateway};
use crate::types::{
    AdapterError, AdapterResult, ConnectionIdentity, ConnectionState, DriverOptions, InboundAction,
    InboundMessage, IngressAnswer, IngressDelivery, IngressState, MessagingAdapter,
    MessagingDriver, MessagingTransport, Platform, TransportSink,
};
use async_trait::async_trait;
use futures_util::future::BoxFuture;
use serde_json::Value;
use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::{Arc, Mutex, OnceLock, Weak};
use std::time::Duration;
use tokio::task::JoinSet;
use tokio_util::sync::CancellationToken;

/// How long `stop` waits for a client loop to end before it aborts it.
const STOP_GRACE: Duration = Duration::from_secs(5);

/// Retry and poll settings of the direct clients. The defaults are for production; tests shorten them.
#[derive(Debug, Clone)]
pub struct DirectClientOptions {
    pub retry_delay: Duration,
    pub max_retry_delay: Duration,
    pub telegram_long_poll_seconds: u64,
}

impl Default for DirectClientOptions {
    fn default() -> Self {
        Self {
            retry_delay: Duration::from_secs(2),
            max_retry_delay: crate::backoff::DEFAULT_MAX_DELAY,
            telegram_long_poll_seconds: 25,
        }
    }
}

/// A platform access that a direct connection of another platform never uses.
struct NoTelegram;
struct NoDiscord;

#[async_trait]
impl TelegramGateway for NoTelegram {
    fn available(&self) -> bool {
        false
    }
    async fn call(&self, _: &str, _: &str, _: Value) -> AdapterResult<TelegramCallResult> {
        Err(AdapterError::other("not_telegram"))
    }
    async fn download(&self, _: &str, _: &Path, _: u64) -> AdapterResult<()> {
        Err(AdapterError::other("not_telegram"))
    }
    async fn upload(&self, _: &str, _: &Path) -> AdapterResult<i64> {
        Err(AdapterError::other("not_telegram"))
    }
}

#[async_trait]
impl DiscordApi for NoDiscord {
    async fn call(
        &self,
        _: DiscordApiRequest,
        _: Option<DiscordUploadFile>,
    ) -> AdapterResult<Value> {
        Err(AdapterError::other("not_discord"))
    }
}

fn value(credentials: &HashMap<String, String>, key: &str) -> String {
    credentials.get(key).cloned().unwrap_or_default()
}

/// The parts one Slack or Discord connection shares between its adapter and its transport.
struct Parts {
    token: String,
    ingress: Arc<LocalIngress>,
    inner: Arc<dyn MessagingDriver>,
    rest: Option<Arc<DiscordRest>>,
}

/// A Telegram poll and the connections that read from it.
type HubEntry = (Arc<TelegramHub>, HashSet<String>);
/// The Telegram hubs of this process by Bot API origin and bot token (every driver's).
type PollingHubs = HashMap<(String, String), Vec<Weak<TelegramHub>>>;

/// Telegram lets one reader at a time wait in `getUpdates`: a new call ends the one that waits with 409 ("terminated
/// by other getUpdates request"), which a running connection shows as `error`. So whatever asks about a bot (the
/// probe) first looks here whether this process polls it.
fn polling_hubs() -> &'static Mutex<PollingHubs> {
    static HUBS: OnceLock<Mutex<PollingHubs>> = OnceLock::new();
    HUBS.get_or_init(Mutex::default)
}

fn hub_key(origin: &str, token: &str) -> (String, String) {
    (origin.trim_end_matches('/').to_string(), token.to_string())
}

fn register_hub(origin: &str, token: &str, hub: &Arc<TelegramHub>) {
    let mut hubs = polling_hubs().lock().unwrap();
    hubs.retain(|_, known| {
        known.retain(|weak| weak.strong_count() > 0);
        !known.is_empty()
    });
    hubs.entry(hub_key(origin, token))
        .or_default()
        .push(Arc::downgrade(hub));
}

/// While a connection of this process polls the bot (`origin`, `token`): the chats its poll saw, newest first, in
/// place of a `getUpdates` of the caller. `None` while nothing here polls it.
pub(crate) fn telegram_polled_chats(origin: &str, token: &str) -> Option<Vec<super::DirectPlace>> {
    let hubs: Vec<Arc<TelegramHub>> = polling_hubs()
        .lock()
        .unwrap()
        .get(&hub_key(origin, token))
        .into_iter()
        .flatten()
        .filter_map(Weak::upgrade)
        .collect();
    let mut chats: Option<Vec<super::DirectPlace>> = None;
    for hub in hubs.iter().filter(|hub| hub.polls()) {
        let known = chats.get_or_insert_with(Vec::new);
        for place in hub.seen.lock().unwrap().iter() {
            if !known.iter().any(|p| p.id == place.id) {
                known.push(place.clone());
            }
        }
    }
    chats
}

/// The transport and sink of one chat of a shared Telegram poll.
type Route = (Arc<dyn MessagingTransport>, Arc<DirectSink>);
type IsCurrent = Arc<dyn Fn() -> bool + Send + Sync>;

pub struct DirectDriver {
    platform: Platform,
    origins: DirectOrigins,
    options: DirectClientOptions,
    history: Option<Arc<dyn MessagingHistoryStore>>,
    parts: Mutex<HashMap<String, Arc<Parts>>>,
    /// One hub per Telegram bot token, with the connections that use it.
    hubs: Mutex<HashMap<String, HubEntry>>,
}

impl DirectDriver {
    pub fn new(
        platform: Platform,
        origins: DirectOrigins,
        options: DirectClientOptions,
        history: Option<Arc<dyn MessagingHistoryStore>>,
    ) -> Self {
        Self {
            platform,
            origins,
            options,
            history,
            parts: Mutex::default(),
            hubs: Mutex::default(),
        }
    }

    /// Drops what the driver keeps for a connection (call it when the connection is closed for good).
    pub fn forget(&self, connection_id: &str) {
        self.parts.lock().unwrap().remove(connection_id);
        self.hubs.lock().unwrap().retain(|_, (_, users)| {
            users.remove(connection_id);
            !users.is_empty()
        });
    }

    /// The Telegram chats that wrote to a bot that runs now (for the chat picker while the bot polls).
    pub fn telegram_seen_chats(&self, bot_token: &str) -> Option<Vec<super::DirectPlace>> {
        let hubs = self.hubs.lock().unwrap();
        let (hub, _) = hubs.get(bot_token)?;
        Some(hub.seen.lock().unwrap().clone())
    }

    fn parts(&self, credentials: &HashMap<String, String>) -> Arc<Parts> {
        let connection_id = value(credentials, "connectionId");
        let token = value(credentials, "botToken");
        let mut all = self.parts.lock().unwrap();
        if let Some(parts) = all.get(&connection_id)
            && parts.token == token
        {
            return Arc::clone(parts);
        }
        let parts = Arc::new(match self.platform {
            Platform::Discord => {
                let rest = Arc::new(DiscordRest::new(
                    &self.origins.discord_api,
                    &token,
                    &value(credentials, "appId"),
                ));
                let ingress = Arc::new(LocalIngress::new(
                    Arc::new(NoTelegram),
                    rest.clone() as Arc<dyn DiscordApi>,
                ));
                Parts {
                    inner: Arc::new(crate::discord::DiscordDriver::new(Some(
                        ingress.clone() as Arc<dyn Ingress>
                    ))),
                    token,
                    ingress,
                    rest: Some(rest),
                }
            }
            _ => {
                let ingress =
                    Arc::new(LocalIngress::new(Arc::new(NoTelegram), Arc::new(NoDiscord)));
                Parts {
                    inner: Arc::new(crate::slack::SlackDriver::new(
                        Some(self.origins.slack_api.clone()),
                        Some(ingress.clone() as Arc<dyn Ingress>),
                    )),
                    token,
                    ingress,
                    rest: None,
                }
            }
        });
        parts.ingress.set_state(IngressState::Connecting);
        all.insert(connection_id, Arc::clone(&parts));
        parts
    }

    fn hub(&self, token: &str, connection_id: &str) -> Arc<TelegramHub> {
        let mut hubs = self.hubs.lock().unwrap();
        // A connection whose token changed leaves the hub of the old token.
        hubs.retain(|known, (_, users)| {
            if known != token {
                users.remove(connection_id);
            }
            !users.is_empty() || known == token
        });
        if let Some((hub, users)) = hubs.get_mut(token) {
            users.insert(connection_id.to_string());
            return Arc::clone(hub);
        }
        let gateway = Arc::new(BotApiGateway::new(&self.origins.telegram_api, token));
        let ingress = Arc::new(LocalIngress::new(
            gateway.clone() as Arc<dyn TelegramGateway>,
            Arc::new(NoDiscord),
        ));
        ingress.set_state(IngressState::Connecting);
        let hub = Arc::new(TelegramHub {
            driver: crate::telegram::TelegramDriver::new(
                Some(ingress.clone() as Arc<dyn Ingress>),
                self.history.clone(),
            ),
            gateway,
            ingress,
            options: self.options.clone(),
            routes: Mutex::default(),
            expected: Mutex::default(),
            seen: Mutex::default(),
            runner: Mutex::default(),
        });
        hubs.insert(
            token.to_string(),
            (Arc::clone(&hub), HashSet::from([connection_id.to_string()])),
        );
        register_hub(&self.origins.telegram_api, token, &hub);
        hub
    }

    fn telegram_credentials(credentials: &HashMap<String, String>) -> HashMap<String, String> {
        let mut relay = credentials.clone();
        let bot_id = value(credentials, "botToken")
            .split(':')
            .next()
            .unwrap_or("")
            .to_string();
        relay.insert("botId".into(), bot_id);
        relay
    }
}

fn missing_token(platform: Platform) -> AdapterError {
    AdapterError::Connection(match platform {
        Platform::Whatsapp => ConnectionState::Error,
        _ => ConnectionState::SecretStorageUnavailable,
    })
}

impl MessagingDriver for DirectDriver {
    fn platform(&self) -> Platform {
        self.platform
    }

    fn required_credential(&self) -> &'static str {
        "botToken"
    }

    fn create_adapter(
        &self,
        credentials: &HashMap<String, String>,
        options: DriverOptions,
    ) -> Result<Arc<dyn MessagingAdapter>, AdapterError> {
        if value(credentials, "botToken").is_empty() {
            return Err(missing_token(self.platform));
        }
        match self.platform {
            Platform::Telegram => {
                let hub = self.hub(&value(credentials, "botToken"), &options.connection_id);
                hub.expect(
                    &value(credentials, "chatId"),
                    Arc::clone(&options.is_current),
                );
                hub.driver
                    .create_adapter(&Self::telegram_credentials(credentials), options)
            }
            Platform::Slack | Platform::Discord => {
                let parts = self.parts(credentials);
                parts.inner.create_adapter(credentials, options)
            }
            Platform::Whatsapp => Err(AdapterError::other("WhatsApp has no direct bot mode.")),
        }
    }

    fn create_transport(
        &self,
        credentials: &HashMap<String, String>,
        identity: &ConnectionIdentity,
    ) -> Result<Arc<dyn MessagingTransport>, AdapterError> {
        let token = value(credentials, "botToken");
        if token.is_empty() {
            return Err(missing_token(self.platform));
        }
        let (inner, runner) = match self.platform {
            Platform::Telegram => {
                let hub = self.hub(&token, &value(credentials, "connectionId"));
                let inner = hub
                    .driver
                    .create_transport(&Self::telegram_credentials(credentials), identity)?;
                let chat_id = value(credentials, "chatId");
                (inner, Runner::Telegram { hub, chat_id })
            }
            Platform::Slack => {
                let app_token = value(credentials, "appToken");
                if app_token.is_empty() {
                    return Err(missing_token(self.platform));
                }
                let parts = self.parts(credentials);
                let inner = parts.inner.create_transport(credentials, identity)?;
                (
                    inner,
                    Runner::Slack {
                        app_token,
                        ingress: parts.ingress.clone(),
                        options: SocketModeOptions {
                            api_origin: self.origins.slack_api.clone(),
                            retry_delay: self.options.retry_delay,
                            max_retry_delay: self.options.max_retry_delay,
                            ..SocketModeOptions::default()
                        },
                    },
                )
            }
            Platform::Discord => {
                let parts = self.parts(credentials);
                let inner = parts.inner.create_transport(credentials, identity)?;
                let rest = parts
                    .rest
                    .clone()
                    .expect("a Discord connection has a REST client");
                (
                    inner,
                    Runner::Discord {
                        token,
                        guild_id: identity.workspace_id.clone(),
                        rest,
                        ingress: parts.ingress.clone(),
                        options: GatewayOptions {
                            url: self.origins.discord_gateway.clone(),
                            retry_delay: self.options.retry_delay,
                            max_retry_delay: self.options.max_retry_delay,
                        },
                    },
                )
            }
            Platform::Whatsapp => {
                return Err(AdapterError::other("WhatsApp has no direct bot mode."));
            }
        };
        Ok(Arc::new(DirectTransport {
            inner,
            runner,
            state: Mutex::new(RunState::default()),
        }))
    }
}

/// The sink the platform transport reports to: maps the relay states to direct-mode states.
struct DirectSink {
    outer: Arc<dyn TransportSink>,
    /// After a refused token, nothing but a restart of the connection changes the state.
    refused: Mutex<bool>,
}

impl DirectSink {
    fn refuse(&self) {
        *self.refused.lock().unwrap() = true;
        self.outer.state(ConnectionState::InvalidToken, None);
    }
}

impl TransportSink for DirectSink {
    fn state(&self, state: ConnectionState, retry_at: Option<String>) {
        if *self.refused.lock().unwrap() {
            return;
        }
        let state = match state {
            ConnectionState::RelayUnavailable => ConnectionState::Reconnecting,
            ConnectionState::NotLinked => ConnectionState::Connected,
            other => other,
        };
        if state == ConnectionState::InvalidToken {
            *self.refused.lock().unwrap() = true;
        }
        self.outer.state(state, retry_at);
    }
    fn message(&self, message: InboundMessage) {
        self.outer.message(message);
    }
    fn take(&self, message: InboundMessage) -> BoxFuture<'static, bool> {
        self.outer.take(message)
    }
    fn action(&self, action: InboundAction) {
        self.outer.action(action);
    }
    fn place_created(&self, platform_channel_id: &str) {
        self.outer.place_created(platform_channel_id);
    }
    fn renamed(&self, workspace_name: &str) {
        self.outer.renamed(workspace_name);
    }
}

enum Runner {
    Slack {
        app_token: String,
        ingress: Arc<LocalIngress>,
        options: SocketModeOptions,
    },
    Discord {
        token: String,
        guild_id: String,
        rest: Arc<DiscordRest>,
        ingress: Arc<LocalIngress>,
        options: GatewayOptions,
    },
    Telegram {
        hub: Arc<TelegramHub>,
        chat_id: String,
    },
}

#[derive(Default)]
struct RunState {
    sink: Option<Arc<DirectSink>>,
    cancel: Option<CancellationToken>,
    tasks: Option<JoinSet<()>>,
}

/// The transport of a direct connection: the platform transport plus the client loop that feeds it.
pub struct DirectTransport {
    inner: Arc<dyn MessagingTransport>,
    runner: Runner,
    state: Mutex<RunState>,
}

impl DirectTransport {
    /// Starts the client loop of Slack or Discord in this transport's task set. Needs a tokio runtime.
    fn spawn_client(&self, run: &mut RunState) {
        let Some(sink) = run.sink.clone() else { return };
        let Ok(handle) = tokio::runtime::Handle::try_current() else {
            tracing::warn!("A direct messaging connection cannot start outside the runtime.");
            return;
        };
        let cancel = CancellationToken::new();
        run.cancel = Some(cancel.clone());
        let tasks = run.tasks.get_or_insert_with(JoinSet::new);
        let transport = Arc::clone(&self.inner);
        match &self.runner {
            Runner::Slack {
                app_token,
                ingress,
                options,
            } => {
                let report_to = Arc::clone(ingress);
                let client = SlackSocketMode::new(
                    app_token,
                    transport,
                    Arc::new(move |state| report_to.set_state(state)),
                    options.clone(),
                );
                tasks.spawn_on(
                    async move {
                        if client.run(cancel).await == ClientEnd::Refused {
                            sink.refuse();
                        }
                    },
                    &handle,
                );
            }
            Runner::Discord {
                token,
                guild_id,
                rest,
                ingress,
                options,
            } => {
                let report_to = Arc::clone(ingress);
                let client = DiscordGateway::new(
                    token,
                    guild_id,
                    Arc::clone(rest),
                    transport,
                    Arc::new(move |state| report_to.set_state(state)),
                    options.clone(),
                );
                tasks.spawn_on(
                    async move {
                        if client.run(cancel).await == ClientEnd::Refused {
                            sink.refuse();
                        }
                    },
                    &handle,
                );
            }
            Runner::Telegram { .. } => {}
        }
    }
}

#[async_trait]
impl MessagingTransport for DirectTransport {
    fn start(&self, sink: Arc<dyn TransportSink>) {
        let wrapped = Arc::new(DirectSink {
            outer: sink,
            refused: Mutex::new(false),
        });
        self.inner.start(wrapped.clone());
        let mut run = self.state.lock().unwrap();
        run.sink = Some(wrapped.clone());
        match &self.runner {
            Runner::Telegram { hub, chat_id } => {
                hub.attach(chat_id, Arc::clone(&self.inner), wrapped);
            }
            _ => {
                if run.cancel.is_none() {
                    self.spawn_client(&mut run);
                }
            }
        }
    }

    fn reconnect(&self) {
        let mut run = self.state.lock().unwrap();
        let Some(sink) = run.sink.clone() else { return };
        *sink.refused.lock().unwrap() = false;
        match &self.runner {
            Runner::Telegram { hub, .. } => hub.restart(),
            _ => {
                if let Some(cancel) = run.cancel.take() {
                    cancel.cancel();
                }
                self.spawn_client(&mut run);
            }
        }
    }

    async fn stop(&self) {
        let (cancel, tasks) = {
            let mut run = self.state.lock().unwrap();
            run.sink = None;
            (run.cancel.take(), run.tasks.take())
        };
        if let Runner::Telegram { hub, chat_id } = &self.runner {
            hub.detach(chat_id).await;
        }
        if let Some(cancel) = cancel {
            cancel.cancel();
        }
        if let Some(tasks) = tasks {
            join_all(tasks).await;
        }
        self.inner.stop().await;
    }

    async fn deliver(&self, delivery: IngressDelivery) -> IngressAnswer {
        self.inner.deliver(delivery).await
    }
}

/// Waits for the tasks with a time limit and aborts what is left.
async fn join_all(mut tasks: JoinSet<()>) {
    let drained = tokio::time::timeout(STOP_GRACE, async {
        while tasks.join_next().await.is_some() {}
    })
    .await;
    if drained.is_err() {
        tracing::warn!("A direct messaging client did not stop in time; it was aborted.");
        tasks.abort_all();
        while tasks.join_next().await.is_some() {}
    }
}

/// One Telegram bot. Telegram allows one `getUpdates` reader per bot, so all chats of a bot share one long poll
/// that routes each update to the transport of its chat.
pub struct TelegramHub {
    driver: crate::telegram::TelegramDriver,
    gateway: Arc<BotApiGateway>,
    ingress: Arc<LocalIngress>,
    options: DirectClientOptions,
    routes: Mutex<HashMap<String, Route>>,
    expected: Mutex<HashMap<String, IsCurrent>>,
    seen: Mutex<Vec<super::DirectPlace>>,
    runner: Mutex<HubRunner>,
}

#[derive(Default)]
struct HubRunner {
    cancel: Option<CancellationToken>,
    tasks: Option<JoinSet<()>>,
}

/// The transport the poller feeds: routes an update to its chat.
struct HubRouter {
    hub: Weak<TelegramHub>,
}

#[async_trait]
impl MessagingTransport for HubRouter {
    fn start(&self, _sink: Arc<dyn TransportSink>) {}
    async fn stop(&self) {}
    async fn deliver(&self, delivery: IngressDelivery) -> IngressAnswer {
        let Some(hub) = self.hub.upgrade() else {
            return IngressAnswer::status(503);
        };
        let IngressDelivery::Telegram { body, .. } = &delivery else {
            return IngressAnswer::status(400);
        };
        let Ok(update) = serde_json::from_slice::<Value>(body) else {
            return IngressAnswer::status(400);
        };
        let Some(place) = super::telegram_update_chat(&update).and_then(super::telegram_place)
        else {
            return IngressAnswer::OK;
        };
        let route = hub
            .routes
            .lock()
            .unwrap()
            .get(&place.id)
            .map(|(t, _)| Arc::clone(t));
        let starts = hub.starts(&place.id);
        {
            let mut seen = hub.seen.lock().unwrap();
            seen.retain(|known| known.id != place.id);
            seen.insert(0, place);
            seen.truncate(50);
        }
        match route {
            Some(transport) => transport.deliver(delivery).await,
            None if starts => IngressAnswer::status(503),
            None => IngressAnswer::OK,
        }
    }
}

impl TelegramHub {
    fn expect(&self, chat_id: &str, is_current: IsCurrent) {
        self.expected
            .lock()
            .unwrap()
            .insert(chat_id.to_string(), is_current);
    }

    fn starts(&self, chat_id: &str) -> bool {
        let expected = self.expected.lock().unwrap().get(chat_id).cloned();
        expected.is_some_and(|is_current| is_current())
    }

    /// Its long poll runs (a chat of it is attached).
    fn polls(&self) -> bool {
        self.runner.lock().unwrap().cancel.is_some()
    }

    fn sinks(&self) -> Vec<Arc<DirectSink>> {
        self.routes
            .lock()
            .unwrap()
            .values()
            .map(|(_, sink)| Arc::clone(sink))
            .collect()
    }

    fn attach(
        self: &Arc<Self>,
        chat_id: &str,
        transport: Arc<dyn MessagingTransport>,
        sink: Arc<DirectSink>,
    ) {
        self.routes
            .lock()
            .unwrap()
            .insert(chat_id.to_string(), (transport, sink));
        let mut runner = self.runner.lock().unwrap();
        if runner.cancel.is_none() {
            self.spawn_poll(&mut runner);
        }
    }

    async fn detach(&self, chat_id: &str) {
        let last = {
            let mut routes = self.routes.lock().unwrap();
            routes.remove(chat_id);
            routes.is_empty()
        };
        if !last {
            return;
        }
        let (cancel, tasks) = {
            let mut runner = self.runner.lock().unwrap();
            (runner.cancel.take(), runner.tasks.take())
        };
        if let Some(cancel) = cancel {
            cancel.cancel();
        }
        if let Some(tasks) = tasks {
            join_all(tasks).await;
        }
        self.ingress.set_state(IngressState::Connecting);
    }

    fn restart(self: &Arc<Self>) {
        let mut runner = self.runner.lock().unwrap();
        if let Some(cancel) = runner.cancel.take() {
            cancel.cancel();
        }
        if !self.routes.lock().unwrap().is_empty() {
            self.spawn_poll(&mut runner);
        }
    }

    fn spawn_poll(self: &Arc<Self>, runner: &mut HubRunner) {
        let Ok(handle) = tokio::runtime::Handle::try_current() else {
            tracing::warn!("A direct Telegram connection cannot start outside the runtime.");
            return;
        };
        let cancel = CancellationToken::new();
        runner.cancel = Some(cancel.clone());
        let weak = Arc::downgrade(self);
        let report_hub = Weak::clone(&weak);
        let poller = TelegramPoller::new(
            Arc::clone(&self.gateway),
            Arc::new(HubRouter { hub: weak.clone() }),
            PollOptions {
                long_poll_seconds: self.options.telegram_long_poll_seconds,
                retry_delay: self.options.retry_delay,
                max_retry_delay: self.options.max_retry_delay,
            },
        )
        .with_report(Arc::new(move |state| {
            let Some(hub) = report_hub.upgrade() else {
                return;
            };
            match state {
                PollState::Online => hub.ingress.set_state(IngressState::Online),
                PollState::Retrying => hub.ingress.set_state(IngressState::Unavailable),
                PollState::RateLimited(retry_at) => {
                    for sink in hub.sinks() {
                        sink.state(ConnectionState::RateLimited, Some(retry_at.clone()));
                    }
                }
                PollState::Conflict => {
                    for sink in hub.sinks() {
                        sink.state(ConnectionState::Error, None);
                    }
                }
            }
        }));
        runner.tasks.get_or_insert_with(JoinSet::new).spawn_on(
            async move {
                if poller.run(cancel).await == ClientEnd::Refused
                    && let Some(hub) = weak.upgrade()
                {
                    for sink in hub.sinks() {
                        sink.refuse();
                    }
                }
            },
            &handle,
        );
    }

    /// The chat ids that have a connection now.
    pub fn chats(&self) -> HashSet<String> {
        self.routes.lock().unwrap().keys().cloned().collect()
    }
}
