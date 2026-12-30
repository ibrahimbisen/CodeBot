#![allow(unsafe_code)]

use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::Path;
use std::process::{ExitCode, Stdio};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use codebot_host::remote_screen::ScreenPort;
use codebot_login_window::{Installed, Layout, REQUIREMENT, Status, Update, plist_string};
use codebot_preboot_host::Provision;
use objc2::MainThreadMarker;
use objc2_app_kit::{NSApplication, NSApplicationActivationPolicy};
use serde_json::json;

use crate::input;
use crate::screen::{CGPreflightScreenCaptureAccess, CGRequestScreenCaptureAccess, LoginScreen};
use crate::split::{self, ToNet};

const VERSION: &str = match option_env!("CODEBOT_APP_VERSION") {
    Some(version) => version,
    None => "0.0.0",
};
const UPDATE_KEY: &str = match option_env!("CODEBOT_UPDATER_PUBKEY") {
    Some(key) => key,
    None => "",
};

const CHECK: Duration = Duration::from_secs(3);
const STATUS_AGE: Duration = Duration::from_secs(60);
const STOP_PATIENCE: Duration = Duration::from_secs(5);
const REFUSED_RETRY: Duration = Duration::from_secs(10 * 60);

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
        Some("net") => crate::net::main(),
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
    let log = start_log(&layout.data.join("helper.log"));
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
    let setup = match read_provision(&layout) {
        Ok(setup) => setup,
        Err(error) => {
            tracing::error!("login window: {error}");
            std::thread::sleep(REFUSED_RETRY);
            return ExitCode::FAILURE;
        }
    };
    let (Some(app), Some(log)) = (application(), log) else {
        return ExitCode::FAILURE;
    };
    let worker = std::thread::Builder::new()
        .name("codebot-login-window".into())
        .spawn(move || {
            let runtime = tokio::runtime::Builder::new_multi_thread()
                .enable_all()
                .build();
            let code = match runtime {
                Ok(runtime) => runtime.block_on(run(layout, setup, log)),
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

/// Starts the log and gives a second handle of the file, for the network process.
fn start_log(path: &Path) -> Option<std::fs::File> {
    if std::fs::metadata(path).is_ok_and(|file| file.len() > 1024 * 1024) {
        let _ = std::fs::remove_file(path);
    }
    let file = std::fs::OpenOptions::new().create(true).append(true).open(path).ok()?;
    let _ = file.set_permissions(std::fs::Permissions::from_mode(0o600));
    let second = file.try_clone().ok()?;
    let _ = tracing_subscriber::fmt()
        .with_env_filter(tracing_subscriber::EnvFilter::new("info"))
        .with_ansi(false)
        .with_writer(Mutex::new(file))
        .try_init();
    Some(second)
}

/// The setup file, checked; the network process gets these bytes.
fn read_provision(layout: &Layout) -> Result<Vec<u8>, String> {
    let file = std::fs::symlink_metadata(layout.provision())
        .map_err(|error| format!("no setup file: {error}"))?;
    if !file.is_file() || file.uid() != 0 || file.mode() & 0o077 != 0 {
        return Err("the setup file is not of root only".to_string());
    }
    let setup = std::fs::read(layout.provision()).map_err(|error| error.to_string())?;
    Provision::parse(&setup)?;
    Ok(setup)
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

/// The user of the network process: it owns nothing on the Mac.
fn nobody() -> Option<(u32, u32)> {
    let user = unsafe { libc::getpwnam(c"nobody".as_ptr()) };
    (!user.is_null()).then(|| unsafe { ((*user).pw_uid, (*user).pw_gid) })
}

/// Starts the network process as `nobody`, with an own empty folder for the files of its host.
fn network_process(layout: &Layout, log: std::fs::File) -> Result<(tokio::process::Child, String), String> {
    let text = |error: std::io::Error| error.to_string();
    let (user, group) = nobody().ok_or("This Mac has no user `nobody`.")?;
    let folder = layout.data.join("net");
    let _ = std::fs::remove_dir_all(&folder);
    std::fs::create_dir(&folder).map_err(text)?;
    std::fs::set_permissions(&folder, std::fs::Permissions::from_mode(0o700)).map_err(text)?;
    std::os::unix::fs::chown(&folder, Some(user), Some(group)).map_err(text)?;
    // No console flag: the login window helper exists on macOS only.
    let child = tokio::process::Command::new(layout.program())
        .arg("net")
        .uid(user)
        .gid(group)
        .env_clear()
        .env("HOME", &folder)
        .env("TMPDIR", &folder)
        .current_dir("/")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(log)
        .kill_on_drop(true)
        .spawn()
        .map_err(text)?;
    Ok((child, folder.to_string_lossy().into_owned()))
}

async fn run(layout: Layout, setup: Vec<u8>, log: std::fs::File) -> i32 {
    let installed = layout.read_public();
    let screen: Arc<dyn ScreenPort> = Arc::new(LoginScreen::default());
    let (mut child, folder) = match network_process(&layout, log) {
        Ok(started) => started,
        Err(error) => {
            tracing::error!("login window: the network process did not start: {error}");
            return 1;
        }
    };
    let (Some(input), Some(output)) = (child.stdin.take(), child.stdout.take()) else {
        return 1;
    };
    let to_net = split::writer(input);
    let start = split::start_message(folder, VERSION.to_string(), screen.as_ref());
    if to_net.send((start, setup)).await.is_err() {
        return 1;
    }
    let link: Arc<Mutex<String>> = Arc::new(Mutex::new("lost".to_string()));
    let reported = Arc::clone(&link);
    let serving = split::serve_screen(Arc::clone(&screen), output, to_net.clone(), move |state| {
        // Only the words that the app knows go into the status file.
        if ["connected", "lost", "refused"].contains(&state.as_str()) {
            *reported.lock().unwrap_or_else(PoisonError::into_inner) = state;
        }
    });
    let mut serving = tokio::spawn(serving);
    let Ok(mut stop) = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()) else {
        return 1;
    };
    let mut written = (String::new(), Instant::now());
    let mut check = tokio::time::interval(CHECK);
    let code = loop {
        tokio::select! {
            _ = stop.recv() => break 0,
            _ = &mut serving => {
                tracing::error!("login window: the network process ended");
                break 1;
            }
            _ = check.tick() => {}
        }
        if !layout.provision().exists() {
            break 0;
        }
        let allowed = !app_runs(installed.as_ref());
        let _ = to_net.send((ToNet::Connect { on: allowed }, Vec::new())).await;
        let permissions = ToNet::Allowed { screen: screen.screen_allowed(), input: screen.input_allowed() };
        let _ = to_net.send((permissions, Vec::new())).await;
        let state = if allowed {
            link.lock().unwrap_or_else(PoisonError::into_inner).clone()
        } else {
            "waiting".to_string()
        };
        if written.0 != state || written.1.elapsed() >= STATUS_AGE {
            write_status(&layout, &state);
            written = (state, Instant::now());
        }
    };
    screen.release_input();
    let _ = to_net.send((ToNet::Stop, Vec::new())).await;
    if tokio::time::timeout(STOP_PATIENCE, child.wait()).await.is_err() {
        let _ = child.kill().await;
    }
    let _ = std::fs::remove_dir_all(layout.data.join("net"));
    code
}
