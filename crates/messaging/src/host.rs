//! The stateful `messaging:*` methods: direct-mode tokens and live connections, for the TypeScript messaging service.
//!
//! The TypeScript `MessagingService` keeps its logic (agents, threads, status posts, approvals). With
//! `CODEBOT_RUST_MESSAGING=1` its driver for a direct connection is a proxy (`src/main/rust-bridge/messaging.ts`):
//! the adapter calls become `messaging:conn.call`, and the transport's sink gets the `messaging:conn` events.
//!
//! - `messaging:direct.check` / `.probe` / `.save` / `.forget` / `.state`: token shapes, what the platform says about
//!   the tokens, and the tokens in the vault (the OS secret store in the app).
//! - `messaging:conn.open` gives a handle for a connection (the tokens come from the vault, never from TypeScript);
//!   `.identify`, `.call` (one adapter operation), `.start` (transport; events follow), `.reconnect`, `.stop`, `.close`.
//!
//! Events (name [`CONN_EVENT`]): `{handle, connectionId, type, ...}` with `type` one of `state` (`state`, `retryAt`),
//! `message` (`message`), `action` (`action`), `renamed` (`workspaceName`), `placeCreated` (`platformChannelId`),
//! `rateLimited` (`retryAt`).
//!
//! The service loop (`messaging:service.*`, [`crate::service::bridge`] has its ports and events): `.open`
//! (`{downloadsRoot, statusPath, importPath, relay}`; answers `{platforms, directPlatforms, relay}`), the lifecycle
//! and outbound methods, `.deliver` (`{connectionId, delivery}`: a relay delivery the app routed to a connection of the
//! loop) and `.reply` (the answer of a port call).
//!
//! With `relay: true` the loop also runs the relay connections of Slack, Discord and Telegram, on the Rust relay
//! ingress ([`crate::relay::RelayIngress`]; its account is the app's, over the bridge). That ingress is this host's
//! one socket to the relay: the app's ingress (`SignalIngress`) opens none then, and hands it its holds, among them
//! the webhook and GitHub ones, whose deliveries come back to the app's handlers (`ingressWebhook`, `ingressGithub`
//! and `ingressGithubOffline` ports of [`crate::service::bridge`]). The app's view of it: `.ingress`
//! (`{version, snapshot}`), `.ingressAcquire {platform}` or `{route: "webhooks" | "github", lostAt?}` (`{holdId,
//! version, snapshot}`: the state after the hold; `lostAt`: GitHub has been without its route since then),
//! `.ingressRelease {holdId}`, `.ingressReconnect` (`{version, snapshot}`), `.ingressTelegram {botId, method,
//! params}`, `.ingressTelegramDownload {fileToken, destination, maxBytes}`, `.ingressTelegramUpload {uploadToken,
//! path}` (the message id) and `.ingressDiscord {request, file?: {bytesBase64, mimeType}}`; and the
//! `messaging:service` events `{type: "ingress", change, version, snapshot}` (`change`: `state`, `ready`,
//! `discordRoutes`, `webhookReady` or `githubReady`; a lower `version` is older). When the relay ingress comes
//! online, the loop's queued deliveries wait their full time again.
//!
//! The core registers every name of [`METHODS`] and calls [`MessagingHost::call`]; it forwards the events of the
//! channel it gave to [`MessagingHost::new`] to the client that called last (like `os:launcher`).
use crate::direct::driver::{DirectClientOptions, DirectDriver};
use crate::direct::vault::TokenVault;
use crate::direct::{DirectError, DirectOrigins, DirectTokens, check_tokens, probe};
use crate::discord::DiscordDriver;
use crate::discord::api::{DiscordApiRequest, DiscordUploadFile};
use crate::dispatch::{INVALID_PARAMS, MessagingError};
use crate::history::{MessagingHistoryStore, matches_history_filter};
use crate::ingress::{Ingress, Release};
use crate::relay::protocol::decode_base64;
use crate::relay::{IngressChange, RelayAccount, RelayIngress};
use crate::service::bridge::{BridgeGithub, BridgePorts, SERVICE_EVENT, delivery_from_json};
use crate::service::drivers::DriverRegistry;
use crate::service::engine::{
    HistoryScope, MessagingService, OutboundSend, ServiceError, ServiceOptions,
};
use crate::service::ports::{ConnectionHooks, LoopStore};
use crate::slack::SlackDriver;
use crate::telegram::TelegramDriver;
use crate::telegram::gateway::TelegramCallResult;
use crate::types::{
    AdapterError, AnswerFile, ConnectionIdentity, ConnectionState, DriverOptions, HistoryFilter,
    InboundAction, InboundFile, InboundMessage, IngressState, MessageBody, MessageTarget,
    MessagingAdapter, MessagingDriver, MessagingTransport, Platform, RecentMessages,
    StatusReaction, TransportSink,
};
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use tokio::sync::mpsc;

pub const CONN_EVENT: &str = "messaging:conn";

/// A platform or adapter call failed. `data` has the platform error (see [`adapter_error_data`]).
pub const ADAPTER_FAILED: i64 = -32010;
/// A direct-mode token was refused, or the vault failed. `data.code` is a `DirectErrorCode`.
pub const DIRECT_FAILED: i64 = -32011;
/// The handle is unknown or closed.
pub const UNKNOWN_HANDLE: i64 = -32012;

pub const METHODS: &[&str] = &[
    "messaging:direct.check",
    "messaging:direct.probe",
    "messaging:direct.save",
    "messaging:direct.forget",
    "messaging:direct.state",
    "messaging:conn.open",
    "messaging:conn.identify",
    "messaging:conn.call",
    "messaging:conn.start",
    "messaging:conn.reconnect",
    "messaging:conn.stop",
    "messaging:conn.close",
    "messaging:service.open",
    "messaging:service.start",
    "messaging:service.stop",
    "messaging:service.connectionsStarted",
    "messaging:service.startConnection",
    "messaging:service.stopConnection",
    "messaging:service.restart",
    "messaging:service.reconnectAll",
    "messaging:service.live",
    "messaging:service.activity",
    "messaging:service.approval",
    "messaging:service.approvalResolved",
    "messaging:service.places",
    "messaging:service.history",
    "messaging:service.post",
    "messaging:service.send",
    "messaging:service.promptContext",
    "messaging:service.recentMessages",
    "messaging:service.adapter",
    "messaging:service.deliver",
    "messaging:service.reply",
    "messaging:service.ingress",
    "messaging:service.ingressAcquire",
    "messaging:service.ingressRelease",
    "messaging:service.ingressReconnect",
    "messaging:service.ingressTelegram",
    "messaging:service.ingressTelegramDownload",
    "messaging:service.ingressTelegramUpload",
    "messaging:service.ingressDiscord",
];

