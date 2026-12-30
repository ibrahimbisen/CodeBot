//! The tokio runtime pattern for every CodeBot Rust crate (decision D7).
//! See `69bec9a41:docs/rust-migration/runtime-pattern.md`.
//!
//! - A `Supervisor` owns long-lived services. Each service gets a `CancellationToken`.
//! - Services stop in the reverse order of start (like an Effect scope closing).
//! - Each stop has a time limit. A service that does not stop is aborted.
//! - A service that ends by itself, before it was told to stop, cancels the root token
//!   (fail fast), so the process shuts down instead of running half alive.
//! - A watchdog thread ends the process if shutdown takes too long.
use std::future::Future;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StopOutcome {
    /// The service ended after cancel.
    Clean,
    /// The service did not end in time and was aborted.
    TimedOut,
    /// The service panicked.
    Panicked,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StopReport {
    pub name: &'static str,
    pub outcome: StopOutcome,
}

struct Service {
    name: &'static str,
    cancel: CancellationToken,
    handle: JoinHandle<()>,
}

pub struct Supervisor {
    root: CancellationToken,
    services: Vec<Service>,
}

impl Default for Supervisor {
    fn default() -> Self {
        Self::new()
    }
}

impl Supervisor {
    pub fn new() -> Self {
        Self { root: CancellationToken::new(), services: Vec::new() }
    }

    /// The root token. Cancel it to say "begin shutdown" (the main loop waits on it).
    /// Service tokens are separate, so `shutdown` can stop services one by one, in order.
    pub fn root(&self) -> CancellationToken {
        self.root.clone()
    }

    /// Start a service. `run` gets the service token and must end soon after it is cancelled.
    pub fn spawn_service<F, Fut>(&mut self, name: &'static str, run: F)
    where
        F: FnOnce(CancellationToken) -> Fut,
        Fut: Future<Output = ()> + Send + 'static,
    {
        // Not a child of root: root means "begin shutdown", and services must stop one by one, in order.
        let cancel = CancellationToken::new();
        let future = run(cancel.clone());
        let root = self.root.clone();
        let token = cancel.clone();
        let handle = tokio::spawn(async move {
            future.await;
            if !token.is_cancelled() {
                tracing::error!(service = name, "service ended before shutdown, stopping the process");
                root.cancel();
            }
        });
        self.services.push(Service { name, cancel, handle });
    }

    /// Cancel the root, then stop services in reverse start order. Each gets `grace`.
    pub async fn shutdown(mut self, grace: Duration) -> Vec<StopReport> {
        self.root.cancel();
        let mut reports = Vec::new();
        while let Some(service) = self.services.pop() {
            service.cancel.cancel();
            let mut handle = service.handle;
            let outcome = match tokio::time::timeout(grace, &mut handle).await {
                Ok(Ok(())) => StopOutcome::Clean,
                Ok(Err(error)) if error.is_panic() => StopOutcome::Panicked,
                Ok(Err(_)) => StopOutcome::Clean,
                Err(_) => {
                    handle.abort();
                    StopOutcome::TimedOut
                }
            };
            if outcome != StopOutcome::Clean {
                tracing::warn!(service = service.name, ?outcome, "service did not stop cleanly");
            }
            reports.push(StopReport { name: service.name, outcome });
        }
        reports
    }
}

/// End the process with `code` after `deadline`, whatever the runtime is doing.
/// A plain thread, so a stuck runtime or a blocked stdin read cannot block it.
pub fn arm_watchdog(deadline: Duration, code: i32) {
    let spawned = std::thread::Builder::new().name("shutdown-watchdog".into()).spawn(move || {
        std::thread::sleep(deadline);
        if !HELD.load(Ordering::SeqCst) {
            eprintln!("codebot-core: shutdown took longer than {deadline:?}, forcing exit");
            std::process::exit(code);
        }
    });
    if let Err(error) = spawned {
        eprintln!("codebot-core: cannot start the watchdog thread: {error}");
    }
}

static HELD: AtomicBool = AtomicBool::new(false);

pub fn hold_watchdogs() {
    HELD.store(true, Ordering::SeqCst);
}

/// The signals that ask the process to stop: SIGTERM (`kill <pid>`), SIGINT (Ctrl+C) and SIGHUP (the terminal closed)
/// on Unix; Ctrl+C, Ctrl+Break, the console window closing, log off and system shutdown on Windows.
///
/// They are caught from the moment [`StopSignals::listen`] returns: from then on such a signal no longer ends the
/// process at once, and none is lost (one that arrives before [`StopSignals::recv`] waits for it). After a console
/// close, log off or shutdown event, Windows ends the process after a few seconds (tokio holds the event until then),
/// so the ordered stop has that long.
pub struct StopSignals(platform::Signals);

impl StopSignals {
    /// Starts to catch the stop signals. Must be called inside a tokio runtime that has signals on (`enable_all`).
    pub fn listen() -> std::io::Result<Self> {
        platform::Signals::listen().map(Self)
    }

    /// Waits for the next stop signal and gives its name.
    pub async fn recv(&mut self) -> &'static str {
        self.0.recv().await
    }
}

#[cfg(unix)]
mod platform {
    use tokio::signal::unix::{Signal, SignalKind, signal};

    pub struct Signals {
        terminate: Signal,
        interrupt: Signal,
        hangup: Signal,
    }

    impl Signals {
        pub fn listen() -> std::io::Result<Self> {
            Ok(Self {
                terminate: signal(SignalKind::terminate())?,
                interrupt: signal(SignalKind::interrupt())?,
                hangup: signal(SignalKind::hangup())?,
            })
        }

        pub async fn recv(&mut self) -> &'static str {
            tokio::select! {
                _ = self.terminate.recv() => "SIGTERM",
                _ = self.interrupt.recv() => "SIGINT",
                _ = self.hangup.recv() => "SIGHUP",
            }
        }
    }
}

