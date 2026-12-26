#![allow(unsafe_code)]

use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::Path;
use std::process::ExitCode;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use codebot_login_window::{Installed, Layout, REQUIREMENT, Status, Update, plist_string};
use codebot_preboot_host::{HostOptions, Link, PrebootHost, Provision};
use codebot_team_webrtc_native::NativePageHost;
use objc2::MainThreadMarker;
use objc2_app_kit::{NSApplication, NSApplicationActivationPolicy};
use serde_json::json;

use crate::input;
use crate::screen::{CGPreflightScreenCaptureAccess, CGRequestScreenCaptureAccess, LoginScreen};

const VERSION: &str = match option_env!("CODEBOT_APP_VERSION") {
    Some(version) => version,
    None => "0.0.0",
};
const UPDATE_KEY: &str = match option_env!("CODEBOT_UPDATER_PUBKEY") {
    Some(key) => key,
    None => "",
};

const CHECK: Duration = Duration::from_secs(3);
const FIRST_RETRY: Duration = Duration::from_secs(5);
const LAST_RETRY: Duration = Duration::from_secs(60);
const REFUSED_RETRY: Duration = Duration::from_secs(10 * 60);
const LOST_LIMIT: Duration = Duration::from_secs(2 * 60);

pub fn main() -> ExitCode {
    match std::env::args().nth(1).as_deref() {
        Some("permissions") => {
            println!(
                "{}",
                json!({ "screenRecording": CGPreflightScreenCaptureAccess(), "accessibility": input::trusted() })
            );
            ExitCode::SUCCESS
        }
        Some("ask-permissions") => {
            application();
            if !CGPreflightScreenCaptureAccess() {
                CGRequestScreenCaptureAccess();
            }
            if !input::trusted() {
                input::ask_trust();
            }
            std::thread::sleep(Duration::from_secs(2));
            ExitCode::SUCCESS
        }
        Some("serve") => serve(),
        _ => {
            eprintln!("codebot-login-window serve | permissions | ask-permissions");
            ExitCode::FAILURE
        }
    }
}

fn application() -> Option<objc2::rc::Retained<NSApplication>> {
    let marker = MainThreadMarker::new()?;
    let app = NSApplication::sharedApplication(marker);
    app.setActivationPolicy(NSApplicationActivationPolicy::Prohibited);
    Some(app)
}

fn serve() -> ExitCode {
    if unsafe { libc::geteuid() } != 0 {
        eprintln!("`serve` is for launchd at the login window.");
        return ExitCode::FAILURE;
    }
    let layout = Layout::system();
    start_log(&layout.data.join("helper.log"));
    match (Update {
        layout: &layout,
        requirement: REQUIREMENT,
        public_key: UPDATE_KEY,
        current: VERSION,
        owner: (0, 0),
    })
    .take()
    {
        Ok(Some(version)) => {
            tracing::info!("login window: updated from {VERSION} to {version}");
            return ExitCode::SUCCESS;
        }
        Ok(None) => {}
        Err(error) => tracing::warn!("login window: no update: {error}"),
    }
    let provision = match read_provision(&layout) {
        Ok(provision) => provision,
        Err(error) => {
            tracing::error!("login window: {error}");
            std::thread::sleep(REFUSED_RETRY);
            return ExitCode::FAILURE;
        }
    };
    let Some(app) = application() else {
        return ExitCode::FAILURE;
    };
    let worker = std::thread::Builder::new()
        .name("codebot-login-window".into())
        .spawn(move || {
            let runtime = tokio::runtime::Builder::new_multi_thread()
                .enable_all()
                .build();
            let code = match runtime {
                Ok(runtime) => runtime.block_on(run(layout, provision)),
                Err(error) => {
                    tracing::error!("login window: no runtime: {error}");
                    1
                }
            };
            std::process::exit(code);
        });
    if worker.is_err() {
        return ExitCode::FAILURE;
    }
    app.run();
    ExitCode::SUCCESS
}

fn start_log(path: &Path) {
    let too_long = std::fs::metadata(path).is_ok_and(|file| file.len() > 1024 * 1024);
    let file = std::fs::OpenOptions::new()
        .create(true)
        .append(!too_long)
        .write(true)
        .truncate(too_long)
        .open(path);
    let Ok(file) = file else { return };
    let _ = file.set_permissions(std::fs::Permissions::from_mode(0o600));
    let _ = tracing_subscriber::fmt()
        .with_env_filter(tracing_subscriber::EnvFilter::new(
            "info,webrtc=warn,webrtc_ice=error",
        ))
        .with_ansi(false)
        .with_writer(Mutex::new(file))
        .try_init();
}

