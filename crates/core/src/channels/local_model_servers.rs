//! `localModelServers` (`IPC_ENDPOINTS.localModelServers`), owner CLIENT-B. Electron:
//! `src/main/ipc/local-model-servers-handlers.ts` over `LocalModelServerMonitor` (`src/main/local-model-servers/
//! monitor.ts`, here [`monitor`]) and the saved endpoints of `CustomProviderStore` (PROV-ADMIN's
//! `codebot_provider_admin::custom`). Not scoped to a server (no remote branch), as in Electron.
//!
//! `watch` keeps one subscription for each window and watch id (Electron's `${event.sender.id}:${watchId}`). The shell
//! writes the calling window's label in the `subscriber` field of the params (CORE3, `crates/tauri-shell/src/
//! windows.rs`); without it the window is `main`. The statuses of a watch go out as `local-model-servers:statuses`
//! with the payload `{ subscriber, payload }`: the shell sends `payload` to that window only. The shell calls
//! [`RELEASE`] `{ subscriber }` when a window is destroyed (Electron's `sender.once("destroyed")`).
//!
//! How to add a channel: `crates/tauri-shell/tools/tauri-ipc.md`, "How to add a channel".
pub mod contract;
pub mod inputs;
pub mod monitor;
#[cfg(test)]
mod tests;

use super::{Context, Group};
use codebot_bridge::protocol::RpcError;
use codebot_bridge::server::Registry;
use codebot_host_admin::picker::ReleaseCatalog;
use inputs::WatchMode;
use monitor::{Monitor, Options, Visibility};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::sync::{Arc, Mutex, PoisonError};

pub const GROUP: Group = Group {
    name: "localModelServers",
    requests: &[
        "local-model-servers:list",
        "local-model-servers:refresh",
        "local-model-servers:watch",
        "local-model-servers:test",
        "local-model-servers:scan-host",
        "local-model-servers:save-settings",
    ],
    remote: &[],
    events: &["local-model-servers:statuses"],
    register,
};

/// The internal method that ends the watches of a destroyed window: `{ subscriber }`.
pub const RELEASE: &str = "local-model-servers:watch.release";
/// The params field of the calling window (written by the shell).
pub const SUBSCRIBER: &str = "subscriber";
const STATUSES: &str = "local-model-servers:statuses";
/// The shell's main window label: the window of a call without `subscriber`.
const MAIN_WINDOW: &str = "main";
/// `TEARDOWN_ORDER.localModelServers` of `src/main/application-services.ts`.
const TEARDOWN_ORDER: f64 = 48.5;

/// The model release catalog of the app (`new ModelReleaseCatalog()`), shared with `providerDetection`.
pub struct Catalog(pub Arc<ReleaseCatalog>);

pub fn release_catalog(context: &Context) -> Arc<ReleaseCatalog> {
    Arc::clone(&context.shared(|_| Catalog(Arc::new(ReleaseCatalog::of_process()))).0)
}

/// What the saved endpoints are for the monitor: `localServers()` and `setLocalServerSettings`.
pub trait Endpoints: Send + Sync {
    fn local_servers(&self) -> Vec<Value>;
    fn set_local_server_settings(&self, id: &str, settings: &Value) -> Result<(), String>;
}

struct Store(Arc<codebot_provider_admin::custom::CustomProviderStore>);

impl Endpoints for Store {
    fn local_servers(&self) -> Vec<Value> {
        self.0.local_servers()
    }
    fn set_local_server_settings(&self, id: &str, settings: &Value) -> Result<(), String> {
        self.0.set_local_server_settings(id, settings).map(|_| ()).map_err(|failure| failure.message)
    }
}

/// The handlers' state: the monitor, the saved endpoints and the watches.
pub struct LocalModelServers {
    pub monitor: Arc<Monitor>,
    endpoints: Arc<dyn Endpoints>,
    watches: Mutex<HashMap<String, u64>>,
    /// Sends the statuses of a watch to its window.
    send: Arc<dyn Fn(&str, Value) + Send + Sync>,
}

impl LocalModelServers {
    pub fn new(monitor: Arc<Monitor>, endpoints: Arc<dyn Endpoints>, send: Arc<dyn Fn(&str, Value) + Send + Sync>) -> Self {
        Self { monitor, endpoints, watches: Mutex::new(HashMap::new()), send }
    }

