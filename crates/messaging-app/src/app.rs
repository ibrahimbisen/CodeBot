//! `MessagingService` of src/backend/messaging/messaging-service.ts for the app without TypeScript: the app part of
//! the service (overviews, connect and disconnect, installs, Discord access, the Telegram link, orchestrators, direct
//! mode) over the Rust service loop of `codebot-messaging`, which runs every connection (the TypeScript service with
//! its Rust loop open: every platform has a Rust driver, so `#runsInLoop` holds for all of them).
//!
//! What the loop calls back (`ServicePorts`) is in `ports.rs`; the relay account of the one relay socket is in
//! `relay.rs`; the other owners' services are in `bindings.rs`.
use codebot_app_services::{AppServices, Subscription};
use codebot_messaging::ingress::{Ingress, Release};
use codebot_db::endpoints::MainDb;
use codebot_messaging::db_store::{DbHistoryStore, DbMessagingStore, SharedDb};
use codebot_messaging::history::MessagingHistoryStore;
use codebot_messaging::host::MessagingHost;
use codebot_messaging::relay::ingress::RelayIngress;
use codebot_messaging::service::engine::{MessagingService, ServiceOptions};
use codebot_messaging::service::ports::{Activity, Approval, LoopStore, PortResult};
use codebot_messaging::service::inbox::INBOX_FOLDER;
use codebot_messaging::service::status_posts::StatusPosts;
use codebot_messaging::store::{AllowedRole, ConnectionChanges, ConnectionRecord, Link, MessagingStore, Ping, PingInput};
use codebot_messaging::types::{ConnectionState, IngressAnswer, IngressState, Platform};
use codebot_runtime::redaction::Redactor;
use codebot_whatsapp::app::number::WHATSAPP_HISTORY_KEEP_MS;
use serde_json::{Value, json};
use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, PoisonError, RwLock, Weak};
use tokio_util::sync::CancellationToken;

use crate::bindings::Bindings;
use crate::connect::{PendingInstalls, RelayedInstalls};
use crate::credentials::{CREDENTIAL_FILE, CredentialState, CredentialStore, SecretSink, SharedCipher};
use crate::direct::{DirectPort, HostDirect};
use crate::error::{AppError, AppResult};
use crate::flows::store_error;
use crate::github::GitHubRelay;
use crate::grant::{DISCORD_GUILD, SLACK_WORKSPACE};
use crate::ports::AppPorts;
use crate::relay::AppRelayAccount;
use crate::texts;
use crate::whatsapp::WhatsAppPart;

/// The status posts file of the loop (`LOOP_STATUS_FILE`).
pub const LOOP_STATUS_FILE: &str = "codebot-messaging-loop-status-v1.json";
/// The status posts file of the TypeScript service: the loop takes over its posts at the first start.
pub const SERVICE_STATUS_FILE: &str = "codebot-messaging-status-v1.json";
/// `messaging-downloads` in the app data folder.
pub const DOWNLOADS_FOLDER: &str = "messaging-downloads";
/// `HISTORY_PRUNE_INTERVAL`.
const HISTORY_PRUNE_INTERVAL: std::time::Duration = std::time::Duration::from_secs(60 * 60);
const START_RETRY: std::time::Duration = std::time::Duration::from_secs(15);
/// The credentials of a direct connection hold no secret: `{ mode: "direct", connectionId, ... }`.
pub(crate) const DIRECT_MODE: &str = "direct";
/// What the app gives the messaging service.
pub struct MessagingAppConfig {
    /// The app data folder (Electron's `userData`).
    pub user_data: PathBuf,
    pub services: AppServices,
    /// `codebot.db` of the core (the messaging tables and the history).
    pub db: Arc<MainDb>,
    /// The core's messaging host: direct mode (its token vault, the platform origins) and the drivers of the loop.
    pub host: Arc<MessagingHost>,
    /// The core's WhatsApp host; `None`: no WhatsApp (its channels answer `error.messaging.whatsappUnsupported`).
    pub whatsapp: Option<Arc<codebot_whatsapp::host::WhatsAppHost>>,
    /// The app's secret cipher (`safeStorageCipher("error.app.secretStorageUnavailable")`).
    pub cipher: SharedCipher,
}