fn read_provision(layout: &Layout) -> Result<Provision, String> {
    let file = std::fs::symlink_metadata(layout.provision())
        .map_err(|error| format!("no setup file: {error}"))?;
    if !file.is_file() || file.uid() != 0 || file.mode() & 0o077 != 0 {
        return Err("the setup file is not of root only".to_string());
    }
    Provision::parse(&std::fs::read(layout.provision()).map_err(|error| error.to_string())?)
}

fn app_runs(installed: Option<&Installed>) -> bool {
    let Some(installed) = installed else {
        return false;
    };
    let contents = Path::new(&installed.app).join("Contents");
    let Some(name) = std::fs::read_to_string(contents.join("Info.plist"))
        .ok()
        .and_then(|plist| plist_string(&plist, "CFBundleExecutable"))
    else {
        return false;
    };
    let program = contents.join("MacOS").join(name);
    let mut ids = vec![0i32; 8192];
    let count = unsafe {
        libc::proc_listallpids(
            ids.as_mut_ptr().cast(),
            (ids.len() * size_of::<i32>()) as i32,
        )
    };
    ids.truncate(usize::try_from(count).unwrap_or(0));
    let mut path = vec![0u8; libc::PROC_PIDPATHINFO_MAXSIZE as usize];
    ids.iter().any(|&id| {
        let length = unsafe { libc::proc_pidpath(id, path.as_mut_ptr().cast(), path.len() as u32) };
        usize::try_from(length).is_ok_and(|length| {
            length > 0
                && Path::new(std::ffi::OsStr::new(
                    &String::from_utf8_lossy(&path[..length]).into_owned(),
                )) == program
        })
    })
}

fn write_status(layout: &Layout, link: &str) {
    let status = Status {
        version: VERSION.to_string(),
        at: SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |time| time.as_secs()),
        screen_recording: CGPreflightScreenCaptureAccess(),
        accessibility: input::trusted(),
        link: link.to_string(),
    };
    let Ok(bytes) = serde_json::to_vec(&status) else {
        return;
    };
    let next = layout.data.join("status.next");
    if std::fs::write(&next, bytes).is_ok() {
        let _ = std::fs::set_permissions(&next, std::fs::Permissions::from_mode(0o644));
        let _ = std::fs::rename(next, layout.status());
    }
}

async fn run(layout: Layout, provision: Provision) -> i32 {
    let installed = layout.read_public();
    let link: Arc<Mutex<Option<Link>>> = Arc::default();
    let reported = Arc::clone(&link);
    let screen = Arc::new(LoginScreen::default());
    let host = PrebootHost::open(HostOptions {
        provision,
        folder: layout.data.clone(),
        app_version: VERSION.to_string(),
        screen: Arc::clone(&screen) as Arc<dyn codebot_host::remote_screen::ScreenPort>,
        page: Arc::new(NativePageHost),
        transport: None,
        report: Arc::new(move |now| {
            *reported.lock().unwrap_or_else(PoisonError::into_inner) = Some(now)
        }),
    })
    .await;
    let host = match host {
        Ok(host) => host,
        Err(error) => {
            tracing::error!("login window: the host did not start: {error}");
            return 1;
        }
    };
    let Ok(mut stop) = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
    else {
        return 1;
    };
    let mut connected = false;
    let mut retry = FIRST_RETRY;
    let mut next_try = Instant::now();
    let mut lost_since: Option<Instant> = None;
    let mut written = (String::new(), Instant::now());
    let mut check = tokio::time::interval(CHECK);
    loop {
        tokio::select! {
            _ = stop.recv() => break,
            _ = check.tick() => {}
        }
        if !layout.provision().exists() {
            break;
        }
        let now = *link.lock().unwrap_or_else(PoisonError::into_inner);
        let state = if app_runs(installed.as_ref()) {
            if connected {
                host.disconnect().await;
                connected = false;
            }
            next_try = Instant::now();
            "waiting"
        } else {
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
                        next_try =
                            Instant::now() + if host.refused() { REFUSED_RETRY } else { retry };
                        retry = (retry * 2).min(LAST_RETRY);
                    }
                }
            }
            match *link.lock().unwrap_or_else(PoisonError::into_inner) {
                Some(Link::Connected) if connected => "connected",
                Some(Link::Refused) => "refused",
                _ => "lost",
            }
        };
        if written.0 != state || written.1.elapsed() >= LAST_RETRY {
            write_status(&layout, state);
            written = (state.to_string(), Instant::now());
        }
    }
    codebot_host::remote_screen::ScreenPort::release_input(screen.as_ref());
    host.close().await;
    0
}
