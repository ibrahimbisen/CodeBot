use crate::background_processes::AGENT_PROCESS_VARIABLE;
use crate::providers::confinement::{ProcessConfinement, StatePaths, confine_spawn_target};
#[cfg(not(windows))]
use codebot_bridge::process_tree::descendants;
#[cfg(windows)]
use codebot_bridge::process_tree::{running_tree, stop_now};
use codebot_bridge::{paths, process};
use codebot_providers::process::SpawnTarget;
use regex::Regex;
use serde_json::{Value, json};
use std::collections::{BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, LazyLock, Mutex, MutexGuard, OnceLock, PoisonError};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio::io::{AsyncRead, AsyncReadExt};

pub const CHANGED: &str = "dev-servers:changed";
pub const OUTPUT: &str = "dev-servers:output";

const LOG_LIMIT: usize = 512 * 1024;
const COMMAND_LIMIT: usize = 4_000;
const NAME_LIMIT: usize = 80;
const PAGE_PATH_LIMIT: usize = 2_000;
const READ_CHUNK: usize = 16 * 1024;
const STOP_GRACE: Duration = Duration::from_secs(3);
const STOP_POLL: Duration = Duration::from_millis(100);
const SHUTDOWN_GRACE: Duration = Duration::from_millis(1_500);
const FAST_PORT_CHECKS: u32 = 30;
const FAST_PORT_INTERVAL: Duration = Duration::from_secs(1);
const SLOW_PORT_INTERVAL: Duration = Duration::from_secs(5);
const SETTLED_PORT_CHECKS: u32 = 6;
const PORTLESS_CHECKS: u32 = 120;
const OUTPUT_PORT_INTERVAL: Duration = Duration::from_secs(15);
const QUIET_PORT_INTERVAL: Duration = Duration::from_secs(60);
const PROBE_TIMEOUT: Duration = Duration::from_secs(5);
#[cfg(not(any(windows, target_os = "linux")))]
const PORT_PROBE_TIMEOUT: Duration = Duration::from_secs(12);
const PORT_ANSWER_TIMEOUT: Duration = Duration::from_millis(500);
const ADOPTED_POLL: Duration = Duration::from_millis(500);
const ADOPT_EARLY_MS: u64 = 5_000;
const ADOPT_LATE_MS: u64 = 120_000;
pub const STATE_FILE: &str = "dev-servers.json";

pub type Emit = Arc<dyn Fn(&str, Value) + Send + Sync>;

#[derive(Debug, Clone)]
pub struct Launch {
    pub name: String,
    pub command: String,
    pub cwd: String,
    pub agent_id: Option<String>,
    pub script_id: Option<String>,
    /// The page to open, such as `/server-plan/`. `None` infers it from the command and the folder.
    pub path: Option<String>,
    /// The sandbox of a command that an agent with limits started, also when somebody restarts it.
    pub confinement: Option<ProcessConfinement>,
}

struct Server {
    launch: Launch,
    started_by: Option<String>,
    status: &'static str,
    pid: Option<u32>,
    ports: Vec<u16>,
    known_ports: BTreeSet<u16>,
    log_ports: BTreeSet<u16>,
    news: PortNews,
    lsof_works: bool,
    started_at: u64,
    exit_code: Option<i32>,
    log: String,
    generation: u64,
    stopping: bool,
    /// The page that the open button opens (`None` is `/`).
    path: Option<String>,
    /// Where `path` comes from. A stronger source replaces a weaker one, never the reverse.
    path_source: PathSource,
    /// The root page of the first port was checked for a folder list.
    probed: bool,
}

#[derive(Clone, Copy, Default)]
struct PortNews {
    output: bool,
    new_port: bool,
}

#[derive(Default)]
struct PortWatch {
    checks: u32,
    equal: u32,
    waited: Duration,
    has_ports: bool,
}

impl PortWatch {
    fn tick(&self) -> Duration {
        if self.checks < FAST_PORT_CHECKS { FAST_PORT_INTERVAL } else { SLOW_PORT_INTERVAL }
    }

    fn due(&mut self, news: PortNews) -> bool {
        self.waited += self.tick();
        let settled = if self.has_ports { SETTLED_PORT_CHECKS } else { PORTLESS_CHECKS };
        let quiet = if news.output { OUTPUT_PORT_INTERVAL } else { QUIET_PORT_INTERVAL };
        self.checks < FAST_PORT_CHECKS || news.new_port || self.equal < settled || self.waited >= quiet
    }

    fn checked(&mut self, changed: bool, has_ports: bool) {
        self.checks = self.checks.saturating_add(1);
        self.equal = if changed { 0 } else { self.equal.saturating_add(1) };
        self.waited = Duration::ZERO;
        self.has_ports = has_ports;
    }

    fn failed(&mut self) {
        self.checks = self.checks.saturating_add(1);
        self.equal = 0;
    }
}

#[derive(serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct SavedServer {
    id: String,
    name: String,
    command: String,
    cwd: String,
    agent_id: Option<String>,
    script_id: Option<String>,
    path: Option<String>,
    pinned: bool,
    pid: u32,
    ports: Vec<u16>,
    started_at: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    confinement: Option<ProcessConfinement>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    started_by: Option<String>,
}

/// Where the page of a server comes from, weakest first.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
enum PathSource {
    None,
    /// CodeBot guessed it from the folder or from the folder list of the port.
    Guessed,
    /// A local link in a reply of the agent.
    Linked,
    /// The agent opened the page in the browser.
    Opened,
    /// The agent gave `path` to `dev_server_start`, or the user set it.
    Pinned,
}

impl Server {
    fn running(&self) -> bool {
        matches!(self.status, "starting" | "running")
    }

    fn runs(&self, command: &str, cwd: &str) -> bool {
        self.running() && self.launch.cwd == cwd && self.launch.command == command
    }

    fn info(&self, id: &str) -> Value {
        json!({
            "id": id,
            "name": self.launch.name,
            "command": self.launch.command,
            "cwd": self.launch.cwd,
            "status": self.status,
            "pid": self.pid,
            "ports": self.ports,
            "startedAt": self.started_at,
            "exitCode": self.exit_code,
            "agentId": self.launch.agent_id,
            "scriptId": self.launch.script_id,
            "path": self.path,
        })
    }

    fn append(&mut self, text: &str) {
        self.log.push_str(text);
        if self.log.len() > LOG_LIMIT {
            let mut cut = self.log.len() - LOG_LIMIT;
            while !self.log.is_char_boundary(cut) {
                cut += 1;
            }
            self.log.drain(..cut);
        }
    }
}

#[derive(Default)]
pub struct DevServers {
    servers: Mutex<HashMap<String, Server>>,
    emit: Mutex<Option<Emit>>,
    state_file: Mutex<Option<PathBuf>>,
    /// Called after each change of the list (the Live Activities of the phones listen).
    listeners: Mutex<Vec<Listener>>,
}

type Listener = Arc<dyn Fn() + Send + Sync>;

pub fn dev_servers() -> &'static DevServers {
    static MANAGER: OnceLock<DevServers> = OnceLock::new();
    MANAGER.get_or_init(DevServers::default)
}

fn now_ms() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |time| u64::try_from(time.as_millis()).unwrap_or(u64::MAX))
}