/// The running part of the service.
#[derive(Default)]
struct Run {
    started: bool,
    stop: Option<CancellationToken>,
    subscriptions: Vec<Subscription>,
    releases: Vec<Release>,
}

/// The messaging service of the app.
pub struct MessagingApp {
    pub(crate) me: Weak<MessagingApp>,
    pub(crate) user_data: PathBuf,
    pub(crate) bindings: Arc<Bindings>,
    pub(crate) store: Arc<dyn MessagingStore>,
    pub(crate) history: Arc<dyn MessagingHistoryStore>,
    pub(crate) credentials: Arc<CredentialStore>,
    pub(crate) host: Arc<MessagingHost>,
    pub(crate) engine: MessagingService,
    pub(crate) relay: RelayIngress,
    pub(crate) github: Arc<GitHubRelay>,
    pub(crate) slack_installs: PendingInstalls,
    pub(crate) discord_installs: PendingInstalls,
    pub(crate) relayed: RelayedInstalls,
    pub(crate) telegram_lease: Mutex<Option<crate::telegram::LinkLease>>,
    pub(crate) whatsapp: Option<Arc<WhatsAppPart>>,
    /// `options.direct`: direct mode (the core's messaging host; tests put in their own).
    direct: RwLock<Arc<dyn DirectPort>>,
    /// `options.ingress` as the Telegram link and `#reconnectIngress` use it: the relay socket (tests put in their
    /// own).
    ingress: RwLock<Arc<dyn Ingress>>,
    run: Mutex<Run>,
}

impl MessagingApp {
    /// The service over the app's database and the core's hosts. Nothing runs until [`MessagingApp::start`].
    pub fn new(config: MessagingAppConfig) -> Arc<Self> {
        let db = SharedDb::over_main(Arc::clone(&config.db));
        let store: Arc<dyn MessagingStore> = Arc::new(DbMessagingStore::new(db.clone()));
        let history: Arc<dyn MessagingHistoryStore> = Arc::new(DbHistoryStore::new(db));
        Self::with_stores(config, store, history)
    }

    /// The service over other stores (tests: the memory stores).
    pub fn with_stores(
        config: MessagingAppConfig,
        store: Arc<dyn MessagingStore>,
        history: Arc<dyn MessagingHistoryStore>,
    ) -> Arc<Self> {
        let MessagingAppConfig { user_data, services, db: _, host, whatsapp, cipher } = config;
        let redactor = Arc::new(RwLock::new(Redactor::new()));
        let secrets: SecretSink = {
            let redactor = Arc::clone(&redactor);
            Arc::new(move |value: &str| {
                redactor.write().unwrap_or_else(PoisonError::into_inner).register_secret_value(value, false);
                // `registerSecretValue` of `@codebot/logging` is process-wide (`messaging-credential-store.ts:25`,
                // `ingress-queue-key.ts:27`): the logs and the browser text redact these too (RP-017).
                codebot_runtime::redaction::register_secret_value(value, false);
            })
        };
        let credentials = Arc::new(CredentialStore::new(
            user_data.join(CREDENTIAL_FILE),
            Arc::clone(&cipher),
            Some(Arc::clone(&secrets)),
        ));
        if let Some(error) = credentials.load() {
            tracing::warn!("CodeBot could not read the messaging token file ({error}). It was left unchanged.");
        }
        let bindings = Arc::new(Bindings::new(services));
        let github_slot = Arc::new(std::sync::OnceLock::new());
        let account = AppRelayAccount::new(
            Arc::clone(&bindings),
            user_data.clone(),
            Arc::clone(&cipher),
            Some(secrets),
            Arc::clone(&github_slot),
        );
        let relay = RelayIngress::new(Arc::new(account));
        let github = Arc::new(GitHubRelay::new(relay.clone(), Arc::clone(&bindings)));
        let _ = github_slot.set(Arc::downgrade(&github));
        host.use_relay(Some(&relay));
        let ingress: Arc<dyn Ingress> = Arc::new(relay.clone());
        Arc::new_cyclic(|me: &Weak<MessagingApp>| {
            let ports = Arc::new(AppPorts::new(Arc::clone(&bindings), Arc::clone(&credentials), Arc::clone(&redactor)));
            let engine = MessagingService::new(ServiceOptions {
                store: Arc::new(LoopOver(Arc::clone(&store))) as Arc<dyn LoopStore>,
                ports,
                drivers: Arc::clone(host.drivers()),
                vault: Some(host.vault()),
                downloads_root: user_data.join(DOWNLOADS_FOLDER),
                inbox: Some(user_data.join(INBOX_FOLDER)),
                status_path: Some(user_data.join(LOOP_STATUS_FILE)),
                import_path: Some(user_data.join(SERVICE_STATUS_FILE)),
                on_live: Box::new(|_| {}),
            });
            let whatsapp = whatsapp.and_then(|whatsapp_host| {
                match WhatsAppPart::new(
                    me.clone(),
                    whatsapp_host,
                    user_data.join("whatsapp"),
                    Arc::clone(&store),
                    Arc::clone(&history),
                    host.drivers(),
                ) {
                    Ok(part) => Some(part),
                    Err(error) => {
                        tracing::warn!(%error, "WhatsApp could not start; its channels answer that it is not supported.");
                        None
                    }
                }
            });
            Self {
                me: me.clone(),
                user_data,
                bindings,
                store,
                history,
                credentials,
                engine,
                relay,
                github,
                slack_installs: PendingInstalls::new(SLACK_WORKSPACE),
                discord_installs: PendingInstalls::new(DISCORD_GUILD),
                relayed: RelayedInstalls::default(),
                telegram_lease: Mutex::default(),
                whatsapp,
                direct: RwLock::new(Arc::new(HostDirect(Arc::clone(&host))) as Arc<dyn DirectPort>),
                ingress: RwLock::new(ingress),
                host,
                run: Mutex::default(),
            }
        })
    }