/// A call of the service loop failed: `data.kind` is `port` (the app did not answer a port call) or `failed`. An
/// adapter error of the loop is an [`ADAPTER_FAILED`] error with the same data as `messaging:conn.call`.
pub const SERVICE_FAILED: i64 = -32013;

/// The adapter operations `messaging:conn.call` takes (names of the TypeScript `MessagingAdapter`).
pub const ADAPTER_OPS: &[&str] = &[
    "post",
    "edit",
    "remove",
    "postPrivate",
    "react",
    "addEmoji",
    "postAnswer",
    "postEmbeds",
    "upload",
    "postFileWithText",
    "history",
    "recent",
    "download",
    "authorName",
    "placeName",
    "places",
    "roles",
    "joinPublicPlaces",
    "joinPlace",
];

#[derive(Debug, Clone, PartialEq)]
pub struct HostEvent {
    pub name: &'static str,
    pub payload: Value,
}

struct Conn {
    connection_id: String,
    platform: Platform,
    credentials: HashMap<String, String>,
    adapter: Arc<dyn MessagingAdapter>,
    transport: Option<Arc<dyn MessagingTransport>>,
    /// The adapter's `is_current`: true until the handle closes.
    current: Arc<AtomicBool>,
}

pub struct MessagingHost {
    events: mpsc::Sender<HostEvent>,
    vault: Arc<dyn TokenVault>,
    origins: DirectOrigins,
    drivers: HashMap<Platform, Arc<DirectDriver>>,
    conns: Mutex<HashMap<u64, Conn>>,
    next: AtomicU64,
    /// The drivers of the service loop: the direct drivers above, and the ones registered later (WhatsApp, and the
    /// relay drivers while the loop runs the relay ingress).
    registry: Arc<DriverRegistry>,
    /// The relay drivers this host registered, so it removes only its own.
    relay_drivers: Mutex<Vec<Arc<dyn MessagingDriver>>>,
    history: Option<Arc<dyn MessagingHistoryStore>>,
    service: tokio::sync::Mutex<Option<ServiceSlot>>,
}

/// The open service loop, its bridge ports and its relay ingress.
struct ServiceSlot {
    service: MessagingService,
    ports: Arc<BridgePorts>,
    relay: Option<Arc<RelaySlot>>,
}

/// What the service loop is opened with: where it keeps its files, and whether it runs the relay ingress.
#[derive(Debug, Clone, Default)]
pub struct ServiceSettings {
    pub downloads_root: std::path::PathBuf,
    pub status_path: Option<std::path::PathBuf>,
    pub import_path: Option<std::path::PathBuf>,
    /// The loop runs the relay connections of Slack, Discord and Telegram on the Rust relay ingress, which also carries
    /// the app's webhook and GitHub routes.
    pub relay: bool,
}

/// The relay ingress of the service loop, the holds the app took on it (its link flows, its webhooks and GitHub), and
/// the number of its newest `ingress` event.
struct RelaySlot {
    ingress: RelayIngress,
    holds: Mutex<HashMap<u64, Release>>,
    next_hold: AtomicU64,
    /// Taken while a snapshot is read and sent, so a higher number always has a newer snapshot.
    version: Arc<Mutex<u64>>,
    changes: Mutex<Option<Release>>,
}

impl RelaySlot {
    /// The ingress, with the app as its account and its deliveries going to the app's service, webhook handler and
    /// GitHub handler. When it comes online, the loop's queued deliveries wait their full time again.
    fn open(
        ports: &Arc<BridgePorts>,
        service: &MessagingService,
        events: mpsc::Sender<HostEvent>,
    ) -> Arc<Self> {
        let ingress = RelayIngress::new(Arc::clone(ports) as Arc<dyn RelayAccount>);
        let deliver = Arc::clone(ports);
        ingress.handle(Some(Arc::new(move |workspace_id, delivery, queued| {
            deliver.ingress_deliver(&workspace_id, &delivery, queued)
        })));
        let webhooks = Arc::clone(ports);
        ingress.handle_webhooks(Some(Arc::new(move |delivery| {
            webhooks.ingress_webhook(&delivery)
        })));
        ingress.handle_github(Some(Arc::new(BridgeGithub(Arc::clone(ports)))));
        let version: Arc<Mutex<u64>> = Arc::default();
        let numbered = Arc::clone(&version);
        let watched = ingress.downgrade();
        let loop_service = Arc::downgrade(&service.0);
        let changes = ingress.on_change(Arc::new(move |change: IngressChange| {
            let Some(ingress) = watched.upgrade() else {
                return;
            };
            let mut version = numbered
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            *version += 1;
            let snapshot = ingress.snapshot();
            if change == IngressChange::State
                && snapshot.state == IngressState::Online
                && let Some(service) = loop_service.upgrade()
            {
                MessagingService(service).ingress_online();
            }
            let payload = json!({
                "type": "ingress",
                "change": change,
                "version": *version,
                "snapshot": snapshot,
            });
            if events
                .try_send(HostEvent {
                    name: SERVICE_EVENT,
                    payload,
                })
                .is_err()
            {
                tracing::warn!("A relay ingress change could not be sent to the app.");
            }
        }));
        Arc::new(Self {
            ingress,
            holds: Mutex::default(),
            next_hold: AtomicU64::new(1),
            version,
            changes: Mutex::new(Some(changes)),
        })
    }

    fn current(&self) -> Value {
        let version = self
            .version
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        json!({ "version": *version, "snapshot": self.ingress.snapshot() })
    }

    /// Closes the socket for good. No event follows.
    fn dispose(&self) {
        self.changes
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take();
        self.ingress.dispose();
        let holds: Vec<Release> = self
            .holds
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .drain()
            .map(|(_, hold)| hold)
            .collect();
        drop(holds);
    }
}

/// `TelegramCallResult` of the contract: only the fields the relay sent.
fn telegram_result_json(result: &TelegramCallResult) -> Value {
    let mut fields = serde_json::Map::new();
    if let Some(id) = result.message_id {
        fields.insert("messageId".into(), json!(id));
    }
    if let Some(id) = &result.bot_id {
        fields.insert("botId".into(), json!(id));
    }
    if let Some(name) = &result.username {
        fields.insert("username".into(), json!(name));
    }
    if let Some(token) = &result.file_token {
        fields.insert("fileToken".into(), json!(token));
    }
    if let Some(size) = result.file_size {
        fields.insert("fileSize".into(), json!(size));
    }
    if let Some(token) = &result.upload_token {
        fields.insert("uploadToken".into(), json!(token));
    }
    Value::Object(fields)
}

