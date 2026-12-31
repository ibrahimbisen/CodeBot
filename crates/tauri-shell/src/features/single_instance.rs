//! One app per data folder: port of Electron's `app.requestSingleInstanceLock()` (Chromium's process singleton,
//! which is per `userData`) and the `second-instance` event (`src/main/index.ts`, `single-instance-owner.ts`).
//!
//! The lock is the app lock of the data folder (`<data>/migration/app.lock`, `codebot_migrate::engine::hold_app_lock`;
//! REV-MIG's lock): the start that takes it runs, and the migration keeps that same lock (`holds`). So two data
//! folders run side by side, and a test-mode run with its own data folder runs beside a debug app.
//!
//! A start that finds the lock taken gives its arguments and folder to the running app, logs Electron's line
//! ("Another CodeBot (process N) uses this data folder. …") and stops with code 0. The running app gets them as the
//! `second-instance` event (`lifecycle::on_second_instance`, on the main thread).
//!
//! The way between the two (one JSON line, then `ok`):
//! - macOS and Linux: a Unix socket in the user's temporary folder (`$XDG_RUNTIME_DIR` on Linux), mode 0600, only
//!   for the same user. The lock file names it (line 2, after the process id), so both starts find it whatever
//!   their environment.
//! - Windows: the named pipe `\\.\pipe\codebot-<hash of the data folder>`, local clients only.
//!
//! The check runs in the setup of a plugin that is the first plugin (as `tauri-plugin-single-instance` did): before the
//! app's own setup, so a second start shows nothing.
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use tauri::AppHandle;

/// How long a second start tries to reach the running app (Chromium waits about as long).
const CLAIM_WAIT: Duration = Duration::from_secs(10);
const RETRY: Duration = Duration::from_millis(100);
/// How long a second start waits for the answer.
const ANSWER_WAIT: Duration = Duration::from_secs(5);
const MAX_MESSAGE: u64 = 1 << 20;
#[cfg(not(windows))]
const SOCKET_CHECK: Duration = if cfg!(test) { Duration::from_millis(100) } else { Duration::from_secs(60) };
const ANSWER: &[u8] = b"ok\n";

/// What a second start gives to the running app (`second-instance`: `argv`, `workingDirectory`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Message {
    pub argv: Vec<String>,
    pub cwd: String,
    #[serde(default)]
    pub version: Option<String>,
}

/// Where the running app listens.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Endpoint(String);

/// The outcome of [`claim`].
pub enum Claim {
    /// This start runs: it has the lock.
    Owner(Owner),
    /// The running app has the arguments.
    Forwarded,
    /// The lock is taken, but the running app did not answer in time.
    Unanswered,
    /// The lock cannot be made (the folder cannot be written): the app runs without it.
    NoLock(String),
}

/// The lock of the running app and its endpoint.
pub struct Owner {
    _file: std::fs::File,
    key: PathBuf,
    endpoint: Endpoint,
}

impl Owner {
    #[cfg(test)]
    pub fn endpoint(&self) -> &Endpoint {
        &self.endpoint
    }
}

struct Held {
    owner: Owner,
    task: Option<tauri::async_runtime::JoinHandle<()>>,
}

static HELD: Mutex<Option<Held>> = Mutex::new(None);
static ADOPTED: Mutex<Option<(PathBuf, std::fs::File)>> = Mutex::new(None);

pub fn adopt(data: &Path, lock: std::fs::File) {
    *ADOPTED.lock().unwrap_or_else(|e| e.into_inner()) = Some((data_key(data), lock));
}

fn adopted(data: &Path) -> Option<std::fs::File> {
    let mut held = ADOPTED.lock().unwrap_or_else(|e| e.into_inner());
    if held.as_ref().is_some_and(|(key, _)| *key == data_key(data)) { held.take().map(|(_, file)| file) } else { None }
}