    // The parts, for the WhatsApp channels (`whatsapp/`).

    pub(crate) fn store(&self) -> &Arc<dyn MessagingStore> {
        &self.store
    }

    /// The direct-mode port.
    pub(crate) fn direct(&self) -> Arc<dyn DirectPort> {
        Arc::clone(&self.direct.read().unwrap_or_else(PoisonError::into_inner))
    }

    /// Tests: another direct-mode port (the recorder's fake one).
    #[cfg(test)]
    pub(crate) fn set_direct(&self, port: Arc<dyn DirectPort>) {
        *self.direct.write().unwrap_or_else(PoisonError::into_inner) = port;
    }

    /// The ingress of the Telegram link and of `#reconnectIngress`.
    pub(crate) fn ingress(&self) -> Arc<dyn Ingress> {
        Arc::clone(&self.ingress.read().unwrap_or_else(PoisonError::into_inner))
    }

    /// Tests: another ingress (the recorder's fake one).
    #[cfg(test)]
    pub(crate) fn set_ingress(&self, ingress: Arc<dyn Ingress>) {
        *self.ingress.write().unwrap_or_else(PoisonError::into_inner) = ingress;
    }

    pub(crate) fn history(&self) -> &Arc<dyn MessagingHistoryStore> {
        &self.history
    }

    pub(crate) fn credentials(&self) -> &CredentialStore {
        &self.credentials
    }

    /// The service loop of every connection. The agent service's messaging threads read and post through it
    /// (`setContextSource`, `setHistorySource` and `setOutbound` of the TypeScript service): `places`, `history`,
    /// `post`, `send`, `prompt_context` and `recent_messages`.
    pub fn engine(&self) -> &MessagingService {
        &self.engine
    }

    pub fn connection(&self, connection_id: &str) -> Option<ConnectionRecord> {
        self.store.connection(connection_id)
    }

    /// `keysUnreadable` of the outbound source: the connection's tokens cannot be read.
    pub fn keys_unreadable(&self, connection_id: &str) -> bool {
        self.store
            .connection(connection_id)
            .is_some_and(|record| self.summary(&record)["state"] == "secret_storage_unavailable")
    }

    /// `setOwnerPostSource`: on the owner's own WhatsApp number, a post to another chat than the own one.
    pub fn posts_as_owner(&self, connection_id: &str, platform_channel_id: &str) -> bool {
        self.whatsapp.as_ref().is_some_and(|whatsapp| whatsapp.posts_as_owner(connection_id, platform_channel_id))
    }

    /// The bindings, for the test doubles of the unit tests.
    #[cfg(test)]
    pub(crate) fn bindings(&self) -> &Bindings {
        &self.bindings
    }