fn invalid(text: impl Into<String>) -> MessagingError {
    MessagingError {
        code: INVALID_PARAMS,
        message: text.into(),
        data: None,
    }
}

fn direct_failed(error: DirectError) -> MessagingError {
    MessagingError {
        code: DIRECT_FAILED,
        message: error.message.clone(),
        data: Some(json!({ "code": error.code })),
    }
}

/// The JSON the TypeScript proxy turns back into its error classes (`TelegramCallError`, `DiscordApiError`,
/// `SlackApiError`, `MessagingConnectionError`, or a plain `Error` with the message).
pub fn adapter_error_data(error: &AdapterError) -> Value {
    match error {
        AdapterError::Telegram {
            error_code,
            description,
            retry_after,
        } => {
            json!({"kind": "telegram", "errorCode": error_code, "description": description, "retryAfter": retry_after})
        }
        AdapterError::Discord {
            op,
            code,
            retry_after_ms,
        } => json!({"kind": "discord", "op": op, "code": code, "retryAfterMs": retry_after_ms}),
        AdapterError::Slack { method, code } => {
            json!({"kind": "slack", "method": method, "code": code})
        }
        AdapterError::Connection(state) => json!({"kind": "connection", "state": state}),
        AdapterError::WhatsAppRefused { code } => json!({"kind": "whatsappRefused", "code": code}),
        AdapterError::WhatsAppPartlySent(cause) => {
            json!({"kind": "whatsappPartlySent", "cause": adapter_error_data(cause)})
        }
        AdapterError::Other(message) => json!({"kind": "other", "message": message}),
    }
}

fn adapter_failed(error: AdapterError) -> MessagingError {
    MessagingError {
        code: ADAPTER_FAILED,
        message: error.to_string(),
        data: Some(adapter_error_data(&error)),
    }
}

fn unknown_handle() -> MessagingError {
    MessagingError {
        code: UNKNOWN_HANDLE,
        message: "This messaging connection is closed.".into(),
        data: None,
    }
}

fn service_failed(error: ServiceError) -> MessagingError {
    match error {
        ServiceError::Adapter(error) => adapter_failed(error),
        ServiceError::Port(error) => MessagingError {
            code: SERVICE_FAILED,
            message: error.to_string(),
            data: Some(json!({ "kind": "port" })),
        },
        ServiceError::Failed(message) => MessagingError {
            code: SERVICE_FAILED,
            message,
            data: Some(json!({ "kind": "failed" })),
        },
    }
}

fn arg<T: DeserializeOwned>(params: &Value, name: &str) -> Result<T, MessagingError> {
    serde_json::from_value(params.get(name).cloned().unwrap_or(Value::Null))
        .map_err(|e| invalid(format!("Parameter {name}: {e}")))
}

fn opt_arg<T: DeserializeOwned>(params: &Value, name: &str) -> Result<Option<T>, MessagingError> {
    match params.get(name) {
        None | Some(Value::Null) => Ok(None),
        Some(_) => arg(params, name).map(Some),
    }
}

fn tokens_of(params: &Value) -> Result<DirectTokens, MessagingError> {
    Ok(DirectTokens {
        bot_token: arg(params, "botToken")?,
        app_token: opt_arg::<String>(params, "appToken")?.filter(|t| !t.is_empty()),
    })
}

/// Sends the transport's reports as `messaging:conn` events.
struct EventSink {
    events: mpsc::Sender<HostEvent>,
    handle: u64,
    connection_id: String,
}

impl EventSink {
    fn send(&self, kind: &str, mut fields: serde_json::Map<String, Value>) {
        fields.insert("handle".into(), json!(self.handle));
        fields.insert("connectionId".into(), json!(self.connection_id));
        fields.insert("type".into(), json!(kind));
        let event = HostEvent {
            name: CONN_EVENT,
            payload: Value::Object(fields),
        };
        // Bounded: a full queue drops the event rather than block a platform client. States repeat by design.
        if self.events.try_send(event).is_err() {
            tracing::warn!("A messaging event was dropped: the event queue is full or closed.");
        }
    }
}

fn fields(pairs: &[(&str, Value)]) -> serde_json::Map<String, Value> {
    pairs
        .iter()
        .map(|(k, v)| ((*k).to_string(), v.clone()))
        .collect()
}

impl TransportSink for EventSink {
    fn state(&self, state: ConnectionState, retry_at: Option<String>) {
        let mut map = fields(&[("state", json!(state))]);
        if let Some(at) = retry_at {
            map.insert("retryAt".into(), json!(at));
        }
        self.send("state", map);
    }
    fn message(&self, message: InboundMessage) {
        self.send("message", fields(&[("message", json!(message))]));
    }
    fn action(&self, action: InboundAction) {
        self.send("action", fields(&[("action", json!(action))]));
    }
    fn place_created(&self, platform_channel_id: &str) {
        self.send(
            "placeCreated",
            fields(&[("platformChannelId", json!(platform_channel_id))]),
        );
    }
    fn renamed(&self, workspace_name: &str) {
        self.send(
            "renamed",
            fields(&[("workspaceName", json!(workspace_name))]),
        );
    }
}

impl MessagingHost {
    /// The app host: production origins and retry settings.
    pub fn new(
        events: mpsc::Sender<HostEvent>,
        vault: Arc<dyn TokenVault>,
        history: Option<Arc<dyn MessagingHistoryStore>>,
    ) -> Self {
        Self::with_settings(
            events,
            vault,
            history,
            DirectOrigins::default(),
            DirectClientOptions::default(),
        )
    }