/// The shell command of an agent with limits, in the sandbox of its folders.
fn confined_shell(launch: &Launch, confinement: &ProcessConfinement) -> std::io::Result<std::process::Command> {
    let shell = SpawnTarget { command: "/bin/sh".into(), args: vec!["-c".into(), launch.command.clone()], windows_verbatim: false };
    let target = confine_spawn_target(shell, confinement, &StatePaths::default()).map_err(std::io::Error::other)?;
    let mut command = std::process::Command::new(target.command);
    process::hide_console(&mut command);
    command.args(target.args).current_dir(paths::simplified(Path::new(&launch.cwd)));
    Ok(command)
}

fn within(cwd: &str, folder: &str) -> bool {
    paths::is_inside(Path::new(folder), Path::new(cwd))
}

fn default_name(command: &str) -> String {
    command.split_whitespace().take(3).collect::<Vec<_>>().join(" ")
}

pub fn validate_launch(mut launch: Launch) -> Result<Launch, String> {
    launch.command = launch.command.trim().to_string();
    if launch.command.is_empty() {
        return Err("The command is empty.".into());
    }
    if launch.command.len() > COMMAND_LIMIT {
        return Err(format!("The command is longer than {COMMAND_LIMIT} characters."));
    }
    let folder = Path::new(&launch.cwd);
    if !folder.is_absolute() || !folder.is_dir() {
        return Err(format!("The folder {} does not exist.", launch.cwd));
    }
    launch.name = launch.name.trim().chars().take(NAME_LIMIT).collect();
    if launch.name.is_empty() {
        launch.name = default_name(&launch.command);
    }
    Ok(launch)
}

/// The page part of `raw`: a path such as `server-plan/index.html`, or a full local URL.
/// `Ok(None)` is the root page.
pub fn normalize_page_path(raw: &str) -> Result<Option<String>, String> {
    let raw = raw.trim();
    if raw.is_empty() {
        return Ok(None);
    }
    let page = if raw.contains("://") {
        let url = url::Url::parse(raw).map_err(|_| format!("The page {raw} is not a valid URL."))?;
        let mut page = url.path().to_string();
        if let Some(query) = url.query() {
            page.push('?');
            page.push_str(query);
        }
        if let Some(fragment) = url.fragment() {
            page.push('#');
            page.push_str(fragment);
        }
        page
    } else if raw.starts_with('/') {
        raw.to_string()
    } else {
        format!("/{}", raw.trim_start_matches("./"))
    };
    if page.len() > PAGE_PATH_LIMIT || page.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return Err("The page path is too long or has spaces.".into());
    }
    Ok(Some(page).filter(|page| page != "/"))
}

/// The tokens of `command` without the leading `KEY=value` settings.
fn command_tokens(command: &str) -> Vec<&str> {
    command.split_whitespace().skip_while(|token| token.contains('=') && !token.starts_with('-')).collect()
}

/// Whether `command` serves the files of a folder (`python -m http.server`, `npx serve`, ...).
fn serves_folder(command: &str) -> bool {
    let lower = command.to_lowercase();
    if ["http.server", "simplehttpserver", "http-server", "live-server", "static-server", "php -s"]
        .iter()
        .any(|needle| lower.contains(needle))
    {
        return true;
    }
    let tokens = command_tokens(&lower);
    let mut tokens = tokens.iter().copied();
    let mut first = tokens.next();
    while matches!(first, Some("npx" | "bunx" | "pnpx" | "dlx" | "pnpm" | "yarn" | "-y" | "--yes")) {
        first = tokens.next();
    }
    first.is_some_and(|tool| tool == "serve" || tool.starts_with("serve@"))
}

/// The folder that a `python -m http.server --directory X` command serves.
fn served_root(command: &str, cwd: &Path) -> std::path::PathBuf {
    let tokens = command_tokens(command);
    tokens
        .windows(2)
        .find(|pair| matches!(pair[0], "--directory" | "-d"))
        .map(|pair| pair[1].trim_matches(['"', '\'']))
        .or_else(|| tokens.iter().find_map(|token| token.strip_prefix("--directory=")))
        .map_or_else(|| cwd.to_path_buf(), |folder| cwd.join(folder))
}

fn slug(text: &str) -> String {
    let mut slug = String::new();
    for c in text.chars() {
        if c.is_alphanumeric() {
            slug.extend(c.to_lowercase());
        } else if !slug.ends_with('-') {
            slug.push('-');
        }
    }
    slug.trim_matches('-').to_string()
}

/// How well the folder `page` matches the server: a folder named in the command
/// (`python3 server-plan/serve.py`), else the folder whose name is in the server name.
fn page_score(page: &str, launch: &Launch) -> usize {
    let lower = launch.command.to_lowercase();
    let wanted = page.to_lowercase();
    let in_command = command_tokens(&lower).iter().any(|token| {
        let token = token.trim_matches(['"', '\'']).trim_start_matches("./");
        token.split('/').next() == Some(wanted.as_str()) && token.len() > wanted.len()
    });
    if in_command {
        return 10_000;
    }
    let name = slug(&launch.name);
    let page = slug(page);
    if page.is_empty() || name.is_empty() {
        return 0;
    }
    if name == page || name.starts_with(&format!("{page}-")) || name.contains(&page) {
        return 1_000 + page.len();
    }
    let words: HashSet<&str> = name.split('-').filter(|word| word.len() > 1).collect();
    page.split('-').filter(|word| words.contains(word)).count()
}

/// The best of the subfolders `pages` (each has an index page): the only one, the one that the
/// command or the server name points to, else the one whose `index.html` changed last.
fn pick_page(mut pages: Vec<String>, launch: &Launch, root: &Path) -> Option<String> {
    pages.sort();
    pages.dedup();
    if pages.len() <= 1 {
        return pages.pop();
    }
    let mut scored: Vec<(usize, &String)> = pages.iter().map(|page| (page_score(page, launch), page)).collect();
    scored.sort_by_key(|entry| std::cmp::Reverse(entry.0));
    if scored[0].0 > 0 && scored[0].0 > scored[1].0 {
        return Some(scored[0].1.clone());
    }
    let best = scored[0].0;
    let modified = |page: &String| {
        ["index.html", "index.htm"]
            .iter()
            .find_map(|file| std::fs::metadata(root.join(page).join(file)).and_then(|meta| meta.modified()).ok())
            .unwrap_or(UNIX_EPOCH)
    };
    scored
        .iter()
        .filter(|(score, _)| *score == best)
        .max_by_key(|(_, page)| modified(page))
        .map(|(_, page)| (*page).clone())
}