    /// The shared services (the remote servers of the `host-*` channels).
    pub fn services(&self) -> &AppServices {
        self.bindings.services()
    }

    pub(crate) fn whatsapp(&self) -> Option<&Arc<WhatsAppPart>> {
        self.whatsapp.as_ref()
    }

    /// The GitHub part of the relay socket (`githubRelay`): the workflows give it their repositories
    /// (`set_repositories`), the GitHub token (`set_token`) and their handler (`handle`).
    pub fn github_relay(&self) -> &Arc<GitHubRelay> {
        &self.github
    }

    /// The one relay socket of this host: the webhook relay (`webhook-relay.ts`) and the GitHub relay
    /// (`github-relay.ts`) hold it and take their deliveries from it (`acquire_webhooks`, `handle_webhooks`,
    /// `acquire_github`, `handle_github`).
    pub fn relay_ingress(&self) -> &RelayIngress {
        &self.relay
    }

    fn run(&self) -> std::sync::MutexGuard<'_, Run> {
        self.run.lock().unwrap_or_else(PoisonError::into_inner)
    }

    // Start and stop.

    /// `start`: the history pruning, the status posts, the agent events, the relay deliveries, and every enabled
    /// connection. A second call does nothing.
    pub async fn start(&self) {
        let stop = {
            let mut run = self.run();
            if run.started {
                return;
            }
            run.started = true;
            let stop = CancellationToken::new();
            run.stop = Some(stop.clone());
            stop
        };
        self.spawn_history_pruning(stop.clone());
        match self.store.try_connections() {
            Ok(records) => self.start_connections(records).await,
            Err(error) => {
                tracing::warn!(%error, "The messaging connections could not be read; CodeBot tries again.");
                self.start_later(stop);
            }
        }
    }

    fn start_later(&self, stop: CancellationToken) {
        let me = self.me.clone();
        tokio::spawn(async move {
            loop {
                tokio::select! {
                    () = stop.cancelled() => return,
                    () = tokio::time::sleep(START_RETRY) => {}
                }
                let Some(app) = me.upgrade() else { return };
                let Ok(records) = app.store.try_connections() else { continue };
                if app.run().started && !stop.is_cancelled() {
                    app.start_connections(records).await;
                }
                return;
            }
        });
    }

    async fn start_connections(&self, records: Vec<ConnectionRecord>) {
        let ids: Vec<String> = records.iter().map(|record| record.connection_id.clone()).collect();
        self.engine.start(&ids).await;
        self.drop_imported_status_posts(&ids).await;
        self.subscribe();
        self.handle_relay(true);
        match self.store.try_connection_ids() {
            Ok(kept) => {
                if let Err(error) = self.credentials.retain(&kept).await {
                    tracing::warn!(%error, "The messaging token file could not be cleaned up.");
                }
            }
            Err(error) => tracing::warn!(%error, "The messaging token file was not cleaned up."),
        }
        let starts = records.into_iter().filter(|record| record.enabled).map(|record| self.start_connection(record));
        futures_util::future::join_all(starts).await;
        self.engine.connections_started();
    }

    /// The loop took over the posts of its connections from the TypeScript service's file: they leave that file, so
    /// the next start does not hand them over again (`if (this.#loop && others) yield* this.#status.save()`).
    async fn drop_imported_status_posts(&self, loop_ids: &[String]) {
        let path = self.user_data.join(SERVICE_STATUS_FILE);
        let loop_ids: HashSet<String> = loop_ids.iter().cloned().collect();
        let Ok(all) = self.store.try_connection_ids() else { return };
        let done = tokio::task::spawn_blocking(move || {
            if !path.exists() {
                return;
            }
            let mut taken = StatusPosts::new(Some(path.clone()));
            taken.load(&loop_ids);
            if taken.posts.is_empty() && taken.stops.is_empty() {
                return;
            }
            let own: HashSet<String> = all.difference(&loop_ids).cloned().collect();
            let mut kept = StatusPosts::new(Some(path));
            kept.load(&own);
            kept.save();
        })
        .await;
        if done.is_err() {
            tracing::warn!("The status posts of messaging conversations could not be saved.");
        }
    }

    /// `#pruneHistory`, at the start and every hour.
    fn spawn_history_pruning(&self, stop: CancellationToken) {
        let me = self.me.clone();
        tokio::spawn(async move {
            loop {
                let Some(app) = me.upgrade() else { return };
                app.prune_history().await;
                drop(app);
                tokio::select! {
                    () = stop.cancelled() => return,
                    () = tokio::time::sleep(HISTORY_PRUNE_INTERVAL) => {}
                }
            }
        });
    }

    pub(crate) async fn prune_history(&self) {
        let cutoff = codebot_messaging::js::now_ms() - WHATSAPP_HISTORY_KEEP_MS;
        let history = Arc::clone(&self.history);
        let before = codebot_messaging::js::iso_from_ms(cutoff);
        let deleted = tokio::task::spawn_blocking(move || history.prune(&before)).await;
        let Ok(deleted) = deleted else {
            tracing::warn!("A messaging action failed.");
            return;
        };
        if let Some(whatsapp) = &self.whatsapp {
            let has_whatsapp = self.store.connections().iter().any(|record| record.platform == Platform::Whatsapp);
            whatsapp.prune(cutoff, &deleted, has_whatsapp);
        }
    }

    /// The agent events the loop answers: approvals and their answers (`agents.onEvent`), and the activity of the
    /// messaging threads (`threads.onActivity`).
    fn subscribe(&self) {
        let events = Arc::clone(self.bindings.services().agent_events());
        let me = self.me.clone();
        let subscription = events.subscribe(move |name, args| {
            let Some(app) = me.upgrade() else { return };
            let event = args.get(0).cloned().unwrap_or(Value::Null);
            match name {
                "messaging-activity" => match serde_json::from_value::<Activity>(event) {
                    Ok(activity) => app.engine.activity(activity),
                    Err(error) => tracing::warn!(%error, "A messaging activity could not be read."),
                },
                "event" => app.agent_event(event),
                _ => {}
            }
        });
        self.run().subscriptions.push(subscription);
    }

    /// `#agentEvent`: an approval goes to the loop with its execution thread; an answered approval ends the loop's
    /// post of it.
    fn agent_event(&self, event: Value) {
        match event.get("type").and_then(Value::as_str) {
            Some("approval") => {
                let Some(raw) = event.get("approval").cloned() else { return };
                let thread_id = raw.get("threadId").and_then(Value::as_str).unwrap_or_default().to_owned();
                let Ok(mut approval) = serde_json::from_value::<Approval>(raw) else {
                    tracing::warn!("An approval of an agent could not be read.");
                    return;
                };
                let me = self.me.clone();
                tokio::spawn(async move {
                    let Some(app) = me.upgrade() else { return };
                    let thread =
                        app.bindings.approval_execution_thread_id(&approval.request_id).await.unwrap_or(thread_id);
                    approval.owner_only = app.bindings.approval_owner_only(&approval.request_id).await;
                    app.engine.approval(approval, thread);
                });
            }
            Some("agent-input-resolved") if event.get("kind").and_then(Value::as_str) == Some("approval") => {
                if let Some(request_id) = event.get("requestId") {
                    self.engine.approval_resolved(request_id.clone());
                }
            }
            _ => {}
        }
    }

    /// The relay socket's deliveries go to [`MessagingApp::deliver`] while the service runs.
    fn handle_relay(&self, on: bool) {
        if !on {
            self.relay.handle(None);
            return;
        }
        let me = self.me.clone();
        self.relay.handle(Some(Arc::new(move |workspace_id, delivery, queued| {
            let me = me.clone();
            Box::pin(async move {
                match me.upgrade() {
                    Some(app) => app.deliver(&workspace_id, delivery, queued).await,
                    None => IngressAnswer::status(503),
                }
            })
        })));
        // `ingress.onState`: when the socket is online again, the queued deliveries wait their full time again.
        let me = self.me.clone();
        let online = self.relay.on_state(Arc::new(move |state| {
            if state == IngressState::Online
                && let Some(app) = me.upgrade()
            {
                app.engine.ingress_online();
            }
        }));
        self.run().releases.push(online);
    }

    /// `stop`: the relay deliveries, the Telegram link, the WhatsApp link and runtime, every connection, the history
    /// pruning. The relay socket stays open until [`MessagingApp::dispose_relay`] (the app's teardown order).
    pub async fn stop(&self) {
        let (stop, subscriptions, releases) = {
            let mut run = self.run();
            run.started = false;
            (run.stop.take(), std::mem::take(&mut run.subscriptions), std::mem::take(&mut run.releases))
        };
        drop(subscriptions);
        drop(releases);
        self.handle_relay(false);
        self.end_telegram_lease();
        if let Some(whatsapp) = &self.whatsapp {
            whatsapp.cancel_link().await;
        }
        self.engine.stop().await;
        if let Some(whatsapp) = &self.whatsapp {
            whatsapp.stop().await;
        }
        if let Some(stop) = stop {
            stop.cancel();
        }
    }

    /// Closes the relay socket for good (`signalIngress.dispose()`, after the messaging connections stopped).
    pub fn dispose_relay(&self) {
        self.host.use_relay(None);
        self.relay.dispose();
    }

    /// `hasLiveConnection`.
    pub fn has_live_connection(&self) -> bool {
        self.engine.has_live_connection()
    }

    /// `resume` (the computer woke up): the relay socket and every connection connect again.
    pub fn resume(&self) {
        self.reconnect_ingress();
        self.engine.reconnect_all();
    }

    /// `#reconnectIngress`: new routes, so the socket opens again with their tickets.
    pub(crate) fn reconnect_ingress(&self) {
        self.ingress().reconnect();
    }

    // The connections.

    /// `#startConnection` (the loop's branch): a removed connection stays stopped; a failure is logged.
    pub(crate) async fn start_connection(&self, record: ConnectionRecord) {
        if record.last_error_code.as_deref() == Some("removed") {
            return;
        }
        if let Err(error) = self.engine.start_connection(record).await {
            tracing::warn!(%error, "A call of the Rust messaging loop failed.");
        }
    }

    /// `#stopConnection`.
    pub(crate) async fn stop_connection(&self, connection_id: &str) {
        self.engine.stop_connection(connection_id).await;
    }

    /// Changes a connection and starts it again with the new record.
    pub(crate) async fn update_and_start(&self, connection_id: &str, changes: ConnectionChanges) {
        self.store.update_connection(connection_id, changes);
        if let Some(updated) = self.store.connection(connection_id) {
            self.start_connection(updated).await;
        }
    }

    // The overview.

    /// `#isDirect`.
    pub(crate) fn is_direct(&self, connection_id: &str) -> bool {
        self.credentials.get(connection_id).is_some_and(|values| values.get("mode").map(String::as_str) == Some(DIRECT_MODE))
    }

    /// `#overview`: the connections of a platform that have credentials.
    pub fn overview(&self, platform: Platform) -> Value {
        let connections: Vec<Value> = self
            .store
            .connections()
            .into_iter()
            .filter(|record| {
                record.platform == platform && self.credentials.status(&record.connection_id) != CredentialState::Missing
            })
            .map(|record| self.summary(&record))
            .collect();
        json!({ "connections": connections })
    }

    /// `#summary`: a connection as the renderer shows it.
    pub(crate) fn summary(&self, record: &ConnectionRecord) -> Value {
        let live = self.engine.live_snapshot(&record.connection_id);
        let credentials = self.credentials.status(&record.connection_id);
        let values =
            if credentials == CredentialState::Saved { self.credentials.get(&record.connection_id) } else { None };
        let stored = record.last_error_code.as_deref().and_then(state_named);
        let direct = values.as_ref().is_some_and(|values| values.get("mode").map(String::as_str) == Some(DIRECT_MODE));
        let required = if direct { "mode" } else { required_credential(record.platform) };
        let missing_required = values.as_ref().is_some_and(|values| values.get(required).is_none_or(String::is_empty));
        let state = if !record.enabled {
            ConnectionState::Paused
        } else if credentials == CredentialState::Unreadable || missing_required {
            ConnectionState::SecretStorageUnavailable
        } else {
            live.as_ref().map(|live| live.state).or(stored).unwrap_or(ConnectionState::Connecting)
        };
        let missing_scopes: Vec<String> =
            live.as_ref().and_then(|live| live.identity.as_ref()).map(|identity| identity.missing_scopes.clone()).unwrap_or_default();
        let retry_at = if state == ConnectionState::RateLimited { live.and_then(|live| live.retry_at) } else { None };
        let mut summary = json!({
            "workspaceId": record.workspace_id,
            "platform": record.platform,
            "enabled": record.enabled,
            "state": state,
            "workspaceName": record.workspace_name,
            "botUserId": record.bot_user_id,
            "missingScopes": missing_scopes,
            "retryAt": retry_at,
            "credentials": credentials,
            "orchestratorAgentId": record.orchestrator_agent_id,
        });
        if direct {
            summary["mode"] = json!("direct");
        }
        summary
    }

    // The checks of the flows.

    /// `#requireConnection`.
    pub(crate) fn require_connection(&self, platform: Platform, workspace_id: &str) -> AppResult<ConnectionRecord> {
        self.store.connection_for_workspace(platform, workspace_id).ok_or_else(|| {
            AppError::new(match platform {
                Platform::Discord => texts::DISCORD_NOT_CONNECTED,
                Platform::Telegram => texts::TELEGRAM_NOT_CONNECTED,
                Platform::Whatsapp => texts::WHATSAPP_NOT_CONNECTED,
                Platform::Slack => texts::SLACK_NOT_CONNECTED,
            })
        })
    }

    /// `#requireLinked`: a connection whose bot was removed is not connected any more.
    pub(crate) fn require_linked(&self, platform: Platform, workspace_id: &str) -> AppResult<ConnectionRecord> {
        let record = self.require_connection(platform, workspace_id)?;
        if record.last_error_code.as_deref() == Some("removed") {
            return Err(AppError::new(texts::TELEGRAM_NOT_CONNECTED));
        }
        Ok(record)
    }

    // Orchestrators.

    /// `#orchestrator`: the connection's orchestrator, when that agent still exists.
    pub(crate) async fn orchestrator_of(&self, record: &ConnectionRecord) -> AppResult<Option<String>> {
        let stored = self.store.try_connection(&record.connection_id).map_err(store_error)?;
        let Some(id) = stored.and_then(|record| record.orchestrator_agent_id) else {
            return Ok(None);
        };
        Ok(self.bindings.agent_ids().await?.contains(&id).then_some(id))
    }

    /// `#platformOrchestrator`: the orchestrator of another connection of the platform, when it still exists.
    pub(crate) async fn platform_orchestrator(&self, platform: Platform) -> AppResult<Option<String>> {
        let agents = self.bindings.agent_ids().await?;
        Ok(self.store.try_connections().map_err(store_error)?.into_iter().find_map(|record| {
            (record.platform == platform).then_some(record.orchestrator_agent_id?).filter(|id| agents.contains(id))
        }))
    }

    /// `#orchestrator(record) ?? #platformOrchestrator(platform)`: the orchestrator a new or linked connection keeps
    /// or shares.
    pub(crate) async fn orchestrator_for(&self, record: &ConnectionRecord) -> AppResult<Option<String>> {
        match self.orchestrator_of(record).await? {
            Some(id) => Ok(Some(id)),
            None => self.platform_orchestrator(record.platform).await,
        }
    }

    /// `#orphanedOrchestrator`: the connection's orchestrator, when no other connection with credentials shares it
    /// and it can be deleted (else the disconnect fails before it changes anything).
    pub(crate) async fn orphaned_orchestrator(&self, record: &ConnectionRecord) -> AppResult<Option<String>> {
        let Some(agent_id) = self.orchestrator_of(record).await? else {
            return Ok(None);
        };
        let shared = self.store.try_connections().map_err(store_error)?.iter().any(|other| {
            other.connection_id != record.connection_id
                && other.orchestrator_agent_id.as_deref() == Some(agent_id.as_str())
                && self.credentials.status(&other.connection_id) != CredentialState::Missing
        });
        if shared {
            return Ok(None);
        }
        self.bindings.ensure_agent_deletable(&agent_id).await?;
        Ok(Some(agent_id))
    }

    /// `#deleteOrchestrator`: the agent, its sidebar place and an empty Integrations section. A failure is logged.
    pub(crate) async fn delete_orchestrator(&self, agent_id: &str) {
        if let Err(error) = self.try_delete_orchestrator(agent_id).await {
            warn(&error);
        }
    }

    async fn try_delete_orchestrator(&self, agent_id: &str) -> AppResult<()> {
        self.bindings.delete_agent(agent_id).await?;
        let layout = self.bindings.sidebar_without_deleted_agent(agent_id).await?;
        let Some(section) = integrations_section(&layout) else {
            return Ok(());
        };
        let chat_ids = self.bindings.sidebar_chat_ids().await?;
        let used = layout.get("agentAssignments").and_then(Value::as_object).is_some_and(|assignments| {
            assignments.iter().any(|(id, section_id)| section_id.as_str() == Some(section.as_str()) && chat_ids.contains(id))
        });
        if !used {
            self.bindings.mutate_sidebar(json!({ "type": "delete", "sectionId": section })).await?;
        }
        Ok(())
    }

    /// `#placeInIntegrations`: the new orchestrator goes to the Integrations section (made when there is none). The
    /// section id.
    pub(crate) async fn place_in_integrations(&self, agent_id: &str) -> AppResult<Option<String>> {
        let action = match integrations_section(&self.bindings.sidebar_layout().await?) {
            Some(section) => json!({ "type": "assign", "agentId": agent_id, "sectionId": section }),
            None => json!({ "type": "create", "name": texts::INTEGRATIONS_SECTION, "agentId": agent_id }),
        };
        let layout = self.bindings.mutate_sidebar(action).await?;
        Ok(layout["agentAssignments"][agent_id].as_str().map(str::to_owned))
    }
}