    /// Other origins and retry settings (tests use local mock servers and short delays).
    pub fn with_settings(
        events: mpsc::Sender<HostEvent>,
        vault: Arc<dyn TokenVault>,
        history: Option<Arc<dyn MessagingHistoryStore>>,
        origins: DirectOrigins,
        options: DirectClientOptions,
    ) -> Self {
        let drivers: HashMap<Platform, Arc<DirectDriver>> = [Platform::Slack, Platform::Discord, Platform::Telegram]
            .into_iter()
            .map(|platform| {
                (
                    platform,
                    Arc::new(DirectDriver::new(
                        platform,
                        origins.clone(),
                        options.clone(),
                        history.clone(),
                    )),
                )
            })
            .collect();
        let registry = Arc::new(DriverRegistry::new());
        for driver in drivers.values() {
            registry.register_direct(Arc::clone(driver) as Arc<dyn MessagingDriver>);
        }
        Self {
            events,
            vault,
            origins,
            drivers,
            conns: Mutex::default(),
            next: AtomicU64::new(1),
            registry,
            relay_drivers: Mutex::default(),
            history,
            service: tokio::sync::Mutex::new(None),
        }
    }

    /// Registers the driver of a platform's normal connections with the service loop: the WhatsApp driver of
    /// `codebot-whatsapp`, or a relay driver. Its `hooks` are the per-connection settings of that platform. The
    /// other platforms keep their drivers.
    pub fn register_driver(
        &self,
        driver: Arc<dyn MessagingDriver>,
        hooks: Option<Arc<dyn ConnectionHooks>>,
    ) {
        self.registry.register(driver, hooks);
    }

    /// The drivers of the service loop.
    pub fn drivers(&self) -> &Arc<DriverRegistry> {
        &self.registry
    }

    /// The platform origins of direct mode (the test mode's local mock, or the platforms').
    pub fn origins(&self) -> &DirectOrigins {
        &self.origins
    }

    /// The vault of the direct-mode tokens.
    pub fn vault(&self) -> Arc<dyn TokenVault> {
        Arc::clone(&self.vault)
    }

    /// `messaging:direct.probe` for a caller in this process (the app without TypeScript): what the platform says
    /// about the tokens; for Telegram also the chats this host's connections of the bot saw.
    pub async fn probe_direct(
        &self,
        platform: Platform,
        tokens: &DirectTokens,
        place: Option<&str>,
    ) -> Result<crate::direct::DirectProbe, DirectError> {
        let mut found = probe(platform, tokens, place, &self.origins).await?;
        if platform == Platform::Telegram
            && let Ok(driver) = self.driver(platform)
            && let Some(seen) = driver.telegram_seen_chats(&tokens.bot_token)
        {
            for place in seen {
                if !found.places.iter().any(|p| p.id == place.id) {
                    found.places.push(place);
                }
            }
        }
        Ok(found)
    }

    /// `messaging:direct.save` for a caller in this process.
    pub async fn save_direct(
        &self,
        connection_id: &str,
        platform: Platform,
        tokens: &DirectTokens,
    ) -> Result<(), DirectError> {
        check_tokens(platform, tokens)?;
        self.vault.set(connection_id, tokens).await
    }

    /// `messaging:direct.forget` for a caller in this process. True when a token was deleted.
    pub async fn forget_direct(&self, connection_id: &str) -> Result<bool, DirectError> {
        self.close_connection(connection_id).await;
        self.vault.delete(connection_id).await
    }

    /// The relay drivers of Slack, Discord and Telegram run on `ingress` (`None`: they leave the loop). For a service
    /// loop that the app opens in this process (`codebot-messaging-app`), not through `messaging:service.open`.
    pub fn use_relay(&self, ingress: Option<&RelayIngress>) {
        self.set_relay_drivers(ingress);
    }

    /// The Slack, Discord and Telegram relay drivers run on `ingress`; without it they leave the loop (the TypeScript
    /// service runs those connections then).
    fn set_relay_drivers(&self, ingress: Option<&RelayIngress>) {
        let mut registered = self
            .relay_drivers
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        for driver in registered.drain(..) {
            let platform = driver.platform();
            let current = self.registry.driver(platform, false);
            if current.is_some_and(|current| Arc::ptr_eq(&current.driver, &driver)) {
                self.registry.unregister(platform);
            }
        }
        let Some(ingress) = ingress else { return };
        let ingress: Arc<dyn Ingress> = Arc::new(ingress.clone());
        let drivers: [Arc<dyn MessagingDriver>; 3] = [
            Arc::new(SlackDriver::new(None, Some(Arc::clone(&ingress)))),
            Arc::new(DiscordDriver::new(Some(Arc::clone(&ingress)))),
            Arc::new(TelegramDriver::new(Some(ingress), self.history.clone())),
        ];
        for driver in drivers {
            registered.push(Arc::clone(&driver));
            self.registry.register(driver, None);
        }
    }

    /// Opens the service loop (a new one replaces and stops the old one). `store` `None` is the app's: the
    /// TypeScript side owns `codebot.db` and answers the store calls over the bridge (`messaging:service.open`).
    pub async fn open_service(
        &self,
        store: Option<Arc<dyn LoopStore>>,
        settings: ServiceSettings,
    ) -> MessagingService {
        let mut slot = self.service.lock().await;
        if let Some(old) = slot.take() {
            // The old loop's calls end at once (its answers would come to the new one), so its work stops quickly.
            old.ports.close();
            old.service.stop().await;
            if let Some(relay) = old.relay {
                relay.dispose();
            }
        }
        let ports = Arc::new(BridgePorts::new(self.events.clone()));
        let live_ports = Arc::clone(&ports);
        let store = store.unwrap_or_else(|| Arc::clone(&ports) as Arc<dyn LoopStore>);
        let service = MessagingService::new(ServiceOptions {
            store,
            ports: Arc::clone(&ports) as Arc<dyn crate::service::ports::ServicePorts>,
            drivers: Arc::clone(&self.registry),
            vault: Some(Arc::clone(&self.vault)),
            downloads_root: settings.downloads_root,
            inbox: settings
                .status_path
                .as_ref()
                .map(|path| path.with_file_name(crate::service::inbox::INBOX_FOLDER)),
            status_path: settings.status_path,
            import_path: settings.import_path,
            on_live: Box::new(move |update| live_ports.live(update)),
        });
        // Before the slot holds it, nothing starts a connection: the relay drivers are there for the first start.
        let relay = settings
            .relay
            .then(|| RelaySlot::open(&ports, &service, self.events.clone()));
        self.set_relay_drivers(relay.as_ref().map(|relay| &relay.ingress));
        *slot = Some(ServiceSlot {
            service: service.clone(),
            ports,
            relay,
        });
        service
    }

    #[allow(clippy::type_complexity)]
    async fn current_service(
        &self,
    ) -> Option<(MessagingService, Arc<BridgePorts>, Option<Arc<RelaySlot>>)> {
        self.service.lock().await.as_ref().map(|slot| {
            (
                slot.service.clone(),
                Arc::clone(&slot.ports),
                slot.relay.clone(),
            )
        })
    }