/// The plugin that makes the check (register it first).
pub fn plugin() -> tauri::plugin::TauriPlugin<tauri::Wry> {
    tauri::plugin::Builder::new("codebot-single-instance")
        .setup(|app, _api| {
            take(app);
            Ok(())
        })
        .build()
}

/// `requestSingleInstanceLock`: runs on, or gives the arguments to the running app and ends this process.
fn take(app: &AppHandle) {
    let data = crate::user_data_dir(app);
    let message = Message {
        argv: std::env::args().collect(),
        cwd: std::env::current_dir().map(|dir| dir.to_string_lossy().into_owned()).unwrap_or_default(),
        version: Some(app.package_info().version.to_string()),
    };
    match claim(&data, &message, CLAIM_WAIT) {
        Claim::Owner(owner) => {
            let endpoint = owner.endpoint.clone();
            let handle = app.clone();
            let handler: Handler = Arc::new(move |message: Message| {
                tracing::info!(arguments = message.argv.len().saturating_sub(1), "a second start of this data folder gave its request");
                let app = handle.clone();
                let _ = handle.run_on_main_thread(move || {
                    super::lifecycle::on_second_instance(&app, &message.argv);
                    super::restart_for_newer(&app, &message);
                });
            });
            let task = tauri::async_runtime::spawn(serve(endpoint, handler));
            *HELD.lock().unwrap_or_else(|e| e.into_inner()) = Some(Held { owner, task: Some(task) });
        }
        Claim::NoLock(why) => tracing::warn!(%why, "the data folder has no app lock; a second start is not sent here"),
        outcome => {
            tracing::warn!("{}", exit_message(owner_pid(&data)));
            if matches!(outcome, Claim::Unanswered) {
                tracing::error!("the running app did not take the request of this start");
            }
            app.cleanup_before_exit();
            std::process::exit(0);
        }
    }
}

/// True when this process holds the app lock of `data` (the migration then keeps it and takes no second one).
pub fn holds(data: &Path) -> bool {
    let key = data_key(data);
    HELD.lock().unwrap_or_else(|e| e.into_inner()).as_ref().is_some_and(|held| held.owner.key == key)
}

/// Gives up the lock (the relaunch of a second start during the quit: the new process must take it).
pub fn release() {
    let held = HELD.lock().unwrap_or_else(|e| e.into_inner()).take();
    if let Some(mut held) = held {
        if let Some(task) = held.task.take() {
            task.abort();
        }
        remove_endpoint(&held.owner.endpoint);
    }
}

/// The exit: the socket file goes (the lock stays until the process ends).
pub fn on_exit() {
    if let Some(held) = HELD.lock().unwrap_or_else(|e| e.into_inner()).as_ref() {
        remove_endpoint(&held.owner.endpoint);
    }
}

/// `singleInstanceExitMessage`.
pub fn exit_message(owner_pid: Option<u32>) -> String {
    let owner = match owner_pid {
        Some(pid) => format!("Another CodeBot (process {pid})"),
        None => "Another CodeBot".to_owned(),
    };
    format!("{owner} uses this data folder. This start sends its request to that CodeBot and stops.")
}

/// Takes the lock of `data`, or gives `message` to the app that has it. Tries again for `wait` (the running app can be
/// in its start, or in its exit).
pub fn claim(data: &Path, message: &Message, wait: Duration) -> Claim {
    let deadline = Instant::now() + wait;
    let mut failures = 0;
    loop {
        match adopted(data).map_or_else(|| codebot_migrate::engine::hold_app_lock(data), Ok) {
            Ok(mut file) => {
                let key = data_key(data);
                let endpoint = endpoint_for(&key);
                write_record(&mut file, &endpoint);
                return Claim::Owner(Owner { _file: file, key, endpoint });
            }
            Err(why) if !codebot_migrate::engine::app_is_running(data) => {
                // Not taken by another app: the folder cannot be used, or the other app ended just now.
                failures += 1;
                if failures >= 3 {
                    return Claim::NoLock(why);
                }
            }
            Err(_) => {
                if let Some(endpoint) = running_endpoint(data)
                    && send(&endpoint, message).is_ok()
                {
                    return Claim::Forwarded;
                }
            }
        }
        if Instant::now() >= deadline {
            return Claim::Unanswered;
        }
        std::thread::sleep(RETRY);
    }
}