/// `integrationsSection`: the id of the section named "Integrations".
fn integrations_section(layout: &Value) -> Option<String> {
    layout.get("sections")?.as_array()?.iter().find_map(|section| {
        (section.get("name")?.as_str()? == texts::INTEGRATIONS_SECTION)
            .then(|| section.get("id")?.as_str().map(str::to_owned))
            .flatten()
    })
}

/// The credential a connection of the platform cannot start without (the drivers' `requiredCredential`).
pub(crate) fn required_credential(platform: Platform) -> &'static str {
    match platform {
        Platform::Slack => "botToken",
        Platform::Discord => "guildId",
        Platform::Telegram => "botId",
        Platform::Whatsapp => "whatsappStoreKey",
    }
}

/// `isOneOf(MESSAGING_CONNECTION_STATES, value)`.
fn state_named(value: &str) -> Option<ConnectionState> {
    serde_json::from_value(Value::String(value.to_owned())).ok()
}

/// `#warn`: the log line of a failed action (no text of the error: it can hold a platform's answer).
pub(crate) fn warn(error: &AppError) {
    tracing::warn!(reference = error.reference.as_deref().unwrap_or("none"), "A messaging action failed.");
}

/// The loop's store over the messaging store: `LoopStore` of `dyn MessagingStore`, behind a sized type.
struct LoopOver(Arc<dyn MessagingStore>);

