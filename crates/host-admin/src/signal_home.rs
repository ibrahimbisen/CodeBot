//! `HostSignalHomeService` (src/main/host-signal-home.ts): the signal home of the host, its preference file
//! (`codebot-signal-home-v1.json`, `{ home }`) and the latency of each listed home (one warm-up request to
//! `<origin>/health/ready`, then 3 samples, the median rounded; each measure is reused for 60 s; a failed measure is
//! `null`). Also `parseSignalHomeChoice` and `decodeHostSignalHomeSettings` (ipc-host-signal-home.ts).
use std::collections::HashMap;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use codebot_app_services::AppServices;
use serde_json::{Value, json};

use codebot_app_services::RemoteServers;

use crate::HostAdmin;
use crate::fail::{Failure, Outcome};
use crate::handlers::blocking;
use crate::remote::{self, capability as cap, route};
use crate::store::{Kind, Store};
use crate::texts;
use crate::values::{record, safe_integer};

pub const SIGNAL_HOME_FILE: &str = "codebot-signal-home-v1.json";
/// `SIGNAL_HOME_LIST_LIMIT`.
pub const SIGNAL_HOME_LIST_LIMIT: usize = 32;
const LATENCY_SAMPLES: usize = 3;
const LATENCY_TIMEOUT: Duration = Duration::from_millis(3_000);
const LATENCY_REUSE: Duration = Duration::from_millis(60_000);

/// `isSignalHomeId`: `^[a-z0-9-]{1,32}$`.
pub fn is_signal_home_id(value: &Value) -> bool {
    value.as_str().is_some_and(|id| {
        (1..=32).contains(&id.len()) && id.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
    })
}

pub static SIGNAL_HOME: Kind = Kind {
    file: SIGNAL_HOME_FILE,
    default: || json!({ "home": null }),
    decode: |parsed| {
        let fields = record(parsed)?;
        if fields.get("version").and_then(Value::as_f64) != Some(1.0) {
            return None;
        }
        let home = fields.get("home").filter(|home| is_signal_home_id(home)).cloned().unwrap_or(Value::Null);
        Some(json!({ "home": home }))
    },
};

/// `parseSignalHomeChoice` (`None`: `undefined`).
pub fn parse_signal_home_choice(value: Option<&Value>) -> Outcome<Value> {
    match value {
        Some(Value::Null) => Ok(Value::Null),
        Some(value) if is_signal_home_id(value) => Ok(value.clone()),
        _ => Err(Failure::invalid("Invalid Signal server.")),
    }
}

/// `decodeHostSignalHomeSettings`.
pub fn decode_settings(value: &Value) -> Result<Value, String> {
    let message = "Invalid Signal server settings.";
    let fields = record(value).ok_or(message)?;
    let id_or_null = |name: &str| match fields.get(name) {
        Some(Value::Null) => Some(Value::Null),
        Some(id) if is_signal_home_id(id) => Some(id.clone()),
        _ => None,
    };
    let preferred = id_or_null("preferred").ok_or(message)?;
    let current = id_or_null("current").ok_or(message)?;
    let homes = match fields.get("homes") {
        Some(Value::Array(homes)) if homes.len() <= SIGNAL_HOME_LIST_LIMIT => homes,
        _ => return Err(message.into()),
    };
    let homes = homes
        .iter()
        .map(|home| {
            let entry = record(home).ok_or("Invalid Signal server.")?;
            let id = entry.get("id").filter(|id| is_signal_home_id(id)).ok_or("Invalid Signal server.")?;
            let latency = match entry.get("latencyMs") {
                Some(Value::Null) => Value::Null,
                Some(latency) => safe_integer(latency).filter(|n| *n >= 0).map(Value::from).ok_or("Invalid Signal server.")?,
                None => return Err("Invalid Signal server."),
            };
            Ok(json!({ "id": id, "latencyMs": latency }))
        })
        .collect::<Result<Vec<_>, &str>>()?;
    Ok(json!({ "preferred": preferred, "current": current, "homes": homes }))
}

/// `signalHttpOrigin(signalUrl)` (telegram-files.ts): the HTTP origin of a `ws:` or `wss:` address.
pub fn signal_http_origin(signal_url: &str) -> Option<String> {
    let mut url = url::Url::parse(signal_url).ok()?;
    let scheme = if url.scheme() == "ws" { "http" } else { "https" };
    url.set_scheme(scheme).ok()?;
    Some(url.origin().ascii_serialization())
}