    async fn service_call(&self, method: &str, params: Value) -> Result<Value, MessagingError> {
        if method == "messaging:service.open" {
            let downloads_root: String = arg(&params, "downloadsRoot")?;
            let path = |name: &str| -> Result<Option<std::path::PathBuf>, MessagingError> {
                Ok(opt_arg::<String>(&params, name)?
                    .filter(|value| !value.is_empty())
                    .map(std::path::PathBuf::from))
            };
            let relay = opt_arg::<bool>(&params, "relay")?.unwrap_or(false);
            let settings = ServiceSettings {
                downloads_root: downloads_root.into(),
                status_path: path("statusPath")?,
                import_path: path("importPath")?,
                relay,
            };
            self.open_service(None, settings).await;
            let (normal, direct) = self.registry.platforms();
            return Ok(json!({ "platforms": normal, "directPlatforms": direct, "relay": relay }));
        }
        let (service, ports, relay) = self
            .current_service()
            .await
            .ok_or_else(|| invalid("The messaging service is not open."))?;
        let failed = service_failed;
        if method.starts_with("messaging:service.ingress") {
            let relay = relay.ok_or_else(|| invalid("The relay ingress is not open."))?;
            return ingress_call(&relay, method, &params).await;
        }
        match method {
            "messaging:service.reply" => {
                let call_id: u64 = arg(&params, "callId")?;
                let result = match params.get("error") {
                    Some(Value::String(error)) => Err(error.clone()),
                    Some(other) if !other.is_null() => Err(other.to_string()),
                    _ => Ok(params.get("value").cloned().unwrap_or(Value::Null)),
                };
                Ok(json!(ports.reply(call_id, result)))
            }
            "messaging:service.start" => {
                let ids: Vec<String> = arg(&params, "connectionIds")?;
                service.start(&ids).await;
                Ok(Value::Null)
            }
            "messaging:service.stop" => {
                service.stop().await;
                ports.fail_all();
                // The relay ingress closes for good; its methods answer "not open" until the next open.
                if let Some(relay) = relay {
                    let mut slot = self.service.lock().await;
                    if let Some(slot) = slot.as_mut()
                        && slot
                            .relay
                            .as_ref()
                            .is_some_and(|current| Arc::ptr_eq(current, &relay))
                    {
                        slot.relay = None;
                        relay.dispose();
                        self.set_relay_drivers(None);
                    }
                }
                Ok(Value::Null)
            }
            "messaging:service.connectionsStarted" => {
                service.connections_started();
                Ok(Value::Null)
            }
            // The lifecycle answers carry the state as a numbered live update: the `live` events of the same change
            // may reach the app before or after the answer, and the newest version wins.
            "messaging:service.startConnection" => {
                let record: crate::store::ConnectionRecord = arg(&params, "record")?;
                let id = record.connection_id.clone();
                service.start_connection(record).await.map_err(failed)?;
                Ok(json!(service.live_update(&id)))
            }
            "messaging:service.stopConnection" => {
                let id: String = arg(&params, "connectionId")?;
                service.stop_connection(&id).await;
                Ok(json!(service.live_update(&id)))
            }
            "messaging:service.restart" => {
                let id: String = arg(&params, "connectionId")?;
                service.restart(&id).await.map_err(failed)?;
                Ok(json!(service.live_update(&id)))
            }
            "messaging:service.reconnectAll" => {
                service.reconnect_all();
                Ok(Value::Null)
            }
            "messaging:service.live" => Ok(json!(service.snapshots())),
            "messaging:service.activity" => {
                service.activity(arg(&params, "activity")?);
                Ok(Value::Null)
            }
            "messaging:service.approval" => {
                service.approval(arg(&params, "approval")?, arg(&params, "executionThreadId")?);
                Ok(Value::Null)
            }
            "messaging:service.approvalResolved" => {
                service.approval_resolved(arg(&params, "requestId")?);
                Ok(Value::Null)
            }
            "messaging:service.places" => {
                let id: String = arg(&params, "connectionId")?;
                Ok(service.places(&id).await)
            }
            "messaging:service.history" => {
                let id: String = arg(&params, "connectionId")?;
                let place: String = arg(&params, "placeId")?;
                let limit: usize = arg(&params, "limit")?;
                let filter: HistoryFilter = opt_arg(&params, "filter")?.unwrap_or_default();
                Ok(service.history(&id, &place, limit, &filter).await)
            }
            "messaging:service.post" => {
                let id: String = arg(&params, "connectionId")?;
                let target: MessageTarget = arg(&params, "target")?;
                let markdown: String = arg(&params, "markdown")?;
                let files: Vec<AnswerFile> = opt_arg(&params, "files")?.unwrap_or_default();
                let embeds = opt_arg(&params, "embeds")?.unwrap_or_default();
                let outcome = service
                    .post(&id, &target, &markdown, &files, embeds)
                    .await
                    .map_err(failed)?;
                Ok(json!(outcome))
            }
            "messaging:service.send" => {
                let platform: Platform = arg(&params, "platform")?;
                let id: String = arg(&params, "connectionId")?;
                let send: OutboundSend = arg(&params, "send")?;
                service.send(platform, &id, send).await.map_err(failed)
            }
            "messaging:service.promptContext" => {
                let link: crate::store::Link = arg(&params, "link")?;
                let origin: crate::service::ports::Origin = arg(&params, "origin")?;
                service.prompt_context(&link, &origin).await.map_err(failed)
            }
            "messaging:service.recentMessages" => {
                let link: crate::store::Link = arg(&params, "link")?;
                let scope: HistoryScope = arg(&params, "scope")?;
                let limit: usize = arg(&params, "limit")?;
                let filter: HistoryFilter = opt_arg(&params, "filter")?.unwrap_or_default();
                service
                    .recent_messages(&link, scope, limit, &filter)
                    .await
                    .map_err(failed)
            }
            "messaging:service.adapter" => {
                let id: String = arg(&params, "connectionId")?;
                let op: String = arg(&params, "op")?;
                let args = params.get("args").cloned().unwrap_or(json!({}));
                service.adapter_call(&id, &op, &args).await
            }
            "messaging:service.deliver" => {
                let id: String = arg(&params, "connectionId")?;
                let delivery = params.get("delivery").unwrap_or(&Value::Null);
                let (delivery, queued) = delivery_from_json(delivery).map_err(invalid)?;
                Ok(json!(service.deliver(&id, delivery, queued).await))
            }
            other => Err(MessagingError {
                code: crate::dispatch::METHOD_NOT_FOUND,
                message: format!("Unknown method {other}"),
                data: None,
            }),
        }
    }