    fn watches(&self) -> std::sync::MutexGuard<'_, HashMap<String, u64>> {
        self.watches.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// `watch` of one window.
    pub fn watch(&self, subscriber: &str, watch_id: &str, mode: WatchMode) {
        let key = format!("{subscriber}:{watch_id}");
        let mut watches = self.watches();
        let existing = watches.get(&key).copied();
        let visibility = match mode {
            WatchMode::Off => {
                if let Some(subscription) = watches.remove(&key) {
                    drop(watches);
                    self.monitor.unsubscribe(subscription);
                }
                return;
            }
            WatchMode::Visible => Visibility::Visible,
            WatchMode::Hidden => Visibility::Hidden,
        };
        if let Some(subscription) = existing {
            drop(watches);
            self.monitor.set_visibility(subscription, visibility);
            return;
        }
        if watches.len() >= contract::LIMIT_WATCHES {
            return;
        }
        let (send, window) = (Arc::clone(&self.send), subscriber.to_owned());
        drop(watches);
        let subscription = self.monitor.subscribe(Arc::new(move |statuses| send(&window, statuses)), visibility);
        self.watches().insert(key, subscription);
    }

    /// The window is gone: its watches end.
    pub fn release(&self, subscriber: &str) {
        let prefix = format!("{subscriber}:");
        let ended: Vec<u64> = {
            let mut watches = self.watches();
            let keys: Vec<String> = watches.keys().filter(|key| key.starts_with(&prefix)).cloned().collect();
            keys.iter().filter_map(|key| watches.remove(key)).collect()
        };
        for subscription in ended {
            self.monitor.unsubscribe(subscription);
        }
    }

    pub async fn call(&self, channel: &str, params: &Value) -> Result<Value, String> {
        match channel {
            "local-model-servers:list" => Ok(self.monitor.statuses()),
            "local-model-servers:refresh" => {
                let id = inputs::parse_refresh(params)?;
                Ok(self.monitor.refresh(id.as_deref()).await)
            }
            "local-model-servers:watch" => {
                let (watch_id, mode) = inputs::parse_watch(params)?;
                let subscriber = params.get(SUBSCRIBER).and_then(Value::as_str).unwrap_or(MAIN_WINDOW);
                self.watch(subscriber, &watch_id, mode);
                Ok(Value::Null)
            }
            "local-model-servers:test" => {
                let input = inputs::parse_test(params)?;
                Ok(self.monitor.test(&input).await)
            }
            "local-model-servers:scan-host" => {
                let host = inputs::parse_scan(params)?;
                self.monitor.scan_host(&host).await
            }
            "local-model-servers:save-settings" => {
                let (id, settings) = inputs::parse_save(params)?;
                let endpoints = Arc::clone(&self.endpoints);
                tokio::task::spawn_blocking(move || endpoints.set_local_server_settings(&id, &settings))
                    .await
                    .map_err(|error| error.to_string())??;
                Ok(self.monitor.refresh(None).await)
            }
            RELEASE => {
                if let Some(subscriber) = params.get(SUBSCRIBER).and_then(Value::as_str) {
                    self.release(subscriber);
                }
                Ok(Value::Null)
            }
            _ => Err(format!("No handler registered for '{channel}'")),
        }
    }
}

fn service(context: &Context) -> Arc<LocalModelServers> {
    context.shared(|context| {
        let store: Arc<dyn Endpoints> = Arc::new(Store(Arc::clone(super::provider_admin::provider_admin(context).custom_providers())));
        let entries = Arc::clone(&store);
        let monitor = Monitor::new(Options {
            entries: Arc::new(move || entries.local_servers()),
            catalog: Some(release_catalog(context)),
            timing: monitor::DEFAULT_TIMING,
            now: Arc::new(now_ms),
            schedule: monitor::tokio_schedule(),
            measure: monitor::measure_with(Arc::new(codebot_services::model_server_http::HttpServerReader)),
        });
        let closing = Arc::clone(&monitor);
        context.on_shutdown(TEARDOWN_ORDER, "local model server monitor", move || async move { closing.close() });
        let events = context.clone();
        LocalModelServers::new(
            monitor,
            store,
            Arc::new(move |window, statuses| events.emit(STATUSES, json!({ SUBSCRIBER: window, "payload": statuses }))),
        )
    })
}

/// `Date.now()`.
fn now_ms() -> f64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0.0, |elapsed| elapsed.as_millis() as f64)
}

fn register(registry: &mut Registry, context: &Context) {
    for channel in GROUP.requests.iter().copied().chain([RELEASE]) {
        let context = context.clone();
        registry.register(channel, move |call| {
            let context = context.clone();
            async move {
                service(&context).call(channel, &call.params).await.map_err(|message| RpcError::from(crate::agent_groups::Failure::plain(message)))
            }
        });
    }
}