/// One timed request: `GET <url>` with a 3 s limit; the time until the answer when it is a success status.
#[async_trait]
pub trait SignalFetch: Send + Sync {
    async fn measure_once(&self, url: &str) -> Result<Duration, String>;
}

/// The fetch of the host (Electron: `net.fetch(url, { method: "GET", credentials: "omit", cache: "no-store" })`).
pub struct HttpFetch;

#[async_trait]
impl SignalFetch for HttpFetch {
    async fn measure_once(&self, url: &str) -> Result<Duration, String> {
        let url = url.to_owned();
        tokio::task::spawn_blocking(move || {
            let agent: ureq::Agent = ureq::Agent::config_builder()
                .timeout_global(Some(LATENCY_TIMEOUT))
                .tls_config(codebot_tls::for_ureq())
                .http_status_as_error(false)
                .build()
                .into();
            let started = Instant::now();
            let response = agent.get(&url).header("Cache-Control", "no-store").call().map_err(|error| error.to_string())?;
            let elapsed = started.elapsed();
            let status = response.status().as_u16();
            drop(response);
            if !(200..300).contains(&status) {
                return Err(format!("Signal health answered {status}."));
            }
            Ok(elapsed)
        })
        .await
        .map_err(|error| error.to_string())?
    }
}

pub struct SignalHome {
    services: AppServices,
    preference: Arc<Store>,
    fetch: Arc<dyn SignalFetch>,
    measured: Mutex<HashMap<String, (Instant, Option<i64>)>>,
}

impl SignalHome {
    pub fn new(services: AppServices, folder: &std::path::Path, fetch: Arc<dyn SignalFetch>) -> Self {
        Self { services, preference: Arc::new(Store::new(&SIGNAL_HOME, folder)), fetch, measured: Mutex::default() }
    }

    pub fn preference(&self) -> &Arc<Store> {
        &self.preference
    }

    /// `preferred()` (blocking: the first call reads the file).
    pub fn preferred(&self) -> Outcome<Value> {
        Ok(self.preference.get()?.get("home").cloned().unwrap_or(Value::Null))
    }

    /// `listHomes()` of application-services.ts: the homes of the account for this host when the host is configured
    /// and its API is online, else none.
    async fn list_homes(&self) -> Outcome<Vec<Value>> {
        let host = self.services.host();
        let Some(host_id) = host.team_server_id().await.filter(|id| !id.is_empty()) else { return Ok(Vec::new()) };
        if !host.api_online().await {
            return Ok(Vec::new());
        }
        Ok(self.services.account().list_remote_signal_homes(&host_id).await?)
    }

    async fn measure(&self, signal_url: &str) -> Result<i64, String> {
        let origin = signal_http_origin(signal_url).ok_or_else(|| "Invalid URL".to_owned())?;
        let url = format!("{origin}/health/ready");
        self.fetch.measure_once(&url).await?;
        let mut samples = Vec::with_capacity(LATENCY_SAMPLES);
        for _ in 0..LATENCY_SAMPLES {
            samples.push(self.fetch.measure_once(&url).await?.as_secs_f64() * 1000.0);
        }
        samples.sort_by(f64::total_cmp);
        Ok(samples.get(samples.len() / 2).copied().unwrap_or(0.0).round() as i64)
    }

    /// `#latency(url)`.
    async fn latency(&self, url: &str) -> Option<i64> {
        if let Some((at, latency)) = self.measured.lock().unwrap_or_else(PoisonError::into_inner).get(url).copied()
            && at.elapsed() < LATENCY_REUSE
        {
            return latency;
        }
        let latency = self.measure(url).await.ok();
        self.measured.lock().unwrap_or_else(PoisonError::into_inner).insert(url.to_owned(), (Instant::now(), latency));
        latency
    }

    /// `snapshot()`: the chosen home, the home in use and the latency of each listed home.
    pub async fn snapshot(&self) -> Outcome<Value> {
        let listed = self.list_homes().await?;
        let measures = listed.iter().map(|home| async move {
            let id = home.get("id").cloned().unwrap_or(Value::Null);
            let url = home.get("url").and_then(Value::as_str).unwrap_or_default();
            json!({ "id": id, "latencyMs": self.latency(url).await })
        });
        let homes = futures_join(measures).await;
        let store = Arc::clone(&self.preference);
        let preferred = blocking(move || store.get()).await?.get("home").cloned().unwrap_or(Value::Null);
        let current = self.services.host().signal_home().await.map_or(Value::Null, Value::String);
        Ok(json!({ "preferred": preferred, "current": current, "homes": homes }))
    }