#[cfg(windows)]
mod platform {
    use tokio::signal::windows::{
        CtrlBreak, CtrlC, CtrlClose, CtrlLogoff, CtrlShutdown, ctrl_break, ctrl_c, ctrl_close, ctrl_logoff,
        ctrl_shutdown,
    };

    pub struct Signals {
        c: CtrlC,
        brk: CtrlBreak,
        close: CtrlClose,
        logoff: CtrlLogoff,
        shutdown: CtrlShutdown,
    }

    impl Signals {
        pub fn listen() -> std::io::Result<Self> {
            Ok(Self {
                c: ctrl_c()?,
                brk: ctrl_break()?,
                close: ctrl_close()?,
                logoff: ctrl_logoff()?,
                shutdown: ctrl_shutdown()?,
            })
        }

        pub async fn recv(&mut self) -> &'static str {
            tokio::select! {
                _ = self.c.recv() => "Ctrl+C",
                _ = self.brk.recv() => "Ctrl+Break",
                _ = self.close.recv() => "console close",
                _ = self.logoff.recv() => "log off",
                _ = self.shutdown.recv() => "system shutdown",
            }
        }
    }
}

#[cfg(not(any(unix, windows)))]
mod platform {
    pub struct Signals;

    impl Signals {
        pub fn listen() -> std::io::Result<Self> {
            Ok(Self)
        }

        pub async fn recv(&mut self) -> &'static str {
            std::future::pending().await
        }
    }
}

/// A supervisor service: at the first stop signal it cancels `root`, so the process begins its ordered stop (the same
/// as a `shutdown` request or a closed stdin). It also ends when its own token `service` is cancelled at shutdown.
pub async fn stop_on_signal(mut signals: StopSignals, service: CancellationToken, root: CancellationToken) {
    tokio::select! {
        signal = signals.recv() => {
            tracing::info!(signal, "stop signal, shutting down");
            service.cancel();
            root.cancel();
        }
        () = service.cancelled() => {}
    }
}

/// Waits for a stop signal ([`StopSignals`]), then cancels `token`. Returns when `token` is cancelled otherwise. Without
/// signals (they cannot be caught) it only waits for `token`.
pub async fn cancel_on_signal(token: CancellationToken) {
    match StopSignals::listen() {
        Ok(mut signals) => tokio::select! {
            signal = signals.recv() => {
                tracing::info!(signal, "stop signal");
                token.cancel();
            }
            () = token.cancelled() => {}
        },
        Err(error) => {
            tracing::warn!(%error, "cannot catch stop signals");
            token.cancelled().await;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};

    #[tokio::test]
    async fn stops_in_reverse_order() {
        let order = Arc::new(Mutex::new(Vec::new()));
        let mut supervisor = Supervisor::new();
        for name in ["db", "providers", "server"] {
            let order = order.clone();
            supervisor.spawn_service(name, move |cancel| async move {
                cancel.cancelled().await;
                order.lock().unwrap().push(name);
            });
        }
        let reports = supervisor.shutdown(Duration::from_secs(1)).await;
        assert_eq!(*order.lock().unwrap(), vec!["server", "providers", "db"]);
        assert!(reports.iter().all(|r| r.outcome == StopOutcome::Clean));
    }

    #[tokio::test]
    async fn aborts_a_stuck_service_and_reports_a_panic() {
        let mut supervisor = Supervisor::new();
        supervisor.spawn_service("stuck", |_cancel| std::future::pending());
        supervisor.spawn_service("panics", |cancel| async move {
            cancel.cancelled().await;
            panic!("boom");
        });
        let reports = supervisor.shutdown(Duration::from_millis(50)).await;
        assert_eq!(reports[0], StopReport { name: "panics", outcome: StopOutcome::Panicked });
        assert_eq!(reports[1], StopReport { name: "stuck", outcome: StopOutcome::TimedOut });
    }

    #[tokio::test]
    async fn a_service_that_ends_early_cancels_the_root() {
        let mut supervisor = Supervisor::new();
        let root = supervisor.root();
        supervisor.spawn_service("short", |_cancel| async {});
        tokio::time::timeout(Duration::from_secs(1), root.cancelled()).await.expect("root cancelled");
    }
}