    fn driver(&self, platform: Platform) -> Result<&Arc<DirectDriver>, MessagingError> {
        self.drivers
            .get(&platform)
            .ok_or_else(|| invalid("WhatsApp has no direct bot mode."))
    }

    fn adapter(&self, handle: u64) -> Result<Arc<dyn MessagingAdapter>, MessagingError> {
        self.conns
            .lock()
            .unwrap()
            .get(&handle)
            .map(|conn| Arc::clone(&conn.adapter))
            .ok_or_else(unknown_handle)
    }

    pub async fn call(&self, method: &str, params: Value) -> Result<Value, MessagingError> {
        if method.starts_with("messaging:service.") {
            return self.service_call(method, params).await;
        }
        match method {
            "messaging:direct.check" => {
                let platform: Platform = arg(&params, "platform")?;
                check_tokens(platform, &tokens_of(&params)?).map_err(direct_failed)?;
                Ok(Value::Null)
            }
            "messaging:direct.probe" => {
                let platform: Platform = arg(&params, "platform")?;
                let tokens = tokens_of(&params)?;
                let place: Option<String> = opt_arg(&params, "place")?;
                let mut found = probe(platform, &tokens, place.as_deref(), &self.origins)
                    .await
                    .map_err(direct_failed)?;
                // The chats this host's connections of the bot saw, also when its poll does not run now (the
                // probe takes them while it runs, and then calls no getUpdates).
                if platform == Platform::Telegram
                    && let Some(seen) = self
                        .driver(platform)?
                        .telegram_seen_chats(&tokens.bot_token)
                {
                    for place in seen {
                        if !found.places.iter().any(|p| p.id == place.id) {
                            found.places.push(place);
                        }
                    }
                }
                Ok(json!(found))
            }
            "messaging:direct.save" => {
                let connection_id: String = arg(&params, "connectionId")?;
                let platform: Platform = arg(&params, "platform")?;
                let tokens = tokens_of(&params)?;
                check_tokens(platform, &tokens).map_err(direct_failed)?;
                self.vault
                    .set(&connection_id, &tokens)
                    .await
                    .map_err(direct_failed)?;
                Ok(Value::Null)
            }
            "messaging:direct.forget" => {
                let connection_id: String = arg(&params, "connectionId")?;
                self.close_connection(&connection_id).await;
                let deleted = self
                    .vault
                    .delete(&connection_id)
                    .await
                    .map_err(direct_failed)?;
                Ok(json!(deleted))
            }
            "messaging:direct.state" => {
                let ids: Vec<String> = arg(&params, "connectionIds")?;
                let mut states = serde_json::Map::new();
                for id in ids {
                    let state = self.vault.state(&id).await;
                    states.insert(id, json!(state));
                }
                Ok(Value::Object(states))
            }
            "messaging:conn.open" => self.open(&params).await,
            "messaging:conn.identify" => {
                let adapter = self.adapter(arg(&params, "handle")?)?;
                let identity = adapter.identify().await.map_err(adapter_failed)?;
                Ok(json!(identity))
            }
            "messaging:conn.call" => {
                let adapter = self.adapter(arg(&params, "handle")?)?;
                let op: String = arg(&params, "op")?;
                let args = params.get("args").cloned().unwrap_or(json!({}));
                adapter_call(adapter.as_ref(), &op, &args).await
            }
            "messaging:conn.start" => self.start(&params),
            "messaging:conn.reconnect" => {
                let handle: u64 = arg(&params, "handle")?;
                let transport = self
                    .conns
                    .lock()
                    .unwrap()
                    .get(&handle)
                    .ok_or_else(unknown_handle)?
                    .transport
                    .clone();
                if let Some(transport) = transport {
                    transport.reconnect();
                }
                Ok(Value::Null)
            }
            "messaging:conn.stop" => {
                let handle: u64 = arg(&params, "handle")?;
                let transport = self
                    .conns
                    .lock()
                    .unwrap()
                    .get_mut(&handle)
                    .and_then(|conn| conn.transport.take());
                if let Some(transport) = transport {
                    transport.stop().await;
                }
                Ok(Value::Null)
            }
            "messaging:conn.close" => {
                let handle: u64 = arg(&params, "handle")?;
                let conn = self.conns.lock().unwrap().remove(&handle);
                if let Some(conn) = conn {
                    self.end(conn).await;
                }
                Ok(Value::Null)
            }
            other => Err(MessagingError {
                code: crate::dispatch::METHOD_NOT_FOUND,
                message: format!("Unknown method {other}"),
                data: None,
            }),
        }
    }

    async fn end(&self, conn: Conn) {
        // The handle is closed: its adapter is not the connection's any more.
        conn.current.store(false, Ordering::Release);
        if let Some(transport) = conn.transport {
            transport.stop().await;
        }
        let still_used = self
            .conns
            .lock()
            .unwrap()
            .values()
            .any(|other| other.connection_id == conn.connection_id);
        if !still_used && let Ok(driver) = self.driver(conn.platform) {
            driver.forget(&conn.connection_id);
        }
    }

    async fn close_connection(&self, connection_id: &str) {
        let ended: Vec<Conn> = {
            let mut conns = self.conns.lock().unwrap();
            let handles: Vec<u64> = conns
                .iter()
                .filter(|(_, conn)| conn.connection_id == connection_id)
                .map(|(handle, _)| *handle)
                .collect();
            handles
                .into_iter()
                .filter_map(|handle| conns.remove(&handle))
                .collect()
        };
        for conn in ended {
            self.end(conn).await;
        }
    }

