//! The CRM of this computer (src/backend/crm/crm.ts, crm-source.ts) and its ten app channels (crm-handlers.ts,
//! crm-inputs.ts). The tables live in the app database (`MainDb`); the setting and the Stripe key are files in the
//! data folder. A change sends `crm-changed` on the agent event channel, so every CRM view loads again.
pub mod agent_view;
pub mod contract;
pub mod files;
pub mod source_store;
pub mod store;
pub mod stripe;

use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use codebot_app_services::servers::LOCAL_SERVER_ID;
use codebot_app_services::{AppServices, Decoder, RemoteRequestInit, ServiceError};
use codebot_bridge::protocol::RpcError;
use codebot_bridge::server::Registry;
use codebot_db::endpoints::MainDb;
use serde_json::{Value, json};
use tokio::task::JoinHandle;

use self::files::{KeyStore, Settings, SharedCipher};
use self::source_store::{Skips, SourceBatch, SourceStore, StatePatch};
use self::store::{Actor, Clock, CrmError, CrmFail, CrmResult, Ids, Store, channel_error, missing, refused};
use self::stripe::{PullFail, Stripe, failure_text};
use crate::error::{ChannelError, Outcome};
use crate::js::{iso_string, js_slice_last, js_trim};
use crate::scope;
use crate::sql::Fail;
use crate::text::crm as texts;

/// The CRM channels, in the order of `IPC_ENDPOINTS.crm`.
pub const METHODS: [&str; 10] = [
    "crm:overview",
    "crm:customers",
    "crm:payments",
    "crm:activity",
    "crm:apply",
    "crm:source-connect",
    "crm:source-disconnect",
    "crm:source-sync",
    "crm:settings",
    "crm:set-settings",
];

/// `CRM_CAPABILITY` (team-protocol/crm-v1.ts).
pub const CRM_CAPABILITY: &str = "crm-v1";
const MINUTE: Duration = Duration::from_secs(60);
const SYNC_EVERY_MS: i64 = 5 * 60_000;

/// What the CRM needs from the app.
pub struct CrmOptions {
    pub user_data: PathBuf,
    pub db: Arc<MainDb>,
    pub cipher: SharedCipher,
    /// `CODEBOT_DEV_STRIPE_API_BASE` of a development app; `None` is `https://api.stripe.com`.
    pub stripe_api_base: Option<String>,
    pub clock: Clock,
    /// `newCrmId()`; a fixed sequence in the parity tests.
    pub ids: Ids,
    /// `changed()`: `AgentService.notifyCrmChanged()`.
    pub changed: Arc<dyn Fn() + Send + Sync>,
}

pub struct Crm {
    db: Arc<MainDb>,
    clock: Clock,
    ids: Ids,
    settings: Settings,
    keys: KeyStore,
    stripe: Stripe,
    /// `Semaphore.makeUnsafe(1)` of `makeCrmSources`: one sync or connect at a time.
    lock: tokio::sync::Mutex<()>,
    changed: Arc<dyn Fn() + Send + Sync>,
    tasks: Mutex<Vec<JoinHandle<()>>>,
    stopped: Arc<AtomicBool>,
    polling: AtomicBool,
}

fn defect(message: impl Into<String>) -> CrmFail {
    Fail::Defect(ChannelError::plain(message))
}

impl Crm {
    pub fn new(options: CrmOptions) -> Arc<Self> {
        let stopped = Arc::new(AtomicBool::new(false));
        Arc::new(Self {
            settings: Settings::new(&options.user_data),
            keys: KeyStore::new(&options.user_data, options.cipher),
            stripe: Stripe::new(options.stripe_api_base, options.clock.clone(), Arc::clone(&stopped)),
            db: options.db,
            clock: options.clock,
            ids: options.ids,
            lock: tokio::sync::Mutex::new(()),
            changed: options.changed,
            tasks: Mutex::new(Vec::new()),
            stopped,
            polling: AtomicBool::new(false),
        })
    }

