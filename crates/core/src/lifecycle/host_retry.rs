//! `HostStartRetry` (`src/main/host-start-retry.ts`) as Electron's `launchPublishRetry` uses it
//! (`application-services.ts`): every 5 s, a host that is not online (phase `error`, `idle` or `unconfigured`) is
//! started again, after 10 s, 30 s, 1 min, 2 min, 5 min, then every 10 min; an online host resets the delays.
//!
//! The start (`startHost`) is [`HostLaunch::start_host`]; for the app, [`AppHostLaunch`] over the shared services:
//! only a host that is configured and enabled on launch (`shouldAutoStartHost`), only with a signed-in account, then
//! `host.start(true)`.
use codebot_app_services::AppServices;
use serde_json::Value;
use std::future::Future;
use std::net::IpAddr;
use std::pin::Pin;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

/// `CHECK_INTERVAL_MS`.
pub const CHECK_INTERVAL: Duration = Duration::from_secs(5);
/// `START_RETRY_DELAYS_MS`.
pub const START_RETRY_DELAYS_MS: [u64; 6] = [10_000, 30_000, 60_000, 2 * 60_000, 5 * 60_000, 10 * 60_000];
/// `RETRY_PHASES`.
pub const RETRY_PHASES: [&str; 3] = ["error", "idle", "unconfigured"];

pub type HostFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// What the retry needs of the host.
pub trait HostLaunch: Send + Sync {
    /// `host.getStatus().phase`; `None` while no host is installed (the tick then does nothing).
    fn phase(&self) -> HostFuture<'_, Option<String>>;
    /// `startHost()`: the error message of a failed start.
    fn start_host(&self) -> HostFuture<'_, Result<(), String>>;
    fn address(&self) -> Option<IpAddr>;
}

/// The clock of the retry in milliseconds (`now`, `Date.now`).
pub type Clock = Arc<dyn Fn() -> u64 + Send + Sync>;

fn system_clock() -> Clock {
    Arc::new(|| {
        std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |since| since.as_millis() as u64)
    })
}

#[derive(Default)]
struct Delays {
    start_failures: usize,
    next_start_at: u64,
    address: Option<IpAddr>,
}

impl Delays {
    fn reset(&mut self) {
        self.start_failures = 0;
        self.next_start_at = 0;
    }
}

pub struct HostStartRetry {
    host: Arc<dyn HostLaunch>,
    now: Clock,
    interval: Duration,
    /// Held for a whole tick: a tick while one runs waits for it (`#pending`).
    delays: tokio::sync::Mutex<Delays>,
    /// Counts the ended ticks, so that a waiting tick knows that one ended while it waited.
    ticks: std::sync::atomic::AtomicU64,
    timer: Mutex<Option<(CancellationToken, JoinHandle<()>)>>,
}

impl HostStartRetry {
    pub fn new(host: Arc<dyn HostLaunch>) -> Arc<Self> {
        Self::with_clock(host, system_clock(), CHECK_INTERVAL)
    }

    pub fn with_clock(host: Arc<dyn HostLaunch>, now: Clock, interval: Duration) -> Arc<Self> {
        Arc::new(Self {
            host,
            now,
            interval,
            delays: tokio::sync::Mutex::new(Delays::default()),
            ticks: std::sync::atomic::AtomicU64::new(0),
            timer: Mutex::new(None),
        })
    }

    /// True while the timer runs.
    pub fn is_running(&self) -> bool {
        self.timer.lock().unwrap_or_else(PoisonError::into_inner).is_some()
    }

    /// `start()`: a tick every [`CHECK_INTERVAL`], the first one after it. A second call does nothing.
    pub fn start(self: &Arc<Self>) {
        let mut timer = self.timer.lock().unwrap_or_else(PoisonError::into_inner);
        if timer.is_some() {
            return;
        }
        let stop = CancellationToken::new();
        let this = Arc::clone(self);
        let cancelled = stop.clone();
        let task = tokio::spawn(async move {
            let mut ticks = tokio::time::interval_at(tokio::time::Instant::now() + this.interval, this.interval);
            ticks.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            loop {
                tokio::select! {
                    _ = cancelled.cancelled() => return,
                    _ = ticks.tick() => {}
                }
                // A running start is not cut off: `stop()` waits for it.
                if let Err(error) = this.tick().await {
                    tracing::warn!(%error, "The server start retry failed.");
                }
            }
        });
        *timer = Some((stop, task));
    }

    /// `stop()`: no more ticks; waits for a running tick.
    pub async fn stop(&self) {
        let running = self.timer.lock().unwrap_or_else(PoisonError::into_inner).take();
        if let Some((stop, task)) = running {
            stop.cancel();
            let _ = task.await;
        }
        drop(self.delays.lock().await);
    }

    /// `tick()`: one check. A tick while another runs waits for that one and does not check again.
    pub async fn tick(&self) -> Result<(), String> {
        use std::sync::atomic::Ordering;
        let seen = self.ticks.load(Ordering::SeqCst);
        let mut delays = self.delays.lock().await;
        if self.ticks.load(Ordering::SeqCst) != seen {
            return Ok(());
        }
        let result = self.check(&mut delays).await;
        self.ticks.fetch_add(1, Ordering::SeqCst);
        result
    }

    async fn check(&self, delays: &mut Delays) -> Result<(), String> {
        let now = (self.now)();
        let address = self.host.address();
        if address.is_some() && address != delays.address {
            delays.reset();
        }
        delays.address = address;
        let Some(phase) = self.host.phase().await else { return Ok(()) };
        if phase == "online" {
            delays.reset();
            return Ok(());
        }
        if !RETRY_PHASES.contains(&phase.as_str()) || now < delays.next_start_at {
            return Ok(());
        }
        let delay = START_RETRY_DELAYS_MS[delays.start_failures.min(START_RETRY_DELAYS_MS.len() - 1)];
        delays.start_failures += 1;
        delays.next_start_at = now + delay;
        self.host.start_host().await
    }
}

/// `shouldAutoStartHost({ ...host.getStatus(), remoteRole })`: this app has no development remote role (`null`).
pub fn should_auto_start_host(status: &Value) -> bool {
    status.get("configured").and_then(Value::as_bool) == Some(true)
        && status.get("enabledOnLaunch").and_then(Value::as_bool) == Some(true)
}

/// The host and the account of the app's shared services.
pub struct AppHostLaunch {
    services: AppServices,
}

impl AppHostLaunch {
    pub fn new(services: AppServices) -> Self {
        Self { services }
    }
}

impl HostLaunch for AppHostLaunch {
    fn phase(&self) -> HostFuture<'_, Option<String>> {
        Box::pin(async move {
            let status = self.services.host().get_status().await.ok()?;
            status.get("phase").and_then(Value::as_str).map(str::to_owned)
        })
    }

    fn start_host(&self) -> HostFuture<'_, Result<(), String>> {
        Box::pin(async move {
            let host = self.services.host();
            let status = host.get_status().await.map_err(|error| error.message)?;
            if !should_auto_start_host(&status) {
                return Ok(());
            }
            let account = self.services.account();
            let state = account.get_state().await.unwrap_or(Value::Null);
            // Electron first calls `centralAuth.retry()` when the account API was not reachable; the shared account
            // has no retry yet (AUTH), so such a state is not signed in and waits for the next delay.
            if state.get("status").and_then(Value::as_str) != Some("signed_in") {
                return Ok(());
            }
            host.start(true).await.map(|_| ()).map_err(|error| error.message)
        })
    }

    fn address(&self) -> Option<IpAddr> {
        codebot_servers::events::route_address()
    }
}