fn lock_path(data: &Path) -> PathBuf {
    data.join(codebot_migrate::inventory::MIGRATION_DIR).join(codebot_migrate::engine::APP_LOCK_FILE)
}

/// The data folder as one name for both starts.
fn data_key(data: &Path) -> PathBuf {
    std::fs::canonicalize(data).or_else(|_| std::path::absolute(data)).unwrap_or_else(|_| data.to_path_buf())
}

/// FNV-1a: the same value in every build (the running app can be an older version).
fn hash(text: &str) -> u64 {
    text.bytes().fold(0xcbf2_9ce4_8422_2325, |hash, byte| (hash ^ u64::from(byte)).wrapping_mul(0x0100_0000_01b3))
}

fn endpoint_for(key: &Path) -> Endpoint {
    let name = format!("codebot-{:016x}", hash(&key.to_string_lossy()));
    #[cfg(windows)]
    {
        Endpoint(format!(r"\\.\pipe\{name}"))
    }
    #[cfg(not(windows))]
    {
        let runtime = std::env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from).filter(|dir| cfg!(target_os = "linux") && dir.is_absolute() && dir.is_dir());
        let folder = runtime.unwrap_or_else(std::env::temp_dir);
        Endpoint(folder.join(format!("{name}.sock")).to_string_lossy().into_owned())
    }
}

/// The lock file: the process id, then the endpoint (Electron reads the owner from `SingletonLock`).
fn write_record(file: &mut std::fs::File, endpoint: &Endpoint) {
    let record = format!("{}\n{}\n", std::process::id(), endpoint.0);
    let written = file.set_len(0).and_then(|()| file.write_all(record.as_bytes())).and_then(|()| file.flush());
    if let Err(error) = written {
        tracing::warn!(%error, "the app lock does not name this process");
    }
}

fn read_record(data: &Path) -> (Option<u32>, Option<Endpoint>) {
    let Ok(text) = std::fs::read_to_string(lock_path(data)) else { return (None, None) };
    let mut lines = text.lines();
    let pid = lines.next().and_then(|line| line.trim().parse().ok()).filter(|pid| *pid > 0);
    let endpoint = lines.next().map(str::trim).filter(|line| !line.is_empty()).map(|line| Endpoint(line.to_owned()));
    (pid, endpoint)
}

/// `singleInstanceOwnerPid` (none on Windows: the lock file cannot be read while it is locked there).
fn owner_pid(data: &Path) -> Option<u32> {
    read_record(data).0
}

fn running_endpoint(data: &Path) -> Option<Endpoint> {
    if cfg!(windows) { Some(endpoint_for(&data_key(data))) } else { read_record(data).1 }
}

fn remove_endpoint(endpoint: &Endpoint) {
    #[cfg(not(windows))]
    {
        let _ = std::fs::remove_file(&endpoint.0);
    }
    #[cfg(windows)]
    let _ = endpoint;
}

/// Gives `message` to the app at `endpoint` and waits for its answer.
pub fn send(endpoint: &Endpoint, message: &Message) -> std::io::Result<()> {
    let mut line = serde_json::to_vec(message).map_err(std::io::Error::other)?;
    line.push(b'\n');
    #[cfg(not(windows))]
    {
        let mut stream = std::os::unix::net::UnixStream::connect(&endpoint.0)?;
        stream.set_read_timeout(Some(ANSWER_WAIT))?;
        stream.set_write_timeout(Some(ANSWER_WAIT))?;
        stream.write_all(&line)?;
        read_answer(&mut stream)
    }
    #[cfg(windows)]
    {
        let mut pipe = std::fs::OpenOptions::new().read(true).write(true).open(&endpoint.0)?;
        pipe.write_all(&line)?;
        let (sender, receiver) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let _ = sender.send(read_answer(&mut pipe));
        });
        receiver.recv_timeout(ANSWER_WAIT).map_err(|_| std::io::Error::from(std::io::ErrorKind::TimedOut))?
    }
}