    /// Runs `work` on the CRM tables. The first call opens the app database (`db:init`: the data folder of the `MainDb`).
    fn with_store<T>(&self, work: impl FnOnce(&Store<'_>) -> CrmResult<T>) -> CrmResult<T> {
        self.db
            .call("db:init", &json!({}))
            .map_err(|error| defect(error.message))?;
        self.db
            .with_db(|db| work(&Store::new(db.connection(), &self.clock, &self.ids)))
            .unwrap_or_else(|| Err(defect("The database is not open.")))
    }

    fn changed(&self) {
        (self.changed)();
    }

    pub fn overview(&self) -> CrmResult<Value> {
        self.with_store(|store| store.overview())
    }

    pub fn customers(&self, after: i64) -> CrmResult<Value> {
        self.with_store(|store| store.customers(after))
    }

    pub fn payments(&self, state: &str, customer_id: Option<&str>, after: Option<&str>) -> CrmResult<Value> {
        self.with_store(|store| store.payments(state, customer_id, after))
    }

    pub fn activity(&self, customer_id: &str, after: Option<&str>) -> CrmResult<Value> {
        self.with_store(|store| store.activity(customer_id, after))
    }

    /// `apply(change, actor)`: a change that took effect sends `crm-changed`.
    pub fn apply(&self, change: &Value, actor: &Actor) -> CrmResult<Value> {
        let result = self.with_store(|store| store.apply(change, actor))?;
        if result.get("ok") == Some(&Value::Bool(true)) {
            self.changed();
        }
        Ok(result)
    }

    pub fn settings(&self) -> Result<Value, ChannelError> {
        Ok(json!({ "enabled": self.settings.enabled()? }))
    }

    /// `setSettings(input)`: a new on or off sends `crm-changed`.
    pub fn set_settings(&self, enabled: bool) -> CrmResult<Value> {
        let before = self.settings.enabled_or_off();
        let next = self.settings.set(enabled).map_err(Fail::Expected)?;
        if before != next {
            self.changed();
        }
        Ok(json!({ "enabled": next }))
    }

    /// `sourceConnect(input)`.
    pub async fn source_connect(self: &Arc<Self>, kind: &str, key: &str) -> CrmResult<Value> {
        if kind != "stripe" {
            return refused(texts::INVALID_CHANGE);
        }
        let key = js_trim(key).to_owned();
        let account = {
            let crm = Arc::clone(self);
            let key = key.clone();
            blocking(move || crm.stripe.check(&key)).await.map_err(|fail| match fail {
                PullFail::Source(code) => Fail::Expected(CrmError::refused(failure_text(code))),
                PullFail::Crm(fail) => fail,
                PullFail::Stopped => defect("The app is stopping."),
            })?
        };
        let source = {
            let _permit = self.lock.lock().await;
            let crm = Arc::clone(self);
            let kind = kind.to_owned();
            blocking(move || {
                if crm.with_store(|store| store.sources())?.iter().any(|source| source.kind == kind) {
                    return refused(texts::SOURCE_CONNECTED);
                }
                crm.keys.set(Some(&key))?;
                let hint = js_slice_last(&key, 4);
                let inserted = crm.with_store(|store| {
                    SourceStore::new(store).insert(&kind, account.test_mode, &account.account_label, hint)
                });
                if inserted.is_err() {
                    let _ = crm.keys.set(None);
                }
                inserted
            })
            .await?
        };
        self.changed();
        self.start(source.id.clone());
        Ok(json!({ "ok": true, "id": source.id }))
    }

    /// `sourceDisconnect(input)`.
    pub fn source_disconnect(&self, source_id: &str) -> CrmResult<Value> {
        self.with_store(|store| SourceStore::new(store).delete(source_id))?;
        self.keys.set(None)?;
        self.changed();
        Ok(json!({ "ok": true, "id": Value::Null }))
    }

    /// `sourceSync(input)`.
    pub fn source_sync(self: &Arc<Self>, source_id: &str) -> CrmResult<Value> {
        let found = self.with_store(|store| {
            SourceStore::new(store).set_state(
                source_id,
                StatePatch { state: "syncing", error_code: None, synced_at: None, skipped: None },
            )
        })?;
        if !found {
            return missing(texts::SOURCE_MISSING);
        }
        self.changed();
        self.start(source_id.to_owned());
        Ok(json!({ "ok": true, "id": Value::Null }))
    }

    /// `start(sourceId)`: the sync runs in the background of the CRM (`Effect.forkIn(sync, scope)`).
    fn start(self: &Arc<Self>, source_id: String) {
        let crm = Arc::clone(self);
        let task = tokio::spawn(async move { crm.sync(source_id).await });
        self.keep(task);
    }

    fn keep(&self, task: JoinHandle<()>) {
        let mut tasks = self.tasks.lock().unwrap_or_else(PoisonError::into_inner);
        tasks.retain(|task| !task.is_finished());
        tasks.push(task);
    }

    /// `sync(sourceId)`: one sync at a time; every failure ends as the source's state, and `crm-changed` follows.
    async fn sync(self: Arc<Self>, source_id: String) {
        let _permit = self.lock.lock().await;
        if self.stopped.load(Ordering::SeqCst) {
            return;
        }
        let crm = Arc::clone(&self);
        let _ = blocking(move || {
            crm.sync_now(&source_id);
            Ok::<(), ()>(())
        })
        .await;
        if !self.stopped.load(Ordering::SeqCst) {
            self.changed();
        }
    }

    fn sync_now(&self, source_id: &str) {
        let Ok(source) = self.with_store(|store| store.source(source_id)) else { return };
        let Ok(key) = self.keys.get() else { return };
        let set_state = |patch: StatePatch<'_>| {
            let _ = self.with_store(|store| SourceStore::new(store).set_state(source_id, patch));
        };
        let Some(key) = key.filter(|_| source.kind == "stripe") else {
            set_state(StatePatch { state: "error", error_code: Some("invalid-key"), synced_at: None, skipped: None });
            return;
        };
        let result = self.stripe.open(&key).and_then(|mut session| self.pull(source_id, &mut session));
        let synced_at = iso_string((self.clock)()).unwrap_or_default();
        match result {
            Ok(skips) => set_state(StatePatch {
                state: "ok",
                error_code: None,
                synced_at: Some(synced_at),
                skipped: Some(skips),
            }),
            Err(PullFail::Stopped) => {}
            Err(PullFail::Source(code)) => {
                set_state(StatePatch { state: "error", error_code: Some(code), synced_at: None, skipped: None })
            }
            Err(PullFail::Crm(_)) => {
                set_state(StatePatch { state: "error", error_code: Some("stripe"), synced_at: None, skipped: None })
            }
        }
    }

