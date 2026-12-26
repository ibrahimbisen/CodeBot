//! The network process of the helper ([`crate::split`]): the Signal connection, the viewers and the Team API, as
//! `nobody`. It gets the setup file from the root process over its pipe and can read no file of root itself.

use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use codebot_account::http::BundledRootsFirst;
use codebot_preboot_host::{HostOptions, Link, PrebootHost, Provision};
use codebot_team_webrtc_native::NativePageHost;
use tokio::sync::watch;

use crate::split::{self, RemoteScreenPort, ToNet};

const CHECK: Duration = Duration::from_secs(3);
const FIRST_RETRY: Duration = Duration::from_secs(5);
const LAST_RETRY: Duration = Duration::from_secs(60);
const REFUSED_RETRY: Duration = Duration::from_secs(10 * 60);
const LOST_LIMIT: Duration = Duration::from_secs(2 * 60);

pub fn main() -> ExitCode {
    // As root this process would be the thing the split is there to prevent.
    if unsafe { libc::geteuid() } == 0 {
        eprintln!("`net` does not run as root.");
        return ExitCode::FAILURE;
    }
    let _ = tracing_subscriber::fmt()
        .with_env_filter(tracing_subscriber::EnvFilter::new("info,webrtc=warn,webrtc_ice=error"))
        .with_ansi(false)
        .with_writer(std::io::stderr)
        .try_init();
    codebot_tls::use_bundled_roots_first();
    let code = match tokio::runtime::Builder::new_multi_thread().enable_all().build() {
        Ok(runtime) => {
            let code = runtime.block_on(run());
            // Not dropped: that would wait for the blocking read of the standard input.
            runtime.shutdown_background();
            code
        }
        Err(error) => {
            tracing::error!("login window: no runtime: {error}");
            1
        }
    };
    std::process::exit(code);
}

async fn run() -> i32 {
    let mut from_root = tokio::io::stdin();
    let Some((ToNet::Start { folder, version, name, user, abilities, screen, input }, setup)) =
        split::read_from_root(&mut from_root).await
    else {
        return 1;
    };
    let provision = match Provision::parse(&setup) {
        Ok(provision) => provision,
        Err(error) => {
            tracing::error!("login window: {error}");
            return 1;
        }
    };
    let (port, mut queue) = RemoteScreenPort::new((name, user), abilities, screen, input);
    tokio::spawn(async move {
        let mut to_root = tokio::io::stdout();
        while let Some(message) = queue.recv().await {
            if split::write_message(&mut to_root, &message, &[]).await.is_err() {
                break;
            }
        }
    });

    // `None`: stop.
    let (allow, mut allowed) = watch::channel(Some(false));
    let messages = Arc::clone(&port);
    tokio::spawn(async move {
        while let Some((message, body)) = split::read_from_root(&mut from_root).await {
            match message {
                ToNet::Connect { on } => {
                    allow.send_replace(Some(on));
                }
                ToNet::Stop => break,
                other => messages.receive(other, body),
            }
        }
        messages.close();
        allow.send_replace(None);
    });

    let link: Arc<Mutex<Option<Link>>> = Arc::default();
    let reported = Arc::clone(&link);
    let host = PrebootHost::open(HostOptions {
        provision,
        folder: PathBuf::from(folder),
        app_version: version,
        screen: Arc::clone(&port) as Arc<dyn codebot_host::remote_screen::ScreenPort>,
        page: Arc::new(NativePageHost),
        transport: Some(Arc::new(BundledRootsFirst::default())),
        report: Arc::new(move |now| *reported.lock().unwrap_or_else(PoisonError::into_inner) = Some(now)),
    })
    .await;
    let host = match host {
        Ok(host) => host,
        Err(error) => {
            tracing::error!("login window: the host did not start: {error}");
            return 1;
        }
    };

    let mut connected = false;
    let mut retry = FIRST_RETRY;
    let mut next_try = Instant::now();
    let mut lost_since: Option<Instant> = None;
    let mut written = String::new();
    let mut check = tokio::time::interval(CHECK);
    loop {
        tokio::select! {
            _ = allowed.changed() => {}
            _ = check.tick() => {}
        }
        let Some(on) = *allowed.borrow_and_update() else { break };
        let now = *link.lock().unwrap_or_else(PoisonError::into_inner);
        if !on {
            if connected {
                host.disconnect().await;
                connected = false;
            }
            next_try = Instant::now();
            written.clear();
            continue;
        }
        match now {
            Some(Link::Connected) => lost_since = None,
            Some(Link::Lost) if connected => {
                if lost_since.get_or_insert_with(Instant::now).elapsed() >= LOST_LIMIT {
                    host.disconnect().await;
                    connected = false;
                    lost_since = None;
                }
            }
            Some(Link::Refused) if connected => {
                host.disconnect().await;
                connected = false;
                next_try = Instant::now() + REFUSED_RETRY;
            }
            _ => {}
        }
        if !connected && Instant::now() >= next_try {
            match host.connect().await {
                Ok(()) => {
                    tracing::info!("login window: connected");
                    connected = true;
                    retry = FIRST_RETRY;
                }
                Err(error) => {
                    tracing::warn!("login window: not connected: {error}");
                    next_try = Instant::now() + if host.refused() { REFUSED_RETRY } else { retry };
                    retry = (retry * 2).min(LAST_RETRY);
                }
            }
        }
        let state = match *link.lock().unwrap_or_else(PoisonError::into_inner) {
            Some(Link::Connected) if connected => "connected",
            Some(Link::Refused) => "refused",
            _ => "lost",
        };
        if written != state {
            port.report(state);
            written = state.to_string();
        }
    }
    host.close().await;
    0
}
