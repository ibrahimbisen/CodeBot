//! The process main loop of the `codebot-core` sidecar: serve stdin/stdout, then stop in the order of
//! `69bec9a41:docs/rust-migration/runtime-pattern.md`. The binary lives in crate `codebot-core`, which registers the
//! service crates (workspace, catalog, os) into the `Registry` this function receives.
use crate::runtime::{StopSignals, Supervisor, arm_watchdog, stop_on_signal};
use crate::server::{ExitReason, Registry, ServerConfig, serve};
use std::future::Future;
use std::time::Duration;
use tokio::io::BufReader;

pub fn init_logging() {
    tracing_subscriber::fmt()
        .with_writer(std::io::stderr)
        .with_env_filter(tracing_subscriber::EnvFilter::try_from_env("CODEBOT_CORE_LOG").unwrap_or_else(|_| "info".into()))
        .init();
}

/// Serves until the client closes stdin, sends `shutdown`, or a stop signal arrives ([`StopSignals`]: SIGTERM, SIGINT,
/// SIGHUP; on Windows Ctrl+C, Ctrl+Break, console close, log off, shutdown). Each of these stops the same way: running
/// requests end and get their replies, stdout is flushed, `cleanup` runs (stop watchers, kill child processes), the
/// supervisor stops, and the process exits with 0. Ends the process.
pub async fn run<C: Future<Output = ()>>(registry: Registry, cleanup: C) -> ! {
    let mut supervisor = Supervisor::new();
    // The signals are caught from here, before `serve` sends `$/ready`: a client that saw `$/ready` can stop the
    // process with a signal. A signal cancels the root token (not only the service's own token).
    match StopSignals::listen() {
        Ok(signals) => {
            let root = supervisor.root();
            supervisor.spawn_service("signals", move |service| stop_on_signal(signals, service, root));
        }
        Err(error) => {
            tracing::warn!(%error, "cannot catch stop signals; only `shutdown` and a closed stdin stop the process")
        }
    }
    let reason = serve(BufReader::new(tokio::io::stdin()), tokio::io::stdout(), registry, ServerConfig::default(), supervisor.root()).await;
    tracing::info!(?reason, "shutting down");
    arm_watchdog(Duration::from_secs(8), 70);
    if tokio::time::timeout(Duration::from_secs(3), cleanup).await.is_err() {
        tracing::warn!("service cleanup took too long");
    }
    supervisor.shutdown(Duration::from_secs(2)).await;
    // A blocked stdin read can hold the runtime open, so end the process directly.
    std::process::exit(if matches!(reason, ExitReason::ReadError) { 1 } else { 0 });
}