    /// `answers(home)`: whether the home is listed and its health check answered.
    pub async fn answers(&self, home: &str) -> bool {
        let listed = self.list_homes().await.unwrap_or_default();
        let url = listed.iter().find(|entry| entry.get("id").and_then(Value::as_str) == Some(home));
        match url.and_then(|entry| entry.get("url")).and_then(Value::as_str) {
            Some(url) => self.latency(url).await.is_some(),
            None => false,
        }
    }

    /// `set(home)`: a home must be listed; the choice is saved, the host follows it, then the snapshot.
    pub async fn set(&self, home: Value) -> Outcome<Value> {
        if let Some(id) = home.as_str() {
            let listed = self.list_homes().await?;
            if !listed.iter().any(|entry| entry.get("id").and_then(Value::as_str) == Some(id)) {
                return Err(Failure::text(texts::SIGNAL_HOME_UNKNOWN));
            }
        }
        let store = Arc::clone(&self.preference);
        blocking(move || store.set(json!({ "home": home }))).await?;
        self.services.host().follow_signal_home().await;
        self.snapshot().await
    }
}

impl HostAdmin {
    /// `getSignalHome` and `setSignalHome`.
    pub(crate) async fn signal_home(
        &self,
        channel: &str,
        local: bool,
        servers: &dyn RemoteServers,
        server_id: &str,
        payload: Option<&Value>,
    ) -> Outcome<Value> {
        let unsupported = texts::HOST_SIGNAL_HOME_UNSUPPORTED;
        if channel == "host-admin:get-signal-home" {
            if local {
                return self.signal_home_service().snapshot().await;
            }
            let settings = route::HOST_SIGNAL_HOME_SETTINGS;
            return remote::admin(servers, server_id, cap::HOST_SIGNAL_HOME, unsupported, settings, json!({}), decode_settings).await;
        }
        let home = parse_signal_home_choice(payload)?;
        if local {
            return self.signal_home_service().set(home).await;
        }
        let update = route::HOST_SIGNAL_HOME_UPDATE;
        remote::admin(servers, server_id, cap::HOST_SIGNAL_HOME, unsupported, update, json!({ "home": home }), decode_settings).await
    }
}

/// `Effect.forEach(..., { concurrency: "unbounded" })`: every future at once, the results in order.
async fn futures_join<F: std::future::Future<Output = Value>>(futures: impl Iterator<Item = F>) -> Vec<Value> {
    let futures: Vec<_> = futures.map(Box::pin).collect();
    let mut results: Vec<Option<Value>> = vec![None; futures.len()];
    let mut pending: Vec<(usize, std::pin::Pin<Box<F>>)> = futures.into_iter().enumerate().collect();
    std::future::poll_fn(|context| {
        pending.retain_mut(|(index, future)| match future.as_mut().poll(context) {
            std::task::Poll::Ready(value) => {
                results[*index] = Some(value);
                false
            }
            std::task::Poll::Pending => true,
        });
        if pending.is_empty() { std::task::Poll::Ready(()) } else { std::task::Poll::Pending }
    })
    .await;
    results.into_iter().map(|value| value.unwrap_or(Value::Null)).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn origins_ids_and_settings() {
        assert_eq!(signal_http_origin("wss://Signal.Example:443/ws").as_deref(), Some("https://signal.example"));
        assert_eq!(signal_http_origin("ws://127.0.0.1:8080/x").as_deref(), Some("http://127.0.0.1:8080"));
        assert!(is_signal_home_id(&json!("eu-1")));
        assert!(!is_signal_home_id(&json!("EU")));
        assert_eq!(parse_signal_home_choice(None).unwrap_err().message, "Invalid Signal server.");
        assert_eq!(parse_signal_home_choice(Some(&Value::Null)).unwrap(), Value::Null);
        assert_eq!(
            decode_settings(&json!({ "homes": [{ "latencyMs": 3.0, "id": "a" }], "current": null, "preferred": "a" }))
                .unwrap()
                .to_string(),
            r#"{"preferred":"a","current":null,"homes":[{"id":"a","latencyMs":3}]}"#
        );
    }
}