fn read_answer(stream: &mut impl Read) -> std::io::Result<()> {
    let mut answer = [0u8; 3];
    stream.read_exact(&mut answer)?;
    if answer == ANSWER { Ok(()) } else { Err(std::io::Error::other("the running app gave another answer")) }
}

/// What the running app does with a message.
pub type Handler = Arc<dyn Fn(Message) + Send + Sync>;

/// The listener of the running app (spawn it on the async runtime).
pub async fn serve(endpoint: Endpoint, handler: Handler) {
    if let Err(error) = listen(&endpoint, handler).await {
        tracing::warn!(%error, "a second start cannot reach this app");
    }
}

#[cfg(not(windows))]
fn bind(endpoint: &Endpoint) -> std::io::Result<(tokio::net::UnixListener, u32)> {
    use std::os::unix::fs::{MetadataExt, PermissionsExt};
    // This process has the lock, so a file that is there is left from an app that ended.
    let _ = std::fs::remove_file(&endpoint.0);
    let listener = tokio::net::UnixListener::bind(&endpoint.0)?;
    std::fs::set_permissions(&endpoint.0, std::fs::Permissions::from_mode(0o600))?;
    let uid = std::fs::metadata(&endpoint.0)?.uid();
    Ok((listener, uid))
}

#[cfg(not(windows))]
async fn listen(endpoint: &Endpoint, handler: Handler) -> std::io::Result<()> {
    let (mut listener, mut uid) = bind(endpoint)?;
    loop {
        let Ok(accepted) = tokio::time::timeout(SOCKET_CHECK, listener.accept()).await else {
            if !Path::new(&endpoint.0).exists() {
                match bind(endpoint) {
                    Ok(bound) => (listener, uid) = bound,
                    Err(error) => tracing::warn!(%error, "a second start cannot reach this app now"),
                }
            }
            continue;
        };
        let (stream, _) = accepted?;
        // Only a start of the same user.
        if stream.peer_cred().map(|peer| peer.uid()).ok() != Some(uid) {
            continue;
        }
        tokio::spawn(answer(stream, Arc::clone(&handler)));
    }
}

#[cfg(windows)]
async fn listen(endpoint: &Endpoint, handler: Handler) -> std::io::Result<()> {
    use tokio::net::windows::named_pipe::ServerOptions;
    let mut server = ServerOptions::new().first_pipe_instance(true).reject_remote_clients(true).create(&endpoint.0)?;
    loop {
        server.connect().await?;
        let connected = std::mem::replace(&mut server, ServerOptions::new().reject_remote_clients(true).create(&endpoint.0)?);
        tokio::spawn(answer(connected, Arc::clone(&handler)));
    }
}