    /// `pull(sourceId, session)`: every list page, then the open rows that the lists did not have.
    fn pull(&self, source_id: &str, session: &mut stripe::Session<'_>) -> Result<Skips, PullFail> {
        let mut skips = Skips::default();
        let mut seen: HashSet<String> = HashSet::new();
        let write = |batch: SourceBatch, skips: &mut Skips, seen: &mut HashSet<String>| -> Result<(), PullFail> {
            let plans = batch.plans.iter().map(|plan| &plan.reference);
            seen.extend(plans.chain(batch.payments.iter().map(|payment| &payment.reference)).cloned());
            self.with_store(|store| SourceStore::new(store).apply(source_id, &batch, skips))?;
            Ok(())
        };
        session.list(&mut |batch| write(batch, &mut skips, &mut seen))?;
        let open = self.with_store(|store| SourceStore::new(store).open_refs(source_id))?;
        let missing: Vec<String> = open.into_iter().filter(|reference| !seen.contains(reference)).collect();
        if !missing.is_empty() {
            let batch = session.objects(&missing)?;
            write(batch, &mut skips, &mut seen)?;
        }
        Ok(skips)
    }

    /// The poll of `makeCrmSources`: each minute, and at most each 5 minutes, every source syncs while the CRM is on.
    /// Starts once, inside the runtime.
    pub fn start_poll(self: &Arc<Self>) {
        if self.polling.swap(true, Ordering::SeqCst) {
            return;
        }
        let crm = Arc::clone(self);
        let task = tokio::spawn(async move {
            let mut last: i64 = 0;
            loop {
                tokio::time::sleep(MINUTE).await;
                let at = (crm.clock)();
                if at - last < SYNC_EVERY_MS || !crm.settings.enabled_or_off() {
                    continue;
                }
                last = at;
                let reader = Arc::clone(&crm);
                let ids = blocking(move || reader.with_store(|store| store.sources()))
                    .await
                    .map(|sources| sources.into_iter().map(|source| source.id).collect::<Vec<String>>())
                    .unwrap_or_default();
                for source_id in ids {
                    Arc::clone(&crm).sync(source_id).await;
                }
            }
        });
        self.keep(task);
    }