/// The page of a server that serves a folder without its own `index.html`: the best subfolder
/// with an `index.html` (see [`pick_page`]), else the one `.html` file. `any_command` also guesses
/// for a command that is not a known folder server (its root page is a folder list).
pub fn guess_page_path(launch: &Launch, any_command: bool) -> Option<String> {
    if !any_command && !serves_folder(&launch.command) {
        return None;
    }
    let root = served_root(&launch.command, Path::new(&launch.cwd));
    if root.join("index.html").is_file() || root.join("index.htm").is_file() {
        return None;
    }
    let entries: Vec<std::fs::DirEntry> = std::fs::read_dir(&root).ok()?.flatten().take(500).collect();
    let visible = |entry: &std::fs::DirEntry| !entry.file_name().to_string_lossy().starts_with('.');
    let pages: Vec<String> = entries
        .iter()
        .filter(|entry| {
            visible(entry) && (entry.path().join("index.html").is_file() || entry.path().join("index.htm").is_file())
        })
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .collect();
    if let Some(folder) = pick_page(pages, launch, &root) {
        return Some(format!("/{folder}/"));
    }
    let mut files = entries.iter().filter(|entry| {
        visible(entry)
            && entry.path().is_file()
            && entry.path().extension().is_some_and(|extension| extension.eq_ignore_ascii_case("html"))
    });
    let file = files.next()?;
    if files.next().is_some() {
        return None;
    }
    Some(format!("/{}", file.file_name().to_string_lossy()))
}

const PAGE_PROBE_TIMEOUT: Duration = Duration::from_secs(2);
const PROBE_LIMIT: usize = 256 * 1024;
const PROBE_FOLDERS: usize = 24;

/// `GET path` on the local `port`: the status code and the start of the body.
async fn http_get(port: u16, path: &str) -> Option<(u16, String)> {
    use tokio::io::AsyncWriteExt;
    let exchange = async {
        let mut stream = tokio::net::TcpStream::connect(("127.0.0.1", port)).await.ok()?;
        let request = format!("GET {path} HTTP/1.0\r\nHost: localhost:{port}\r\nAccept: text/html\r\nConnection: close\r\n\r\n");
        stream.write_all(request.as_bytes()).await.ok()?;
        let mut answer = Vec::new();
        let mut buffer = vec![0_u8; READ_CHUNK];
        while answer.len() < PROBE_LIMIT {
            match stream.read(&mut buffer).await {
                Ok(0) | Err(_) => break,
                Ok(read) => answer.extend_from_slice(&buffer[..read]),
            }
        }
        let text = String::from_utf8_lossy(&answer).into_owned();
        let status = text.split_whitespace().nth(1)?.parse().ok()?;
        let body = text.split_once("\r\n\r\n").map_or_else(String::new, |(_, body)| body.to_string());
        Some((status, body))
    };
    tokio::time::timeout(PAGE_PROBE_TIMEOUT, exchange).await.ok().flatten()
}

/// Whether `body` is a generated folder list (Python `http.server`, `serve`, `http-server`, ...).
fn is_folder_list(body: &str) -> bool {
    let head: String = body.chars().take(4_000).collect::<String>().to_lowercase();
    ["directory listing for", "<title>index of", "<title>files within", "<title>listing directory"]
        .iter()
        .any(|marker| head.contains(marker))
}

static FOLDER_LINK: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#"(?i)href\s*=\s*["']([^"'?#]+/)["']"#).expect("folder link pattern"));

/// The page of a server whose root page on `port` is a folder list: the best listed subfolder
/// that has its own page. `None` when the root is a real page.
async fn probe_page_path(launch: &Launch, port: u16) -> Option<String> {
    let (status, body) = http_get(port, "/").await?;
    if status != 200 || !is_folder_list(&body) {
        return None;
    }
    if let Some(page) = guess_page_path(launch, true) {
        return Some(page);
    }
    let mut folders: Vec<String> = Vec::new();
    for link in FOLDER_LINK.captures_iter(&body) {
        let name = link[1].trim_start_matches('/').trim_end_matches('/');
        if name.is_empty() || name.starts_with('.') || name.contains('/') || name.contains(':') {
            continue;
        }
        let name = percent_encoding::percent_decode_str(name).decode_utf8_lossy().into_owned();
        if !folders.contains(&name) {
            folders.push(name);
        }
        if folders.len() >= PROBE_FOLDERS {
            break;
        }
    }
    let mut pages = Vec::new();
    for folder in folders {
        let encoded = percent_encoding::utf8_percent_encode(&folder, percent_encoding::NON_ALPHANUMERIC).to_string();
        if let Some((200, body)) = http_get(port, &format!("/{encoded}/")).await
            && !is_folder_list(&body)
        {
            pages.push(folder);
        }
    }
    let root = served_root(&launch.command, Path::new(&launch.cwd));
    pick_page(pages, launch, &root)
        .map(|folder| format!("/{}/", percent_encoding::utf8_percent_encode(&folder, percent_encoding::NON_ALPHANUMERIC)))
}

static LOCAL_LINK: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"(?i)\bhttps?://(?:localhost|127\.0\.0\.1|0\.0\.0\.0|\[::1\])(?::\d{1,5})?/[^\s<>"'`)\]]*"#)
        .expect("local link pattern")
});

/// The local page links in `text`, such as `http://localhost:8765/server-plan/`.
pub fn local_links(text: &str) -> Vec<String> {
    LOCAL_LINK
        .find_iter(text)
        .map(|found| found.as_str().trim_end_matches(['.', ',', ';', ':', '!', '?', '*', '_']).to_string())
        .collect()
}

static URL_PORT: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)https?://(?:localhost|127\.0\.0\.1|0\.0\.0\.0|\[::1?\]|[a-z0-9.-]+\.local)?:(\d{2,5})\b")
        .expect("URL port pattern")
});