#[async_trait::async_trait]
impl LoopStore for LoopOver {
    async fn connection(&self, connection_id: &str) -> PortResult<Option<ConnectionRecord>> {
        LoopStore::connection(&*self.0, connection_id).await
    }
    async fn update_connection(&self, connection_id: &str, changes: &ConnectionChanges) -> PortResult<()> {
        LoopStore::update_connection(&*self.0, connection_id, changes).await
    }
    async fn allowed_roles(&self, connection_id: &str) -> PortResult<Vec<AllowedRole>> {
        LoopStore::allowed_roles(&*self.0, connection_id).await
    }
    async fn link_by_key(
        &self,
        connection_id: &str,
        platform_channel_id: &str,
        thread_key: &str,
    ) -> PortResult<Option<Link>> {
        LoopStore::link_by_key(&*self.0, connection_id, platform_channel_id, thread_key).await
    }
    async fn link_for_thread(&self, thread_id: &str) -> PortResult<Option<Link>> {
        LoopStore::link_for_thread(&*self.0, thread_id).await
    }
    async fn pings(&self, connection_id: &str, platform_channel_id: &str, thread_key: &str) -> PortResult<Vec<Ping>> {
        LoopStore::pings(&*self.0, connection_id, platform_channel_id, thread_key).await
    }
    async fn save_pings(&self, input: &PingInput) -> PortResult<()> {
        LoopStore::save_pings(&*self.0, input).await
    }
}