    /// The end of the CRM's scope (`crm.close()`): the poll and the running syncs stop.
    pub fn stop(&self) {
        self.stopped.store(true, Ordering::SeqCst);
        for task in self.tasks.lock().unwrap_or_else(PoisonError::into_inner).drain(..) {
            task.abort();
        }
    }
}

/// Runs blocking work (the database, HTTP) on a blocking thread.
async fn blocking<T: Send + 'static, E: Send + 'static>(
    work: impl FnOnce() -> Result<T, E> + Send + 'static,
) -> Result<T, E> {
    match tokio::task::spawn_blocking(work).await {
        Ok(result) => result,
        Err(error) => std::panic::resume_unwind(error.into_panic()),
    }
}

fn bad(message: &str) -> ChannelError {
    ChannelError::plain(message)
}

fn local<T>(result: CrmResult<T>) -> Outcome<T> {
    result.map_err(channel_error)
}

/// `CRM_ROUTES` (team-protocol/crm-v1.ts) and the answer decoder (`@codebot/team-client/crm-decoding`) of a channel.
fn route(method: &str) -> (&'static str, Decoder) {
    match method {
        "crm:overview" => ("/v1/crm/overview", decode_overview),
        "crm:customers" => ("/v1/crm/customers", decode_customer_page),
        "crm:payments" => ("/v1/crm/payments", decode_payment_page),
        "crm:activity" => ("/v1/crm/activity", decode_activity_page),
        "crm:apply" => ("/v1/crm/apply", decode_apply_result),
        "crm:source-connect" => ("/v1/crm/source-connect", decode_apply_result),
        "crm:source-disconnect" => ("/v1/crm/source-disconnect", decode_apply_result),
        "crm:source-sync" => ("/v1/crm/source-sync", decode_apply_result),
        "crm:settings" => ("/v1/crm/settings", decode_settings),
        _ => ("/v1/crm/set-settings", decode_settings),
    }
}

/// `guardedDecoder(guard, label)`: the value, or `Invalid <label>.`.
fn guarded(value: &Value, guard: fn(&Value) -> bool, label: &str) -> Result<Value, String> {
    if guard(value) { Ok(value.clone()) } else { Err(format!("Invalid {label}.")) }
}

fn decode_overview(value: &Value) -> Result<Value, String> {
    guarded(value, contract::is_crm_overview, "remote CRM overview")
}

fn decode_customer_page(value: &Value) -> Result<Value, String> {
    guarded(value, contract::is_crm_customer_page, "remote CRM customers")
}

fn decode_payment_page(value: &Value) -> Result<Value, String> {
    guarded(value, contract::is_crm_payment_page, "remote CRM payments")
}

fn decode_activity_page(value: &Value) -> Result<Value, String> {
    guarded(value, contract::is_crm_activity_page, "remote CRM activity")
}

fn decode_apply_result(value: &Value) -> Result<Value, String> {
    guarded(value, contract::is_crm_apply_result, "remote CRM change result")
}

fn decode_settings(value: &Value) -> Result<Value, String> {
    guarded(value, contract::is_settings_result, "remote CRM settings")
}

fn service_error(error: ServiceError) -> ChannelError {
    ChannelError { message: error.message, reference: error.reference }
}

/// Registers the channels of [`METHODS`] (`crmIpcHandlers`). The Stripe poll starts here when a runtime runs, else at
/// the first call.
pub fn register(registry: &mut Registry, crm: &Arc<Crm>, services: &AppServices) {
    if tokio::runtime::Handle::try_current().is_ok() {
        crm.start_poll();
    }
    for method in METHODS {
        let (crm, services) = (Arc::clone(crm), services.clone());
        registry.register(method, move |request| {
            let (crm, services) = (Arc::clone(&crm), services.clone());
            async move {
                crm.start_poll();
                call(&crm, &services, &request.method, request.params).await.map_err(RpcError::from)
            }
        });
    }
}