async fn answer<S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin>(stream: S, handler: Handler) {
    use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt};
    let (reader, mut writer) = tokio::io::split(stream);
    let mut reader = tokio::io::BufReader::new(reader.take(MAX_MESSAGE));
    let mut line = String::new();
    let read = tokio::time::timeout(ANSWER_WAIT, reader.read_line(&mut line)).await;
    let Ok(Ok(_)) = read else { return };
    let Ok(message) = serde_json::from_str::<Message>(&line) else {
        tracing::warn!("a second start sent a request that is not valid");
        return;
    };
    handler(message);
    let _ = writer.write_all(ANSWER).await;
    let _ = writer.flush().await;
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;

    fn message(link: &str) -> Message {
        Message { argv: vec!["codebot".into(), link.into()], cwd: "/".into(), version: None }
    }

    #[test]
    fn one_start_per_data_folder_and_the_second_gives_its_arguments() {
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let first = tempfile::tempdir().unwrap();
        let other = tempfile::tempdir().unwrap();
        let Claim::Owner(owner) = claim(first.path(), &message("a"), Duration::ZERO) else { panic!("the first start runs") };
        // Another data folder runs side by side.
        let Claim::Owner(other_owner) = claim(other.path(), &message("b"), Duration::ZERO) else { panic!("another folder runs") };
        assert_ne!(owner.endpoint(), other_owner.endpoint());
        let (sender, receiver) = mpsc::channel();
        let sender = Mutex::new(sender);
        let handler: Handler = Arc::new(move |message| sender.lock().unwrap().send(message).unwrap());
        let task = runtime.spawn(serve(owner.endpoint().clone(), handler));
        let forwarded = claim(first.path(), &message("codebot://invite/x"), Duration::from_secs(5));
        assert!(matches!(forwarded, Claim::Forwarded));
        assert_eq!(receiver.recv_timeout(Duration::from_secs(5)).unwrap(), message("codebot://invite/x"));
        #[cfg(unix)]
        assert_eq!(owner_pid(first.path()), Some(std::process::id()));
        task.abort();
        // The lock goes with its owner; then the next start runs.
        remove_endpoint(owner.endpoint());
        drop(owner);
        assert!(matches!(claim(first.path(), &message("c"), Duration::from_secs(5)), Claim::Owner(_)));
    }

    #[cfg(unix)]
    #[test]
    fn a_socket_that_the_system_cleaned_up_comes_back() {
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let folder = tempfile::tempdir().unwrap();
        let Claim::Owner(owner) = claim(folder.path(), &message("a"), Duration::ZERO) else { panic!() };
        let handler: Handler = Arc::new(|_| {});
        let task = runtime.spawn(serve(owner.endpoint().clone(), handler));
        assert!(matches!(claim(folder.path(), &message("b"), Duration::from_secs(5)), Claim::Forwarded));
        remove_endpoint(owner.endpoint());
        assert!(matches!(claim(folder.path(), &message("c"), Duration::from_secs(5)), Claim::Forwarded));
        task.abort();
        remove_endpoint(owner.endpoint());
    }

    #[test]
    fn a_running_app_that_does_not_answer_ends_the_wait() {
        let folder = tempfile::tempdir().unwrap();
        let Claim::Owner(owner) = claim(folder.path(), &message("a"), Duration::ZERO) else { panic!() };
        let start = Instant::now();
        assert!(matches!(claim(folder.path(), &message("b"), Duration::from_millis(300)), Claim::Unanswered));
        assert!(start.elapsed() >= Duration::from_millis(300));
        drop(owner);
    }

    #[test]
    fn the_texts_and_names_follow_electron() {
        assert_eq!(exit_message(Some(42)), "Another CodeBot (process 42) uses this data folder. This start sends its request to that CodeBot and stops.");
        assert_eq!(exit_message(None), "Another CodeBot uses this data folder. This start sends its request to that CodeBot and stops.");
        let source = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/../../src/main/single-instance-owner.ts")).unwrap();
        assert!(source.contains("const owner = ownerPid === null ? \"Another CodeBot\" : `Another CodeBot (process ${ownerPid})`;"));
        assert!(source.contains("return `${owner} uses this data folder. This start sends its request to that CodeBot and stops.`;"));
        assert_eq!(hash(""), 0xcbf2_9ce4_8422_2325);
        assert_eq!(hash("a"), 0xaf63_dc4c_8601_ec8c);
        #[cfg(unix)]
        assert!(endpoint_for(Path::new("/x")).0.len() < 104, "a Unix socket path has at most 104 bytes on macOS");
    }
}