static ANSI: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\x1b\[[0-9;?]*[ -/]*[@-~]").expect("ANSI pattern"));

fn ports_in_text(text: &str) -> Vec<u16> {
    let plain = ANSI.replace_all(text, "");
    URL_PORT
        .captures_iter(&plain)
        .filter_map(|captures| captures.get(1)?.as_str().parse::<u16>().ok())
        .filter(|port| *port > 0)
        .collect()
}

fn complete_utf8_len(bytes: &[u8]) -> usize {
    let len = bytes.len();
    for back in 1..=len.min(3) {
        let byte = bytes[len - back];
        if byte & 0b1100_0000 == 0b1000_0000 {
            continue;
        }
        let needed = match byte {
            b if b & 0b1110_0000 == 0b1100_0000 => 2,
            b if b & 0b1111_0000 == 0b1110_0000 => 3,
            b if b & 0b1111_1000 == 0b1111_0000 => 4,
            _ => 1,
        };
        return if needed > back { len - back } else { len };
    }
    len
}

impl DevServers {
    fn lock(&self) -> MutexGuard<'_, HashMap<String, Server>> {
        self.servers.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub fn set_emitter(&self, emit: Emit) {
        *self.emit.lock().unwrap_or_else(PoisonError::into_inner) = Some(emit);
    }

    fn emit(&self, event: &str, value: Value) {
        let emit = self.emit.lock().unwrap_or_else(PoisonError::into_inner).clone();
        if let Some(emit) = emit {
            emit(event, value);
        }
    }

    /// Calls `listener` after each change of a server (start, stop, status or port). It must return fast.
    pub fn on_changed(&self, listener: Listener) {
        self.listeners.lock().unwrap_or_else(PoisonError::into_inner).push(listener);
    }

    fn changed(&self) {
        let servers = self.list(None);
        self.emit(CHANGED, json!({ "servers": servers }));
        self.save();
        let listeners: Vec<Listener> = self.listeners.lock().unwrap_or_else(PoisonError::into_inner).clone();
        for listener in listeners {
            listener();
        }
    }

    fn saved_servers(&self) -> Vec<SavedServer> {
        let servers = self.lock();
        let mut saved: Vec<SavedServer> = servers
            .iter()
            .filter(|(_, server)| server.running() && !server.stopping)
            .filter_map(|(id, server)| {
                Some(SavedServer {
                    id: id.clone(),
                    name: server.launch.name.clone(),
                    command: server.launch.command.clone(),
                    cwd: server.launch.cwd.clone(),
                    agent_id: server.launch.agent_id.clone(),
                    script_id: server.launch.script_id.clone(),
                    path: server.path.clone(),
                    pinned: server.path_source == PathSource::Pinned,
                    pid: server.pid?,
                    ports: server.ports.clone(),
                    started_at: server.started_at,
                    confinement: server.launch.confinement.clone(),
                    started_by: server.started_by.clone(),
                })
            })
            .collect();
        saved.sort_by(|a, b| a.started_at.cmp(&b.started_at).then_with(|| a.id.cmp(&b.id)));
        saved
    }

    fn save(&self) {
        let Some(file) = self.state_file.lock().unwrap_or_else(PoisonError::into_inner).clone() else { return };
        let saved = self.saved_servers();
        let result = if saved.is_empty() {
            match std::fs::remove_file(&file) {
                Err(error) if error.kind() != std::io::ErrorKind::NotFound => Err(error),
                _ => Ok(()),
            }
        } else {
            serde_json::to_vec_pretty(&saved).map_err(std::io::Error::other).and_then(|bytes| {
                let temporary = file.with_extension(format!("json.{}.tmp", std::process::id()));
                std::fs::write(&temporary, bytes)?;
                std::fs::rename(&temporary, &file)
            })
        };
        if let Err(error) = result {
            tracing::warn!(%error, "The list of the running dev servers could not be saved.");
        }
    }

    pub fn restore(&'static self, file: PathBuf) {
        let saved: Vec<SavedServer> = std::fs::read(&file)
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_default();
        *self.state_file.lock().unwrap_or_else(PoisonError::into_inner) = Some(file);
        let Ok(runtime) = tokio::runtime::Handle::try_current() else { return };
        runtime.spawn(async move {
            let mut adopted = Vec::new();
            for entry in saved {
                if self.lock().contains_key(&entry.id) || !Path::new(&entry.cwd).is_dir() {
                    continue;
                }
                if !process_started_near(entry.pid, entry.started_at).await {
                    continue;
                }
                let launch = Launch {
                    name: entry.name,
                    command: entry.command,
                    cwd: entry.cwd,
                    agent_id: entry.agent_id,
                    script_id: entry.script_id,
                    path: None,
                    confinement: entry.confinement,
                };
                let path_source = match (&entry.path, entry.pinned) {
                    (None, _) => PathSource::None,
                    (Some(_), true) => PathSource::Pinned,
                    (Some(_), false) => PathSource::Guessed,
                };
                let mut server = Server {
                    launch,
                    started_by: entry.started_by,
                    status: "running",
                    pid: Some(entry.pid),
                    known_ports: entry.ports.iter().copied().collect(),
                    ports: entry.ports,
                    log_ports: BTreeSet::new(),
                    news: PortNews::default(),
                    lsof_works: true,
                    started_at: entry.started_at,
                    exit_code: None,
                    log: String::new(),
                    generation: 0,
                    stopping: false,
                    probed: entry.path.is_some(),
                    path: entry.path,
                    path_source,
                };
                server.append("[CodeBot restarted. This server kept running; its earlier output is not available.]\n");
                self.lock().insert(entry.id.clone(), server);
                adopted.push((entry.id, entry.pid));
            }
            for (id, pid) in adopted {
                let watched = id.clone();
                tokio::spawn(async move { self.watch_ports(&watched, 0, pid).await });
                tokio::spawn(async move { self.watch_adopted(&id, 0, pid).await });
            }
            self.changed();
        });
    }

    async fn watch_adopted(&'static self, id: &str, generation: u64, pid: u32) {
        loop {
            tokio::time::sleep(ADOPTED_POLL).await;
            if !self.is_running(id, generation) {
                return;
            }
            if process_alive(pid) {
                continue;
            }
            if let Some(server) = self.lock().get_mut(id).filter(|server| server.generation == generation) {
                server.status = if server.stopping { "stopped" } else { "exited" };
                server.ports.clear();
                server.append("\n[stopped]\n");
            }
            self.changed();
            return;
        }
    }

    pub fn list(&self, folder: Option<&str>) -> Vec<Value> {
        let servers = self.lock();
        let mut found: Vec<(&String, &Server)> = servers
            .iter()
            .filter(|(_, server)| folder.is_none_or(|folder| within(&server.launch.cwd, folder)))
            .collect();
        found.sort_by(|a, b| a.1.started_at.cmp(&b.1.started_at).then_with(|| a.0.cmp(b.0)));
        found.into_iter().map(|(id, server)| server.info(id)).collect()
    }

    pub fn info(&self, id: &str) -> Option<Value> {
        self.lock().get(id).map(|server| server.info(id))
    }

    pub fn find(&self, id_or_name: &str, folder: Option<&str>) -> Option<String> {
        let servers = self.lock();
        if servers.contains_key(id_or_name) {
            return Some(id_or_name.to_string());
        }
        let wanted = id_or_name.trim().to_lowercase();
        let mut named: Vec<(&String, &Server)> = servers
            .iter()
            .filter(|(_, server)| folder.is_none_or(|folder| within(&server.launch.cwd, folder)))
            .filter(|(_, server)| server.launch.name.to_lowercase() == wanted)
            .collect();
        named.sort_by_key(|(_, server)| (server.running(), server.started_at));
        named.last().map(|(id, _)| (*id).clone())
    }

    pub fn logs(&self, id: &str, max_bytes: Option<usize>) -> Option<String> {
        let servers = self.lock();
        let log = &servers.get(id)?.log;
        let Some(limit) = max_bytes.filter(|limit| *limit < log.len()) else { return Some(log.clone()) };
        let mut cut = log.len() - limit;
        while !log.is_char_boundary(cut) {
            cut += 1;
        }
        Some(log[cut..].to_string())
    }

    /// How a server was started, `None` for an unknown one.
    pub fn launch_of(&self, id: &str) -> Option<Launch> {
        self.lock().get(id).map(|server| server.launch.clone())
    }

    /// Sets the sandbox that the next start of a server gets.
    pub fn confine(&self, id: &str, confinement: Option<ProcessConfinement>) {
        if let Some(server) = self.lock().get_mut(id) {
            server.launch.confinement = confinement;
        }
    }

    /// True when `command` runs in `cwd` already, so that [`DevServers::start`] starts nothing.
    pub fn runs(&self, command: &str, cwd: &str) -> bool {
        self.lock().values().any(|server| server.runs(command, cwd))
    }

    pub fn starters(&self) -> Vec<String> {
        let people: BTreeSet<String> =
            self.lock().values().filter(|server| server.running() && !server.stopping).filter_map(|server| server.started_by.clone()).collect();
        people.into_iter().collect()
    }

    pub fn started_by(&self, person: &str) -> Vec<String> {
        self.lock()
            .iter()
            .filter(|(_, server)| server.running() && server.started_by.as_deref() == Some(person))
            .map(|(id, _)| id.clone())
            .collect()
    }

    pub async fn start(&'static self, launch: Launch) -> Result<Value, String> {
        self.start_for(launch, None).await.map(|(server, _)| server)
    }

    pub async fn start_for(&'static self, launch: Launch, person: Option<String>) -> Result<(Value, bool), String> {
        let launch = validate_launch(launch)?;
        let explicit = launch.path.clone();
        let existing = {
            let mut servers = self.lock();
            servers
                .iter_mut()
                .find(|(_, server)| server.runs(&launch.command, &launch.cwd))
                .map(|(id, server)| {
                    if person.is_none() {
                        server.started_by = None;
                    }
                    if explicit.is_some() {
                        server.path.clone_from(&explicit);
                        server.path_source = PathSource::Pinned;
                    }
                    server.info(id)
                })
        };
        if let Some(existing) = existing {
            if explicit.is_some() {
                self.changed();
            }
            return Ok((existing, false));
        }
        let id = format!("dev-{}", uuid::Uuid::new_v4().simple());
        let (path, path_source) = match explicit {
            Some(path) => (Some(path), PathSource::Pinned),
            None => match guess_page_path(&launch, false) {
                Some(path) => (Some(path), PathSource::Guessed),
                None => (None, PathSource::None),
            },
        };
        self.lock().insert(
            id.clone(),
            Server {
                launch,
                started_by: person,
                status: "starting",
                pid: None,
                ports: Vec::new(),
                known_ports: BTreeSet::new(),
                log_ports: BTreeSet::new(),
                news: PortNews::default(),
                lsof_works: true,
                started_at: now_ms(),
                exit_code: None,
                log: String::new(),
                generation: 0,
                stopping: false,
                path,
                path_source,
                probed: false,
            },
        );
        self.spawn(&id, 0).await;
        self.info(&id).map(|server| (server, true)).ok_or_else(|| "The dev server is gone.".to_string())
    }

    async fn spawn(&'static self, id: &str, generation: u64) {
        let Some(launch) = self.lock().get(id).map(|server| server.launch.clone()) else { return };
        let path = paths::search_path(&crate::providers::cli::login_search_path().await);
        let command = match &launch.confinement {
            Some(confinement) => confined_shell(&launch, confinement),
            None => paths::shell_command(&launch.command, Path::new(&launch.cwd)),
        };
        let mut command = match command {
            Ok(command) => tokio::process::Command::from(command),
            Err(error) => return self.fail_start(id, generation, &error),
        };
        command
            .env(AGENT_PROCESS_VARIABLE, "1")
            .env("BROWSER", "none")
            .env("NO_COLOR", "1")
            .env("FORCE_COLOR", "0")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(false);
        if let Some(path) = path {
            command.env("PATH", path);
        }
        process::leave_out_own_variables(command.as_std_mut());
        // Python holds back the output to a pipe, and on Windows a server's first lines stay unseen.
        #[cfg(windows)]
        command.env("PYTHONUNBUFFERED", "1");
        #[cfg(unix)]
        command.process_group(0);
        let mut child = match command.spawn() {
            Ok(child) => child,
            Err(error) => return self.fail_start(id, generation, &error),
        };
        let pid = child.id();
        if let Some(server) = self.lock().get_mut(id).filter(|server| server.generation == generation) {
            server.pid = pid;
            server.status = "running";
            server.append(&format!("$ {}\n", launch.command));
        }
        self.changed();
        let readers: Vec<tokio::task::JoinHandle<()>> = [
            child.stdout.take().map(|out| Box::new(out) as Box<dyn AsyncRead + Send + Unpin>),
            child.stderr.take().map(|err| Box::new(err) as Box<dyn AsyncRead + Send + Unpin>),
        ]
        .into_iter()
        .flatten()
        .map(|stream| {
            let id = id.to_string();
            tokio::spawn(async move { self.pump(&id, generation, stream).await })
        })
        .collect();
        if let Some(pid) = pid {
            let id = id.to_string();
            tokio::spawn(async move { self.watch_ports(&id, generation, pid).await });
        }
        let id = id.to_string();
        tokio::spawn(async move {
            let status = child.wait().await;
            for reader in readers {
                let _ = tokio::time::timeout(Duration::from_secs(2), reader).await;
            }
            if let Some(server) = self.lock().get_mut(&id).filter(|server| server.generation == generation) {
                let code = status.as_ref().ok().and_then(std::process::ExitStatus::code);
                server.exit_code = code;
                server.status = if server.stopping {
                    "stopped"
                } else if code == Some(0) {
                    "exited"
                } else {
                    "failed"
                };
                server.ports.clear();
                server.append(&match code {
                    Some(code) => format!("\n[exited with code {code}]\n"),
                    None => "\n[stopped]\n".to_string(),
                });
            }
            self.changed();
        });
    }

    fn fail_start(&self, id: &str, generation: u64, error: &std::io::Error) {
        if let Some(server) = self.lock().get_mut(id).filter(|server| server.generation == generation) {
            server.status = "failed";
            server.append(&format!("Could not start: {error}\n"));
        }
        self.changed();
    }

    async fn pump(&'static self, id: &str, generation: u64, mut stream: Box<dyn AsyncRead + Send + Unpin>) {
        let mut buffer = vec![0_u8; READ_CHUNK];
        let mut pending: Vec<u8> = Vec::new();
        loop {
            let read = match stream.read(&mut buffer).await {
                Ok(0) | Err(_) => break,
                Ok(read) => read,
            };
            pending.extend_from_slice(&buffer[..read]);
            let complete = complete_utf8_len(&pending);
            if complete == 0 {
                continue;
            }
            let text = String::from_utf8_lossy(&pending[..complete]).into_owned();
            pending.drain(..complete);
            self.output(id, generation, &text);
        }
        if !pending.is_empty() {
            let text = String::from_utf8_lossy(&pending).into_owned();
            self.output(id, generation, &text);
        }
    }

    fn output(&self, id: &str, generation: u64, text: &str) {
        let plain = ANSI.replace_all(text, "");
        let text = plain.as_ref();
        let mut ports_changed = false;
        {
            let mut servers = self.lock();
            let Some(server) = servers.get_mut(id).filter(|server| server.generation == generation) else { return };
            server.append(text);
            server.news.output = true;
            for port in ports_in_text(text) {
                server.news.new_port |= server.log_ports.insert(port);
                if !server.lsof_works && !server.ports.contains(&port) {
                    server.ports.push(port);
                    server.ports.sort_unstable();
                    ports_changed = true;
                }
            }
        }
        self.emit(OUTPUT, json!({ "id": id, "data": text }));
        if ports_changed {
            self.changed();
        }
    }

    async fn watch_ports(&'static self, id: &str, generation: u64, pid: u32) {
        let mut watch = PortWatch::default();
        loop {
            tokio::time::sleep(watch.tick()).await;
            {
                let mut servers = self.lock();
                let alive = servers
                    .get_mut(id)
                    .filter(|server| server.generation == generation && server.running() && !server.stopping);
                let Some(server) = alive else { return };
                if !watch.due(server.news) {
                    continue;
                }
                server.news = PortNews::default();
            }
            let found = listening_ports(pid).await;
            let guessed = if found.is_none() { self.guessed_ports(id, generation).await } else { Vec::new() };
            let readable = found.is_some();
            let mut changed = false;
            if let Some(server) = self.lock().get_mut(id).filter(|server| server.generation == generation) {
                if !server.running() {
                    return;
                }
                let ports = match found {
                    Some(ports) => {
                        server.lsof_works = true;
                        if !ports.is_empty() {
                            server.known_ports = ports.iter().copied().collect();
                        }
                        ports
                    }
                    None => {
                        if server.lsof_works {
                            tracing::warn!(id, "The ports of a dev server could not be read.");
                        }
                        server.lsof_works = false;
                        server.log_ports.iter().copied().chain(guessed).collect::<BTreeSet<u16>>().into_iter().collect()
                    }
                };
                if ports != server.ports {
                    server.ports = ports;
                    changed = true;
                }
                if readable {
                    watch.checked(changed, !server.ports.is_empty());
                } else {
                    watch.failed();
                }
            }
            if changed {
                self.changed();
            }
            let unprobed = self.lock().get(id).is_some_and(|server| {
                server.generation == generation
                    && !server.probed
                    && server.path_source == PathSource::None
                    && !server.ports.is_empty()
            });
            if unprobed {
                let id = id.to_string();
                tokio::spawn(async move { self.probe(&id, generation).await });
            }
        }
    }

    async fn guessed_ports(&self, id: &str, generation: u64) -> Vec<u16> {
        let known = self.lock().get(id).filter(|server| server.generation == generation).map(|server| server.known_ports.clone());
        answering_ports(known.unwrap_or_default()).await
    }

    fn signal_tree(pid: u32, tree: &[u32], hard: bool) {
        #[cfg(unix)]
        {
            use nix::sys::signal::{Signal, kill, killpg};
            use nix::unistd::Pid;
            let signal = if hard { Signal::SIGKILL } else { Signal::SIGTERM };
            if let Ok(group) = i32::try_from(pid) {
                let _ = killpg(Pid::from_raw(group), signal);
            }
            for member in tree {
                if let Ok(member) = i32::try_from(*member) {
                    let _ = kill(Pid::from_raw(member), signal);
                }
            }
        }
        #[cfg(windows)]
        {
            let _ = hard;
            let programs: Vec<u32> = std::iter::once(pid).chain(tree.iter().copied().filter(|member| *member != pid)).collect();
            stop_now(&programs);
        }
    }

    /// Sets the page of a server (the user edits it). An empty `path` is the root page.
    pub fn set_path(&self, id: &str, path: &str) -> Result<Value, String> {
        let path = normalize_page_path(path)?;
        let info = {
            let mut servers = self.lock();
            let server = servers.get_mut(id).ok_or_else(|| format!("There is no dev server {id}."))?;
            server.path = path;
            server.path_source = PathSource::Pinned;
            server.info(id)
        };
        self.changed();
        Ok(info)
    }

    /// Remembers the page that an agent opened in the browser, such as
    /// `http://localhost:8765/server-plan/`, for the running server on that port.
    pub fn note_opened_url(&self, raw: &str) {
        self.note_page(raw, PathSource::Opened);
    }

    /// Remembers the local pages that an agent linked in a reply, for a running server on
    /// that port that has no better page yet. The first link of each port wins.
    pub fn note_reply_text(&self, text: &str) {
        if !text.contains("://") {
            return;
        }
        let mut seen = HashSet::new();
        for link in local_links(text) {
            let port = url::Url::parse(&link).ok().and_then(|url| url.port_or_known_default());
            if port.is_some_and(|port| seen.insert(port)) {
                self.note_page(&link, PathSource::Linked);
            }
        }
    }

    /// Sets the page of the running servers on the port of the local URL `raw`, when `source`
    /// is at least as strong as the source of their page. The root page (`/`) is no page.
    fn note_page(&self, raw: &str, source: PathSource) {
        let Ok(url) = url::Url::parse(raw.trim()) else {
            return;
        };
        if !matches!(url.scheme(), "http" | "https") {
            return;
        }
        let local = match url.host() {
            Some(url::Host::Domain(host)) => host.eq_ignore_ascii_case("localhost") || host.ends_with(".localhost"),
            Some(url::Host::Ipv4(address)) => address.is_loopback() || address.is_unspecified(),
            Some(url::Host::Ipv6(address)) => address.is_loopback(),
            None => false,
        };
        let Some(port) = url.port_or_known_default().filter(|_| local) else {
            return;
        };
        let Ok(Some(path)) = normalize_page_path(raw) else {
            return;
        };
        let mut changed = false;
        {
            let mut servers = self.lock();
            for server in servers.values_mut() {
                if server.running()
                    && server.path_source < PathSource::Pinned
                    && server.path_source <= source
                    && (server.ports.contains(&port) || server.log_ports.contains(&port))
                {
                    server.path_source = source;
                    if server.path.as_deref() != Some(path.as_str()) {
                        server.path = Some(path.clone());
                        changed = true;
                    }
                }
            }
        }
        if changed {
            self.changed();
        }
    }

    /// Checks once whether the root page of a server without a page is a folder list, and then
    /// guesses its page (the open button must not open a folder list).
    async fn probe(&'static self, id: &str, generation: u64) {
        let target = {
            let mut servers = self.lock();
            let Some(server) = servers.get_mut(id).filter(|server| server.generation == generation) else { return };
            if server.probed || server.path_source != PathSource::None || !server.running() {
                return;
            }
            let Some(port) = server.ports.first().copied() else { return };
            server.probed = true;
            (server.launch.clone(), port)
        };
        let Some(path) = probe_page_path(&target.0, target.1).await else { return };
        let changed = {
            let mut servers = self.lock();
            match servers.get_mut(id).filter(|server| server.generation == generation) {
                Some(server) if server.path_source == PathSource::None => {
                    server.path = Some(path);
                    server.path_source = PathSource::Guessed;
                    true
                }
                _ => false,
            }
        };
        if changed {
            self.changed();
        }
    }

    pub async fn stop(&'static self, id: &str) -> Result<Value, String> {
        let (pid, generation) = {
            let mut servers = self.lock();
            let server = servers.get_mut(id).ok_or_else(|| format!("There is no dev server {id}."))?;
            if !server.running() {
                return Ok(server.info(id));
            }
            server.stopping = true;
            (server.pid, server.generation)
        };
        if let Some(pid) = pid {
            let tree = process_tree(pid).await;
            Self::signal_tree(pid, &tree, false);
            let deadline = tokio::time::Instant::now() + STOP_GRACE;
            while tokio::time::Instant::now() < deadline && self.is_running(id, generation) {
                tokio::time::sleep(STOP_POLL).await;
            }
            if self.is_running(id, generation) {
                Self::signal_tree(pid, &tree, true);
                let deadline = tokio::time::Instant::now() + STOP_GRACE;
                while tokio::time::Instant::now() < deadline && self.is_running(id, generation) {
                    tokio::time::sleep(STOP_POLL).await;
                }
            }
        } else if let Some(server) = self.lock().get_mut(id) {
            server.status = "stopped";
        }
        self.changed();
        self.info(id).ok_or_else(|| "The dev server is gone.".to_string())
    }

    fn is_running(&self, id: &str, generation: u64) -> bool {
        self.lock().get(id).is_some_and(|server| server.generation == generation && server.running())
    }

    pub async fn restart(&'static self, id: &str) -> Result<Value, String> {
        self.restart_for(id, None).await
    }

    pub async fn restart_for(&'static self, id: &str, person: Option<String>) -> Result<Value, String> {
        let known: Option<BTreeSet<u16>> = self.lock().get(id).filter(|server| !server.ports.is_empty()).map(|server| server.ports.iter().copied().collect());
        self.stop(id).await?;
        let generation = {
            let mut servers = self.lock();
            let server = servers.get_mut(id).ok_or_else(|| format!("There is no dev server {id}."))?;
            server.generation += 1;
            server.started_by = person.filter(|_| server.started_by.is_some());
            server.status = "starting";
            server.pid = None;
            server.ports.clear();
            if let Some(known) = known {
                server.known_ports = known;
            }
            server.log_ports.clear();
            server.news = PortNews::default();
            server.exit_code = None;
            server.stopping = false;
            server.probed = false;
            server.started_at = now_ms();
            server.append("\n[restarted]\n");
            server.generation
        };
        self.spawn(id, generation).await;
        self.info(id).ok_or_else(|| "The dev server is gone.".to_string())
    }

    pub async fn remove(&'static self, id: &str) -> Result<(), String> {
        self.stop(id).await?;
        self.lock().remove(id);
        self.changed();
        Ok(())
    }

    pub async fn stop_folder(&'static self, folder: &str) {
        let ids: Vec<String> = self
            .lock()
            .iter()
            .filter(|(_, server)| server.running() && within(&server.launch.cwd, folder))
            .map(|(id, _)| id.clone())
            .collect();
        for id in ids {
            let _ = self.stop(&id).await;
        }
    }

    pub async fn stop_all(&'static self) {
        let running: Vec<(String, u32, u64)> = {
            let mut servers = self.lock();
            servers
                .iter_mut()
                .filter(|(_, server)| server.running())
                .filter_map(|(id, server)| {
                    server.stopping = true;
                    Some((id.clone(), server.pid?, server.generation))
                })
                .collect()
        };
        let mut trees = Vec::new();
        for (_, pid, _) in &running {
            let tree = process_tree(*pid).await;
            Self::signal_tree(*pid, &tree, false);
            trees.push((*pid, tree));
        }
        let deadline = tokio::time::Instant::now() + SHUTDOWN_GRACE;
        while tokio::time::Instant::now() < deadline
            && running.iter().any(|(id, _, generation)| self.is_running(id, *generation))
        {
            tokio::time::sleep(STOP_POLL).await;
        }
        for (pid, tree) in &trees {
            Self::signal_tree(*pid, tree, true);
        }
    }

    pub async fn wait_for_port(&'static self, id: &str, timeout: Duration) -> Option<Value> {
        let deadline = tokio::time::Instant::now() + timeout;
        loop {
            let ready = self.lock().get(id).map(|server| !server.ports.is_empty() || !server.running())?;
            if ready || tokio::time::Instant::now() >= deadline {
                return self.info(id);
            }
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
    }
}

async fn answering_ports(known: BTreeSet<u16>) -> Vec<u16> {
    let mut found = Vec::new();
    for port in known {
        for host in ["127.0.0.1", "::1"] {
            let answer = tokio::time::timeout(PORT_ANSWER_TIMEOUT, tokio::net::TcpStream::connect((host, port))).await;
            if matches!(answer, Ok(Ok(_))) {
                found.push(port);
                break;
            }
        }
    }
    found
}

fn process_alive(pid: u32) -> bool {
    #[cfg(unix)]
    {
        use nix::errno::Errno;
        use nix::sys::signal::kill;
        use nix::unistd::Pid;
        let Ok(raw) = i32::try_from(pid) else { return false };
        matches!(kill(Pid::from_raw(raw), None), Ok(()) | Err(Errno::EPERM))
    }
    #[cfg(not(unix))]
    {
        let _ = pid;
        false
    }
}

fn elapsed_seconds(text: &str) -> Option<u64> {
    let text = text.trim();
    let (days, clock) = match text.split_once('-') {
        Some((days, clock)) => (days.parse::<u64>().ok()?, clock),
        None => (0, text),
    };
    let mut seconds = 0_u64;
    for part in clock.split(':') {
        seconds = seconds.checked_mul(60)?.checked_add(part.parse::<u64>().ok()?)?;
    }
    days.checked_mul(86_400)?.checked_add(seconds)
}

async fn process_started_near(pid: u32, started_at: u64) -> bool {
    if pid == 0 || !process_alive(pid) {
        return false;
    }
    let Some((Some(0), text)) = run_probe("ps", &["-o", "etime=", "-p", &pid.to_string()]).await else {
        return false;
    };
    let Some(elapsed) = elapsed_seconds(&text) else { return false };
    let began = now_ms().saturating_sub(elapsed.saturating_mul(1_000));
    began + ADOPT_EARLY_MS >= started_at && began <= started_at.saturating_add(ADOPT_LATE_MS)
}

async fn run_probe(program: &str, args: &[&str]) -> Option<(Option<i32>, String)> {
    run_probe_within(PROBE_TIMEOUT, program, args).await
}

async fn run_probe_within(limit: Duration, program: &str, args: &[&str]) -> Option<(Option<i32>, String)> {
    let mut command = tokio::process::Command::new(program);
    codebot_bridge::process::hide_console(command.as_std_mut());
    let output = tokio::time::timeout(
        limit,
        command
            .args(args)
            .env("LC_ALL", "C")
            .stdin(Stdio::null())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .output(),
    )
    .await
    .ok()?
    .ok()?;
    Some((output.status.code(), String::from_utf8_lossy(&output.stdout).into_owned()))
}

#[cfg(windows)]
async fn process_tree(root: u32) -> Vec<u32> {
    tokio::task::spawn_blocking(move || running_tree(root)).await.unwrap_or_else(|_| vec![root])
}

#[cfg(not(windows))]
async fn process_tree(root: u32) -> Vec<u32> {
    let Some((_, table)) = run_probe("ps", &PROCESS_TABLE).await else { return vec![root] };
    descendants(root, &process_rows(&table))
}

#[cfg(not(windows))]
const PROCESS_TABLE: [&str; 3] = ["-A", "-o", "pid=,ppid=,pgid="];

#[cfg(not(windows))]
fn process_rows(table: &str) -> Vec<(u32, u32, u32)> {
    table
        .lines()
        .filter_map(|line| {
            let mut parts = line.split_whitespace().map(|part| part.parse::<u32>().ok());
            Some((parts.next()??, parts.next()??, parts.next()??))
        })
        .collect()
}

/// The listening TCP ports of `tree` in the text of `netstat -ano`. A listening row has no peer (`0.0.0.0:0` or
/// `[::]:0`); the word of the state is in the language of Windows, so it is not read.
#[cfg(any(windows, test))]
fn netstat_ports(text: &str, tree: &[u32]) -> Vec<u16> {
    let ports: BTreeSet<u16> = text
        .lines()
        .filter_map(|line| {
            let parts: Vec<&str> = line.split_whitespace().collect();
            let [protocol, local, peer, .., pid] = parts.as_slice() else { return None };
            if *protocol != "TCP" || !matches!(*peer, "0.0.0.0:0" | "[::]:0") || !tree.contains(&pid.parse().ok()?) {
                return None;
            }
            local.rsplit(':').next()?.parse().ok()
        })
        .collect();
    ports.into_iter().collect()
}

#[cfg(windows)]
async fn listening_ports(root: u32) -> Option<Vec<u16>> {
    let tree = process_tree(root).await;
    match run_probe("netstat", &["-ano"]).await? {
        (Some(0), text) => Some(netstat_ports(&text, &tree)),
        _ => None,
    }
}

#[cfg(target_os = "linux")]
async fn listening_ports(root: u32) -> Option<Vec<u16>> {
    let tree = process_tree(root).await;
    tokio::task::spawn_blocking(move || {
        let proc = std::path::Path::new(crate::listeners::PROC);
        let ports: BTreeSet<u16> = tree.into_iter().flat_map(|pid| crate::listeners::ports_of(proc, pid)).collect();
        ports.into_iter().collect()
    })
    .await
    .ok()
}

#[cfg(not(any(windows, target_os = "linux")))]
async fn listening_ports(root: u32) -> Option<Vec<u16>> {
    let (Some(0), table) = run_probe_within(PORT_PROBE_TIMEOUT, "ps", &PROCESS_TABLE).await? else { return None };
    let tree = descendants(root, &process_rows(&table));
    let pids = tree.iter().map(u32::to_string).collect::<Vec<_>>().join(",");
    let (code, text) = run_probe_within(PORT_PROBE_TIMEOUT, "lsof", &["-nP", "-a", "-iTCP", "-sTCP:LISTEN", "-p", &pids, "-Fn"]).await?;
    if !matches!(code, Some(0 | 1)) {
        return None;
    }
    let ports: BTreeSet<u16> = text
        .lines()
        .filter_map(|line| line.strip_prefix('n'))
        .filter_map(|name| name.rsplit(':').next()?.parse::<u16>().ok())
        .collect();
    Some(ports.into_iter().collect())
}

#[cfg(test)]
mod tests {
    use super::{PortNews, PortWatch, ProcessConfinement, SLOW_PORT_INTERVAL, SavedServer};
    use serde_json::json;
    use std::time::Duration;

    fn port_checks(watch: &mut PortWatch, time: Duration, news: PortNews) -> u32 {
        let (mut spent, mut checks) = (Duration::ZERO, 0);
        while spent < time {
            spent += watch.tick();
            if watch.due(news) {
                watch.checked(false, true);
                checks += 1;
            }
        }
        checks
    }

    #[test]
    fn a_quiet_dev_server_gets_few_port_checks() {
        let mut watch = PortWatch::default();
        let quiet = PortNews::default();
        assert_eq!(port_checks(&mut watch, Duration::from_secs(30), quiet), 30);
        assert_eq!(port_checks(&mut watch, Duration::from_secs(600), quiet), 10);
        let busy = PortNews { output: true, new_port: false };
        assert_eq!(port_checks(&mut watch, Duration::from_secs(600), busy), 40);
        assert!(watch.due(PortNews { output: true, new_port: true }));
        watch.checked(true, true);
        assert!(watch.due(quiet));
    }

    #[test]
    fn ports_that_could_not_be_read_are_read_again_soon() {
        let mut watch = PortWatch::default();
        let quiet = PortNews::default();
        assert_eq!(port_checks(&mut watch, Duration::from_secs(30), quiet), 30);
        assert!(!watch.due(quiet), "the ports are settled");
        for _ in 0..20 {
            watch.failed();
            assert!(watch.due(quiet));
            assert_eq!(watch.tick(), SLOW_PORT_INTERVAL);
        }
        assert_eq!(port_checks(&mut watch, Duration::from_secs(60), quiet), 6);
    }

    #[test]
    fn a_dev_server_without_a_port_is_checked_often_at_first() {
        let mut watch = PortWatch::default();
        for _ in 0..100 {
            assert!(watch.due(PortNews::default()));
            watch.checked(false, false);
        }
    }

    #[test]
    fn a_saved_server_keeps_the_sandbox_of_its_agent() {
        let old = json!({ "id": "dev-1", "name": "web", "command": "npm run dev", "cwd": "/shop", "agentId": "a1", "scriptId": null,
            "path": null, "pinned": false, "pid": 7, "ports": [], "startedAt": 1 });
        let mut server: SavedServer = serde_json::from_value(old.clone()).unwrap();
        assert_eq!(server.confinement, None);
        assert_eq!(serde_json::to_value(&server).unwrap(), old);
        let confinement = ProcessConfinement { writable_roots: vec!["/shop".into()], strict: true, ..ProcessConfinement::default() };
        server.confinement = Some(confinement.clone());
        let saved: SavedServer = serde_json::from_value(serde_json::to_value(&server).unwrap()).unwrap();
        assert_eq!(saved.confinement, Some(confinement));
    }

    #[tokio::test]
    async fn a_server_keeps_the_person_who_started_it_from_another_device() {
        let servers: &'static super::DevServers = Box::leak(Box::default());
        let folder = tempfile::tempdir().unwrap();
        let launch = super::Launch {
            name: "web".into(),
            command: if cfg!(windows) { "ping -n 60 127.0.0.1".into() } else { "sleep 60".into() },
            cwd: folder.path().display().to_string(),
            agent_id: None,
            script_id: None,
            path: None,
            confinement: None,
        };
        let (server, new) = servers.start_for(launch.clone(), Some("ada".into())).await.unwrap();
        let id = server["id"].as_str().unwrap().to_string();
        assert!(new);
        assert_eq!((servers.starters(), servers.started_by("ada")), (vec!["ada".to_string()], vec![id.clone()]));
        assert_eq!(serde_json::to_value(servers.saved_servers()).unwrap()[0]["startedBy"], "ada");
        let (_, new) = servers.start_for(launch.clone(), Some("ben".into())).await.unwrap();
        assert!(!new);
        assert_eq!(servers.starters(), ["ada"]);
        servers.start(launch).await.unwrap();
        assert!(servers.starters().is_empty(), "this computer uses the server now");
        servers.restart_for(&id, Some("ben".into())).await.unwrap();
        assert!(servers.starters().is_empty(), "a restart from another device does not take the server");
        servers.stop(&id).await.unwrap();
    }

    #[tokio::test]
    async fn a_known_port_counts_only_while_a_server_answers_on_it() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let open = listener.local_addr().unwrap().port();
        assert_eq!(super::answering_ports([open].into()).await, [open]);
        drop(listener);
        assert!(super::answering_ports([open].into()).await.is_empty());
    }

    #[test]
    fn netstat_rows_give_the_listening_ports_of_the_tree() {
        let text = "\r\n  Proto  Local Address          Foreign Address        State           PID\r\n  \
            TCP    0.0.0.0:8000           0.0.0.0:0              LISTENING       12\r\n  \
            TCP    [::1]:5173             [::]:0                 ABHÖREN         13\r\n  \
            TCP    127.0.0.1:50000        127.0.0.1:8000         ESTABLISHED     12\r\n  \
            TCP    0.0.0.0:445            0.0.0.0:0              LISTENING       4\r\n  \
            UDP    0.0.0.0:5353           *:*                                    12\r\n";
        assert_eq!(super::netstat_ports(text, &[12, 13]), [5173, 8000]);
    }
}