    async fn open(&self, params: &Value) -> Result<Value, MessagingError> {
        let connection_id: String = arg(params, "connectionId")?;
        let platform: Platform = arg(params, "platform")?;
        let driver = Arc::clone(self.driver(platform)?);
        let mut credentials: HashMap<String, String> =
            opt_arg(params, "credentials")?.unwrap_or_default();
        // Tokens come only from the vault.
        credentials.remove("botToken");
        credentials.remove("appToken");
        let tokens = self
            .vault
            .get(&connection_id)
            .await
            .map_err(direct_failed)?
            .ok_or_else(|| {
                direct_failed(DirectError::new(
                    crate::direct::DirectErrorCode::SecretStorageUnavailable,
                    "No token is saved for this connection.",
                ))
            })?;
        credentials.insert("connectionId".into(), connection_id.clone());
        credentials.insert("botToken".into(), tokens.bot_token);
        if let Some(app) = tokens.app_token {
            credentials.insert("appToken".into(), app);
        }
        // One live handle per connection: a new start replaces the old one (the TypeScript service does the same).
        self.close_connection(&connection_id).await;
        let handle = self.next.fetch_add(1, Ordering::Relaxed);
        let sink = EventSink {
            events: self.events.clone(),
            handle,
            connection_id: connection_id.clone(),
        };
        let rate_limited = Arc::new(move |retry_at: String| {
            sink.send("rateLimited", fields(&[("retryAt", json!(retry_at))]));
        });
        let current = Arc::new(AtomicBool::new(true));
        let is_current = {
            let current = Arc::clone(&current);
            Arc::new(move || current.load(Ordering::Acquire))
        };
        let adapter = driver
            .create_adapter(
                &credentials,
                DriverOptions {
                    connection_id: connection_id.clone(),
                    rate_limited,
                    is_current,
                },
            )
            .map_err(adapter_failed)?;
        let searches_history = adapter.searches_history();
        self.conns.lock().unwrap().insert(
            handle,
            Conn {
                connection_id,
                platform,
                credentials,
                adapter,
                transport: None,
                current,
            },
        );
        Ok(json!({ "handle": handle, "searchesHistory": searches_history }))
    }

    fn start(&self, params: &Value) -> Result<Value, MessagingError> {
        let handle: u64 = arg(params, "handle")?;
        let identity: ConnectionIdentity = arg(params, "identity")?;
        let mut conns = self.conns.lock().unwrap();
        let conn = conns.get_mut(&handle).ok_or_else(unknown_handle)?;
        if conn.transport.is_some() {
            return Ok(Value::Null);
        }
        let driver = self.driver(conn.platform)?;
        let transport = driver
            .create_transport(&conn.credentials, &identity)
            .map_err(adapter_failed)?;
        conn.transport = Some(Arc::clone(&transport));
        let sink = Arc::new(EventSink {
            events: self.events.clone(),
            handle,
            connection_id: conn.connection_id.clone(),
        });
        drop(conns);
        transport.start(sink);
        Ok(Value::Null)
    }

    /// Stops every connection (app exit). Each transport stop has its own time limit.
    pub async fn shutdown(&self) {
        let slot = self.service.lock().await.take();
        if let Some(slot) = slot {
            // The app quits: no port call gets an answer any more.
            slot.ports.close();
            slot.service.stop().await;
            if let Some(relay) = slot.relay {
                relay.dispose();
            }
        }
        let all: Vec<Conn> = self.conns.lock().unwrap().drain().map(|(_, c)| c).collect();
        for conn in all {
            self.end(conn).await;
        }
    }
}

/// The app's calls on the relay ingress of the loop (`messaging:service.ingress*`).
async fn ingress_call(
    relay: &RelaySlot,
    method: &str,
    params: &Value,
) -> Result<Value, MessagingError> {
    let ingress = &relay.ingress;
    match method {
        "messaging:service.ingress" => Ok(relay.current()),
        "messaging:service.ingressAcquire" => {
            let route: Option<String> = opt_arg(params, "route")?;
            let hold = match route.as_deref() {
                Some("webhooks") => ingress.acquire_webhooks(),
                Some("github") => {
                    // `lostAt`: GitHub has been without its route since then (a socket before this one lost it).
                    let lost_at: Option<u64> = opt_arg(params, "lostAt")?;
                    let hold = ingress.acquire_github();
                    if let Some(at) = lost_at {
                        ingress.github_lost_since(at);
                    }
                    hold
                }
                Some(other) => return Err(invalid(format!("Unknown relay route {other}"))),
                None => {
                    let platform: Platform = arg(params, "platform")?;
                    if platform == Platform::Whatsapp {
                        return Err(invalid("WhatsApp does not use the relay ingress."));
                    }
                    ingress.acquire(platform)
                }
            };
            let id = relay.next_hold.fetch_add(1, Ordering::Relaxed);
            relay
                .holds
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .insert(id, hold);
            // The state after the hold: a new route has closed the socket to open it again with its ticket.
            let mut answer = relay.current();
            answer["holdId"] = json!(id);
            Ok(answer)
        }
        "messaging:service.ingressRelease" => {
            let id: u64 = arg(params, "holdId")?;
            let hold = relay
                .holds
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .remove(&id);
            let released = hold.is_some();
            drop(hold);
            Ok(json!(released))
        }
        "messaging:service.ingressReconnect" => {
            ingress.reconnect();
            // The state after it: the socket closed to open again.
            Ok(relay.current())
        }
        "messaging:service.ingressTelegram" => {
            let bot_id: String = arg(params, "botId")?;
            let telegram_method: String = arg(params, "method")?;
            let call_params = params.get("params").cloned().unwrap_or(json!({}));
            let result = ingress
                .telegram()
                .call(&bot_id, &telegram_method, call_params)
                .await
                .map_err(adapter_failed)?;
            Ok(telegram_result_json(&result))
        }
        "messaging:service.ingressTelegramDownload" => {
            let file_token: String = arg(params, "fileToken")?;
            let destination: String = arg(params, "destination")?;
            let max_bytes: u64 = arg(params, "maxBytes")?;
            ingress
                .telegram()
                .download(&file_token, std::path::Path::new(&destination), max_bytes)
                .await
                .map_err(adapter_failed)?;
            Ok(Value::Null)
        }
        "messaging:service.ingressTelegramUpload" => {
            let upload_token: String = arg(params, "uploadToken")?;
            let path: String = arg(params, "path")?;
            let message_id = ingress
                .telegram()
                .upload(&upload_token, std::path::Path::new(&path))
                .await
                .map_err(adapter_failed)?;
            Ok(json!(message_id))
        }
        "messaging:service.ingressDiscord" => {
            let request: DiscordApiRequest = arg(params, "request")?;
            let file = match params.get("file") {
                None | Some(Value::Null) => None,
                Some(file) => Some(DiscordUploadFile {
                    bytes: decode_base64(
                        file.get("bytesBase64")
                            .and_then(Value::as_str)
                            .ok_or_else(|| invalid("Parameter file: no bytesBase64"))?,
                    ),
                    mime_type: file
                        .get("mimeType")
                        .and_then(Value::as_str)
                        .ok_or_else(|| invalid("Parameter file: no mimeType"))?
                        .to_string(),
                }),
            };
            ingress
                .discord()
                .call(request, file)
                .await
                .map_err(adapter_failed)
        }
        other => Err(MessagingError {
            code: crate::dispatch::METHOD_NOT_FOUND,
            message: format!("Unknown method {other}"),
            data: None,
        }),
    }
}