/// The checked input of a CRM channel (`crm-inputs.ts`).
pub fn input_of(method: &str, payload: Option<&Value>) -> Outcome<Value> {
    let decode = |check: fn(&Value) -> bool, message: &str| -> Outcome<Value> {
        payload.filter(|value| check(value)).cloned().ok_or_else(|| bad(message))
    };
    let input = match method {
        "crm:overview" | "crm:settings" => Value::Null,
        "crm:customers" => decode(contract::is_customer_page_input, "Invalid CRM customers request.")?,
        "crm:payments" => decode(contract::is_payment_page_input, "Invalid CRM payments request.")?,
        "crm:activity" => decode(contract::is_activity_page_input, "Invalid CRM activity request.")?,
        "crm:apply" => decode(contract::is_crm_change, "Invalid CRM change.")?,
        "crm:source-connect" => decode(contract::is_source_connect_input, "Invalid CRM source connect request.")?,
        "crm:source-disconnect" | "crm:source-sync" => decode(contract::is_source_input, "Invalid CRM source request.")?,
        "crm:set-settings" => decode(contract::is_settings, "Invalid CRM settings.")?,
        _ => return Err(bad(&format!("Unknown CRM channel {method}."))),
    };
    if method == "crm:source-connect"
        && let Some(key) = input.get("key").and_then(Value::as_str)
    {
        // `parseCrmSourceConnect`: the Stripe key is a known secret from here on (`registerSecretValue(value.key)`).
        codebot_runtime::redaction::register_secret_value(key, false);
    }
    Ok(input)
}

/// One CRM channel call, as `crmIpcHandlers` answers it.
pub async fn call(crm: &Arc<Crm>, services: &AppServices, method: &str, params: Value) -> Outcome<Value> {
    let (server_id, payload) = scope::parse(&params)?;
    let input = input_of(method, payload)?;
    if server_id == LOCAL_SERVER_ID {
        return run(crm, method, input, Actor::local_person()).await;
    }
    // `remote(serverId, path, decoder, body)`: a POST to the server, only when it has the CRM.
    let servers = services.servers();
    if !servers.supports_capability(server_id, CRM_CAPABILITY).await {
        return Err(bad(texts::SERVER_TOO_OLD));
    }
    let body = if input.is_null() { json!({}) } else { input };
    let (path, decoder) = route(method);
    servers.request_decoded(server_id, path, RemoteRequestInit::post(body), decoder).await.map_err(service_error)
}

/// A checked call on the CRM of this computer; `actor` is the person who changes it.
pub async fn run(crm: &Arc<Crm>, method: &str, input: Value, actor: Actor) -> Outcome<Value> {
    let text_of = |key: &str| input.get(key).and_then(Value::as_str).map(str::to_owned);
    let crm = Arc::clone(crm);
    match method {
        "crm:source-connect" => {
            let (kind, key) = (text_of("kind").unwrap_or_default(), text_of("key").unwrap_or_default());
            local(crm.source_connect(&kind, &key).await)
        }
        "crm:settings" => blocking(move || crm.settings()).await,
        _ => {
            let method = method.to_owned();
            blocking(move || {
                let text_of = |key: &str| input.get(key).and_then(Value::as_str).map(str::to_owned);
                local(match method.as_str() {
                    "crm:overview" => crm.overview(),
                    "crm:customers" => {
                        crm.customers(input.get("after").and_then(Value::as_f64).map_or(0, |after| after as i64))
                    }
                    "crm:payments" => crm.payments(
                        &text_of("state").unwrap_or_default(),
                        text_of("customerId").as_deref(),
                        text_of("after").as_deref(),
                    ),
                    "crm:activity" => {
                        crm.activity(&text_of("customerId").unwrap_or_default(), text_of("after").as_deref())
                    }
                    "crm:apply" => crm.apply(&input, &actor),
                    "crm:source-disconnect" => crm.source_disconnect(&text_of("sourceId").unwrap_or_default()),
                    "crm:source-sync" => crm.source_sync(&text_of("sourceId").unwrap_or_default()),
                    _ => crm.set_settings(input.get("enabled").and_then(Value::as_bool).unwrap_or(false)),
                })
            })
            .await
        }
    }
}