/// One adapter operation with TypeScript argument names.
pub async fn adapter_call(
    adapter: &dyn MessagingAdapter,
    op: &str,
    args: &Value,
) -> Result<Value, MessagingError> {
    let target = || arg::<MessageTarget>(args, "target");
    let text = |name: &str| arg::<String>(args, name);
    let out = |value: Value| Ok::<Value, MessagingError>(value);
    match op {
        "post" => {
            let body: MessageBody = arg(args, "body")?;
            out(json!(
                adapter
                    .post(&target()?, &body)
                    .await
                    .map_err(adapter_failed)?
            ))
        }
        "edit" => {
            let body: MessageBody = arg(args, "body")?;
            let id = adapter
                .edit(&target()?, &text("messageId")?, &body)
                .await
                .map_err(adapter_failed)?;
            out(json!(id))
        }
        "remove" => {
            adapter
                .remove(&target()?, &text("messageId")?)
                .await
                .map_err(adapter_failed)?;
            out(Value::Null)
        }
        "postPrivate" => {
            let handle: Option<String> = opt_arg(args, "replyHandle")?;
            adapter
                .post_private(
                    &target()?,
                    &text("userId")?,
                    &text("text")?,
                    handle.as_deref(),
                )
                .await
                .map_err(adapter_failed)?;
            out(Value::Null)
        }
        "react" => {
            let reaction: StatusReaction = arg(args, "reaction")?;
            let on: bool = arg(args, "on")?;
            adapter
                .react(&target()?, &text("messageId")?, reaction, on)
                .await
                .map_err(adapter_failed)?;
            out(Value::Null)
        }
        "addEmoji" => {
            adapter
                .add_emoji(&target()?, &text("messageId")?, &text("emoji")?)
                .await
                .map_err(adapter_failed)?;
            out(Value::Null)
        }
        "postAnswer" => {
            let replace: Option<String> = opt_arg(args, "replaceMessageId")?;
            let id = adapter
                .post_answer(&target()?, &text("markdown")?, replace.as_deref())
                .await
                .map_err(adapter_failed)?;
            out(json!(id))
        }
        "postEmbeds" => {
            let embeds: Vec<crate::discord::api::DiscordEmbed> = arg(args, "embeds")?;
            let id = adapter
                .post_embeds(&target()?, &text("markdown")?, &embeds)
                .await
                .map_err(adapter_failed)?;
            out(json!(id))
        }
        "upload" => {
            let files: Vec<AnswerFile> = arg(args, "files")?;
            let uploaded = adapter
                .upload(&target()?, &files)
                .await
                .map_err(adapter_failed)?;
            out(json!({"skipped": uploaded.skipped, "firstId": uploaded.first_id}))
        }
        "postFileWithText" => {
            let file: AnswerFile = arg(args, "file")?;
            let id = adapter
                .post_file_with_text(&target()?, &text("markdown")?, &file)
                .await
                .map_err(adapter_failed)?;
            out(json!(id))
        }
        "history" => {
            let after: Option<String> = opt_arg(args, "afterId")?;
            let entries = adapter
                .history(
                    &text("platformChannelId")?,
                    &text("threadKey")?,
                    after.as_deref(),
                    &text("beforeId")?,
                )
                .await
                .map_err(adapter_failed)?;
            out(json!(entries))
        }
        "recent" => {
            let thread: Option<String> = opt_arg(args, "threadKey")?;
            let limit: usize = arg(args, "limit")?;
            let filter: HistoryFilter = opt_arg(args, "filter")?.unwrap_or_default();
            let recent = filtered_recent(
                adapter,
                &text("platformChannelId")?,
                thread.as_deref(),
                limit,
                &filter,
            )
            .await
            .map_err(adapter_failed)?;
            out(json!(recent))
        }
        "download" => {
            let file: InboundFile = arg(args, "file")?;
            let destination: String = arg(args, "destination")?;
            let max: u64 = arg(args, "maxBytes")?;
            adapter
                .download(&file, std::path::Path::new(&destination), max)
                .await
                .map_err(adapter_failed)?;
            out(Value::Null)
        }
        "authorName" => out(json!(
            adapter
                .author_name(&text("userId")?)
                .await
                .map_err(adapter_failed)?
        )),
        "placeName" => out(json!(
            adapter
                .place_name(&text("platformChannelId")?)
                .await
                .map_err(adapter_failed)?
        )),
        "places" => out(json!(adapter.places().await.map_err(adapter_failed)?)),
        "roles" => out(json!(adapter.roles().await.map_err(adapter_failed)?)),
        "joinPublicPlaces" => {
            adapter.join_public_places().await.map_err(adapter_failed)?;
            out(Value::Null)
        }
        "joinPlace" => {
            adapter
                .join_place(&text("platformChannelId")?)
                .await
                .map_err(adapter_failed)?;
            out(Value::Null)
        }
        other => Err(invalid(format!("Unknown adapter operation {other}"))),
    }
}

/// `filteredRecent` of messaging-service.ts: an adapter that cannot search gets the newest messages, and the filter
/// runs here over them, with a note that says so.
pub async fn filtered_recent(
    adapter: &dyn MessagingAdapter,
    platform_channel_id: &str,
    thread_key: Option<&str>,
    limit: usize,
    filter: &HistoryFilter,
) -> Result<RecentMessages, AdapterError> {
    let empty = |v: &Option<String>| v.as_deref().is_none_or(str::is_empty);
    if adapter.searches_history() || (empty(&filter.query) && empty(&filter.before)) {
        return adapter
            .recent(platform_channel_id, thread_key, limit, filter)
            .await;
    }
    let recent = adapter
        .recent(
            platform_channel_id,
            thread_key,
            limit,
            &HistoryFilter::default(),
        )
        .await?;
    let note = [
        recent.note.clone().filter(|n| !n.is_empty()),
        Some(format!(
            "query and before searched only the newest {limit} messages."
        )),
    ]
    .into_iter()
    .flatten()
    .collect::<Vec<_>>()
    .join(" ");
    Ok(RecentMessages {
        messages: recent
            .messages
            .into_iter()
            .filter(|entry| matches_history_filter(entry, filter))
            .collect(),
        note: Some(note),
    })
}
