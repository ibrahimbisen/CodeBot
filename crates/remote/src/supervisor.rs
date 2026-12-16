//! Computer Use driver supervision: the Rust side of `CuaDriverRuntime` in cua-driver-runtime.ts. Starts `serve --socket`,
//! waits for the socket, publishes `ComputerUseState` after each permission read, restarts the check with backoff after the
//! driver dies (keep-alive loop), stops orphans left by a previous run. Providers connect to the action tap (`tap.rs`, the port of
//! `cua-driver-action-tap.ts`) in front of the driver socket; when the tap cannot listen they use the driver socket directly.

use crate::cua::{self, Endpoint};
use crate::mcp::{PermissionRead, PermissionReader};
use crate::permissions::{ComputerUseState, ComputerUseStatus, MacPermissionId, error_state, initial_state, required_permissions};
use crate::process::{ProcEvent, SpawnSpec, Spawner, Supervised};
use crate::tap::{ActionTap, Compactor, ObservedAction, ObservedPointer, TapEvent, TapShared};
use serde::Serialize;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex as StdMutex};
use std::time::{Duration, Instant};
use tokio::io::AsyncWriteExt;
use tokio::sync::{Mutex, mpsc};
use tokio::task::JoinHandle;

pub const COMPUTER_USE_MCP_SERVER_ID: &str = "codebot-computer-use";
pub const COMPUTER_USE_MCP_SERVER_NAME: &str = "computer_use";

#[derive(Clone)]
pub struct Options {
    pub executable: Option<PathBuf>,
    /// `resolveExecutable`: finds the driver again at each check while there is none (a driver installed later, and
    /// "Try again" in the settings). `None` keeps `executable` as it is.
    pub resolve_executable: Option<Arc<dyn Fn() -> Option<PathBuf> + Send + Sync>>,
    pub command_alias: Option<PathBuf>,
    pub endpoint: Endpoint,
    pub supported: bool,
    pub host_bundle_id: String,
    pub platform: String,
    /// Display environment of the agent (TS `agentDisplayEnvironment`), added to the parent environment.
    pub extra_env: HashMap<String, String>,
    pub ready_timeout: Duration,
    pub poll: Duration,
    pub orphan_stop_timeout: Duration,
    pub recheck_delays: Vec<Duration>,
    pub recheck_stable: Duration,
    pub stop_grace: Duration,
    /// Force `delivery_mode: foreground` in the tap (Linux without a separate agent display).
    pub foreground_input: bool,
    /// PNG to JPEG for big screenshots; `ImageCompactor` by default (TS `compactScreenshot`), `None` leaves PNG.
    pub compactor: Option<Arc<dyn Compactor>>,
}

impl Options {
    pub fn new(executable: Option<PathBuf>, endpoint: Endpoint, platform: &str, supported: bool, host_bundle_id: &str) -> Self {
        Self {
            executable,
            resolve_executable: None,
            command_alias: None,
            endpoint,
            supported,
            host_bundle_id: host_bundle_id.to_string(),
            platform: platform.to_string(),
            extra_env: HashMap::new(),
            ready_timeout: Duration::from_millis(cua::READY_TIMEOUT_MS),
            poll: Duration::from_millis(cua::READY_POLL_MS),
            orphan_stop_timeout: Duration::from_millis(2_000),
            recheck_delays: cua::RECHECK_DELAYS_MS.iter().map(|m| Duration::from_millis(*m)).collect(),
            recheck_stable: Duration::from_millis(cua::RECHECK_STABLE_MS),
            stop_grace: Duration::from_millis(3_000),
            foreground_input: false,
            compactor: Some(Arc::new(crate::compact::ImageCompactor)),
        }
    }
}

/// Same JSON as `McpServerConfig` in the contracts package (stdio transport).
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct McpServer {
    pub id: String,
    pub name: String,
    pub transport: String,
    pub enabled: bool,
    pub command: String,
    pub args: Vec<String>,
    pub env: Vec<KeyValue>,
    pub env_passthrough: Vec<String>,
    pub working_directory: String,
    pub url: String,
    pub headers: Vec<KeyValue>,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct KeyValue {
    pub key: String,
    pub value: String,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Event {
    State(ComputerUseState),
    /// The MCP server providers should use changed (`None`: no server any more).
    McpServer(Option<McpServer>),
    Diagnostic(String),
    /// The driver process started (`true`) or ended (`false`), with the MCP server config while it runs.
    Running { running: bool, config: Option<McpServer> },
    /// A tool call passed the tap.
    ToolCall,
    Action(Option<ObservedAction>),
    Pointer(Option<ObservedPointer>),
}

struct Running {
    sup: Supervised,
    generation: u64,
}

struct Data {
    child: Option<Running>,
    generation: u64,
    command: Option<PathBuf>,
    state: ComputerUseState,
    executable: Option<PathBuf>,
    wayland_input_refused: bool,
    restart_required: bool,
    permissions_read: bool,
    recheck: Option<JoinHandle<()>>,
    recheck_attempt: usize,
    ready_since: Option<Instant>,
    announced: String,
    quiet: bool,
}

struct Inner {
    opts: Options,
    reader: Arc<dyn PermissionReader>,
    spawner: Arc<dyn Spawner>,
    events: mpsc::Sender<Event>,
    data: StdMutex<Data>,
    checks: Mutex<()>,
    lifecycle: Mutex<()>,
    quitting: Arc<AtomicBool>,
    tap: ActionTap,
}

#[derive(Clone)]
pub struct Supervisor {
    inner: Arc<Inner>,
}

impl Supervisor {
    pub fn new(opts: Options, spawner: Arc<dyn Spawner>, reader: Arc<dyn PermissionReader>, events: mpsc::Sender<Event>, quitting: Arc<AtomicBool>) -> Self {
        let state = initial_state(&opts.platform, opts.supported, opts.executable.is_some());
        let executable = opts.executable.clone();
        let data = Data {
            child: None,
            generation: 0,
            command: None,
            state,
            executable,
            wayland_input_refused: false,
            restart_required: false,
            permissions_read: false,
            recheck: None,
            recheck_attempt: 0,
            ready_since: None,
            announced: String::new(),
            quiet: false,
        };
        let shared = TapShared::new(opts.foreground_input, opts.compactor.clone(), Arc::new(crate::tap::system_now));
        let (tap_tx, mut tap_rx) = mpsc::unbounded_channel::<TapEvent>();
        shared.set_events(Some(tap_tx));
        let inner = Arc::new(Inner { opts, reader, spawner, events, data: StdMutex::new(data), checks: Mutex::new(()), lifecycle: Mutex::new(()), quitting, tap: ActionTap::new(shared) });
        // Tap observations become supervisor events; the task ends when the supervisor is gone.
        let weak = Arc::downgrade(&inner);
        tokio::spawn(async move {
            while let Some(event) = tap_rx.recv().await {
                let Some(inner) = weak.upgrade() else { break };
                let this = Supervisor { inner };
                match event {
                    TapEvent::ToolCall => {
                        let _ = this.inner.events.send(Event::ToolCall).await;
                    }
                    TapEvent::Action(action) => {
                        let _ = this.inner.events.send(Event::Action(action)).await;
                    }
                    TapEvent::Pointer(pointer) => {
                        let _ = this.inner.events.send(Event::Pointer(pointer)).await;
                    }
                    TapEvent::AccessibilityRefused => this.require_restart().await,
                }
            }
        });
        Self { inner }
    }

    /// Where providers connect: the tap while it listens, else the driver socket.
    pub fn tap_address(&self) -> String {
        self.inner.tap.address().unwrap_or_else(|| self.socket_path())
    }

    pub fn last_action(&self, max_age_ms: f64) -> Option<ObservedAction> {
        self.inner.tap.last_action(max_age_ms)
    }

    pub fn last_pointer(&self, max_age_ms: f64) -> Option<ObservedPointer> {
        self.inner.tap.last_pointer(max_age_ms)
    }

    fn data(&self) -> std::sync::MutexGuard<'_, Data> {
        self.inner.data.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    pub fn last_state(&self) -> ComputerUseState {
        self.data().state.clone()
    }

    pub fn wayland_input_refused(&self) -> bool {
        self.data().wayland_input_refused
    }

    pub fn missing_permissions(&self) -> Vec<MacPermissionId> {
        let d = self.data();
        if !d.permissions_read || d.state.status != ComputerUseStatus::PermissionsRequired {
            return vec![];
        }
        d.state.permissions.iter().filter(|p| !p.granted).map(|p| p.id).collect()
    }

    pub fn running(&self) -> bool {
        self.data().child.as_ref().is_some_and(|c| c.sup.exit().is_none())
    }

    pub fn socket_path(&self) -> String {
        self.inner.opts.endpoint.socket_path()
    }

    pub fn mcp_server_config(&self) -> Option<McpServer> {
        let command = {
            let d = self.data();
            d.command.clone().or_else(|| d.executable.clone())
        }?;
        if !self.running() {
            return None;
        }
        let mut env = vec![KeyValue { key: cua::EMBEDDED_ENV.into(), value: "1".into() }];
        env.extend(cua::VENDOR_CALLS_OFF.iter().map(|(k, v)| KeyValue { key: (*k).into(), value: (*v).into() }));
        let passthrough: &[&str] = if self.inner.opts.platform == "win32" { &["SystemRoot", "windir", "USERPROFILE", "LOCALAPPDATA", "APPDATA", "TEMP", "TMP"] } else { &["HOME", "USER", "TMPDIR"] };
        Some(McpServer {
            id: COMPUTER_USE_MCP_SERVER_ID.into(),
            name: COMPUTER_USE_MCP_SERVER_NAME.into(),
            transport: "stdio".into(),
            enabled: true,
            command: command.to_string_lossy().into_owned(),
            args: cua::mcp_args(&self.tap_address()),
            env,
            env_passthrough: passthrough.iter().map(|s| (*s).to_string()).collect(),
            working_directory: String::new(),
            url: String::new(),
            headers: vec![],
        })
    }

    pub fn mcp_server_for_providers(&self) -> Option<McpServer> {
        if self.data().state.status == ComputerUseStatus::Ready { self.mcp_server_config() } else { None }
    }

    async fn diag(&self, text: impl Into<String>) {
        let _ = self.inner.events.send(Event::Diagnostic(text.into())).await;
    }

    async fn announce_mcp(&self) {
        let config = self.mcp_server_for_providers();
        let key = config.as_ref().map(|c| format!("{} {}", c.command, c.args.join(" "))).unwrap_or_default();
        {
            let mut d = self.data();
            if d.announced == key {
                return;
            }
            d.announced = key;
            if d.quiet || self.inner.quitting.load(Ordering::SeqCst) {
                return;
            }
        }
        let _ = self.inner.events.send(Event::McpServer(config)).await;
    }

    async fn publish(&self, state: ComputerUseState) -> ComputerUseState {
        {
            let mut d = self.data();
            if d.state == state {
                return d.state.clone();
            }
            d.state = state.clone();
            if state.status == ComputerUseStatus::Ready {
                d.ready_since = Some(Instant::now());
            }
        }
        let _ = self.inner.events.send(Event::State(state.clone())).await;
        self.announce_mcp().await;
        state
    }

    // ---- lifecycle ----

    pub async fn start(&self) -> Result<(), String> {
        let _gate = self.inner.lifecycle.lock().await;
        if self.running() {
            return Ok(());
        }
        self.do_start().await?;
        self.announce_mcp().await;
        Ok(())
    }

    pub async fn stop(&self) {
        self.cancel_recheck().await;
        self.stop_driver().await;
    }

    async fn stop_driver(&self) {
        let _gate = self.inner.lifecycle.lock().await;
        self.do_stop().await;
    }

    async fn do_stop(&self) {
        self.inner.tap.close().await;
        let child = self.data().child.take();
        if let Some(running) = child {
            running.sup.stop(self.inner.opts.stop_grace).await;
            let _ = self.inner.events.send(Event::Running { running: false, config: None }).await;
        }
        self.remove_socket().await;
        self.data().announced = String::new();
    }

    async fn remove_socket(&self) {
        if matches!(self.inner.opts.endpoint, Endpoint::UnixSocket { .. }) {
            let _ = tokio::fs::remove_file(self.socket_path()).await;
        }
    }

    async fn do_start(&self) -> Result<(), String> {
        let executable = self.data().executable.clone().ok_or("This computer has no Computer Use driver.")?;
        let socket = self.socket_path();
        if let Endpoint::UnixSocket { directory } = &self.inner.opts.endpoint {
            if let Some(limit) = cua::max_socket_path_length(&self.inner.opts.platform).filter(|limit| socket.len() > *limit) {
                return Err(format!("The Computer Use socket path is {} characters, and this system allows {limit}.", socket.len()));
            }
            prepare_private_directory(Path::new(directory)).await?;
        }
        self.stop_orphan(&socket).await;
        self.remove_socket().await;
        let command = self.link_alias(&executable).await;
        self.data().command = Some(command);
        let tap_listening = self.start_tap(&socket).await;

        let mut env = self.inner.opts.extra_env.clone();
        let wayland_env_set = std::env::var_os("CUA_DRIVER_RS_ENABLE_WAYLAND").is_some();
        let wayland_session = std::env::var("XDG_SESSION_TYPE").is_ok_and(|v| v == "wayland");
        env.extend(cua::daemon_env(&self.inner.opts.platform, &self.inner.opts.host_bundle_id, tap_listening, wayland_session, wayland_env_set));
        let spec = SpawnSpec { program: executable.clone(), args: cua::serve_args(&socket), cwd: executable.parent().map(Path::to_path_buf), env, pipe_stdin: true };
        let (tx, mut rx) = mpsc::channel::<ProcEvent>(256);
        let generation = {
            let mut d = self.data();
            d.generation += 1;
            d.generation
        };
        let sup = match Supervised::start("cua-driver", self.inner.spawner.as_ref(), &spec, tx) {
            Ok(s) => s,
            Err(e) => {
                self.diag(format!("CodeBot: the Computer Use driver could not start. {e}\n")).await;
                return Err(e.to_string());
            }
        };
        self.data().child = Some(Running { sup, generation });
        let config = self.mcp_server_config();
        let _ = self.inner.events.send(Event::Running { running: true, config }).await;
        let this = self.clone();
        tokio::spawn(async move {
            while let Some(event) = rx.recv().await {
                match event {
                    ProcEvent::Output { line, .. } => this.diag(format!("{line}\n")).await,
                    ProcEvent::Exited { code, .. } => {
                        this.on_exit(generation, code).await;
                        break;
                    }
                }
            }
        });
        if let Err(reason) = self.wait_for_socket(&socket).await {
            self.do_stop().await;
            return Err(reason);
        }
        Ok(())
    }

    /// `startTap`: listen in front of the driver socket. A tap that cannot listen is not fatal; providers then use the driver.
    async fn start_tap(&self, socket: &str) -> bool {
        let address = self.inner.opts.endpoint.tap_path();
        self.inner.tap.close().await;
        if matches!(self.inner.opts.endpoint, Endpoint::UnixSocket { .. }) {
            let _ = tokio::fs::remove_file(&address).await;
        }
        match self.inner.tap.listen(socket, &address).await {
            Ok(()) => true,
            Err(reason) => {
                self.diag(format!("CodeBot: the Computer Use tap could not listen. {reason}\n")).await;
                false
            }
        }
    }

    async fn on_exit(&self, generation: u64, code: Option<i32>) {
        {
            let mut d = self.data();
            match &d.child {
                Some(c) if c.generation == generation => d.child = None,
                _ => return,
            }
        }
        let code = code.map_or("unknown".to_string(), |c| c.to_string());
        let _ = self.inner.events.send(Event::Running { running: false, config: None }).await;
        self.diag(format!("CodeBot: the Computer Use driver stopped with code {code}.\n")).await;
        self.announce_mcp().await;
        self.publish(error_state(&self.inner.opts.platform, "status.computerUse.driverStopped")).await;
        self.schedule_recheck();
    }

    async fn wait_for_socket(&self, path: &str) -> Result<(), String> {
        let o = &self.inner.opts;
        let deadline = tokio::time::Instant::now() + o.ready_timeout;
        let mut last = String::new();
        while tokio::time::Instant::now() < deadline {
            if !self.running() {
                return Err(format!("It stopped before it accepted a connection. {last}").trim_end().to_owned());
            }
            match tokio::time::timeout(o.poll.max(Duration::from_millis(50)), crate::daemon::open(path)).await {
                Ok(Ok(_)) => return Ok(()),
                Ok(Err(e)) => last = e.to_string(),
                Err(_) => last = "Socket connection timed out".into(),
            }
            tokio::time::sleep(o.poll).await;
        }
        Err(format!("It did not accept a connection in {} seconds. {last}", o.ready_timeout.as_secs()))
    }

    /// A driver left by a previous run still listens: ask it to shut down and wait for the socket to go away.
    async fn stop_orphan(&self, socket: &str) {
        if !accepts(socket, Some("{\"method\":\"shutdown\"}\n")).await {
            return;
        }
        self.diag("CodeBot: stopping a Computer Use driver that a previous run left running.\n").await;
        let deadline = tokio::time::Instant::now() + self.inner.opts.orphan_stop_timeout;
        while tokio::time::Instant::now() < deadline {
            tokio::time::sleep(self.inner.opts.poll / 4).await;
            if !accepts(socket, None).await {
                return;
            }
        }
        self.diag("CodeBot: the Computer Use driver left by a previous run did not stop.\n").await;
    }

    async fn link_alias(&self, executable: &Path) -> PathBuf {
        let Some(alias) = self.inner.opts.command_alias.clone() else { return executable.to_path_buf() };
        let linked: std::io::Result<()> = async {
            if let Some(parent) = alias.parent() {
                tokio::fs::create_dir_all(parent).await?;
            }
            let _ = tokio::fs::remove_file(&alias).await;
            #[cfg(unix)]
            tokio::fs::symlink(executable, &alias).await?;
            #[cfg(not(unix))]
            tokio::fs::copy(executable, &alias).await?;
            Ok(())
        }
        .await;
        match linked {
            Ok(()) => alias,
            Err(e) => {
                self.diag(format!("CodeBot: the Computer Use driver link could not be written. {e}\n")).await;
                executable.to_path_buf()
            }
        }
    }

    // ---- state check ----

    /// `state()`: start the driver if needed, read permissions, publish. One check at a time.
    pub async fn state(&self) -> ComputerUseState {
        let _one = self.inner.checks.lock().await;
        self.check().await
    }

    fn failed(&self, key: &str, reason: Option<String>) -> ComputerUseState {
        let mut s = error_state(&self.inner.opts.platform, key);
        s.message_args = reason.map(|r| json!({ "reason": r }));
        s
    }

    async fn check(&self) -> ComputerUseState {
        let o = &self.inner.opts;
        if self.data().executable.is_none()
            && let Some(resolve) = o.resolve_executable.as_ref()
            && let Some(found) = resolve()
        {
            self.data().executable = Some(found);
        }
        let has_driver = self.data().executable.is_some();
        if !o.supported || !has_driver {
            return self.publish(initial_state(&o.platform, o.supported, has_driver)).await;
        }
        if let Err(reason) = self.start().await {
            let s = self.failed("status.computerUse.driverNotStarted", Some(reason));
            return self.publish(s).await;
        }
        let Some(config) = self.mcp_server_config() else {
            let s = self.failed("status.computerUse.driverStoppedBeforeAnswer", None);
            return self.publish(s).await;
        };
        let wayland = o.platform == "linux" && std::env::var_os("WAYLAND_DISPLAY").is_some() && wayland_enabled();
        let read: Result<PermissionRead, String> = self.inner.reader.read(Path::new(&config.command), &config.args, &o.platform, wayland).await;
        let read = match read {
            Ok(r) => r,
            Err(reason) => {
                let s = self.failed("status.computerUse.driverNoAnswer", Some(reason));
                return self.publish(s).await;
            }
        };
        let (restart_required, granted) = {
            let mut d = self.data();
            d.permissions_read = true;
            d.wayland_input_refused = read.wayland_input_refused;
            let granted = required_permissions(&o.platform).iter().all(|id| read.permissions.iter().any(|p| p.id == *id && p.granted));
            (d.restart_required, granted)
        };
        let state = crate::permissions::state_from_read(&o.platform, read.permissions, read.wayland_input_refused, restart_required);
        let state = self.publish(state).await;
        if !granted {
            self.stop().await;
        }
        state
    }

    /// `warmUp`: check without announcing; stop the driver again unless it is ready; keep trying after an error.
    pub async fn warm_up(&self) {
        if !self.inner.opts.supported {
            return;
        }
        self.data().quiet = true;
        let state = self.state().await;
        if state.status != ComputerUseStatus::Ready {
            self.stop().await;
        }
        if state.status == ComputerUseStatus::Error {
            self.schedule_recheck();
        }
        self.data().quiet = false;
    }

    /// The tap saw macOS refuse Accessibility (AXError -25211): a restart of the app is needed.
    pub async fn require_restart(&self) {
        let permissions = {
            let mut d = self.data();
            if d.restart_required {
                return;
            }
            d.restart_required = true;
            (d.state.status == ComputerUseStatus::Ready).then(|| d.state.permissions.clone())
        };
        self.diag("CodeBot: macOS refused Accessibility to Computer Use (AXError -25211).\n").await;
        if let Some(permissions) = permissions {
            self.publish(ComputerUseState { status: ComputerUseStatus::RestartRequired, permissions, message: None, message_args: None }).await;
        }
    }

    // ---- keep-alive ----

    fn schedule_recheck(&self) {
        if self.inner.quitting.load(Ordering::SeqCst) {
            return;
        }
        let delay = {
            let mut d = self.data();
            if d.recheck.as_ref().is_some_and(|h| !h.is_finished()) {
                return;
            }
            if d.ready_since.is_some_and(|t| t.elapsed() >= self.inner.opts.recheck_stable) {
                d.recheck_attempt = 0;
                d.ready_since = None;
            }
            let Some(delay) = self.inner.opts.recheck_delays.get(d.recheck_attempt).copied() else { return };
            d.recheck_attempt += 1;
            delay
        };
        let this = self.clone();
        let task = tokio::spawn(async move {
            tokio::time::sleep(delay).await;
            if this.inner.quitting.load(Ordering::SeqCst) {
                return;
            }
            this.data().recheck = None;
            let state = this.state().await;
            if state.status == ComputerUseStatus::Error {
                this.schedule_recheck();
            }
        });
        self.data().recheck = Some(task);
    }

    async fn cancel_recheck(&self) {
        let task = self.data().recheck.take();
        if let Some(task) = task {
            task.abort();
            let _ = task.await;
        }
    }

    /// Stop everything for good (app quit): no more rechecks.
    pub async fn shutdown(&self) {
        self.inner.quitting.store(true, Ordering::SeqCst);
        self.stop().await;
    }

    pub fn snapshot(&self) -> Value {
        json!({
            "state": self.last_state(),
            "running": self.running(),
            "mcpServer": self.mcp_server_for_providers(),
            "mcpConfig": self.mcp_server_config(),
            "missingPermissions": self.missing_permissions(),
            "waylandInputRefused": self.wayland_input_refused(),
            "tapAddress": self.inner.tap.address(),
        })
    }
}

fn wayland_enabled() -> bool {
    let explicit = std::env::var("CUA_DRIVER_RS_ENABLE_WAYLAND").ok();
    let flag = explicit.unwrap_or_else(|| if std::env::var("XDG_SESSION_TYPE").is_ok_and(|v| v == "wayland") { "1".into() } else { String::new() });
    let flag = flag.trim().to_lowercase();
    !flag.is_empty() && flag != "0" && flag != "false"
}

async fn accepts(path: &str, message: Option<&str>) -> bool {
    let attempt = async {
        let mut stream = crate::daemon::open(path).await.ok()?;
        if let Some(m) = message {
            stream.write_all(m.as_bytes()).await.ok()?;
        }
        let _ = stream.shutdown().await;
        Some(())
    };
    tokio::time::timeout(Duration::from_millis(cua::READY_POLL_MS), attempt).await.ok().flatten().is_some()
}

/// mkdir 0700, then check it is a real directory nobody else can enter (TS `assertPrivateDirectoryEffect`; the owner check is
/// a write probe, because std has no portable user id).
async fn prepare_private_directory(dir: &Path) -> Result<(), String> {
    let dir = dir.to_path_buf();
    tokio::task::spawn_blocking(move || {
        let mut builder = std::fs::DirBuilder::new();
        builder.recursive(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            builder.mode(0o700);
        }
        builder.create(&dir).map_err(|e| e.to_string())?;
        let meta = std::fs::symlink_metadata(&dir).map_err(|e| e.to_string())?;
        if !meta.is_dir() {
            return Err(format!("The Computer Use socket directory {} is not a directory.", dir.display()));
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            if meta.permissions().mode() & 0o077 != 0 {
                return Err(format!("The Computer Use socket directory {} is open to other users.", dir.display()));
            }
        }
        let probe = dir.join(".probe");
        std::fs::write(&probe, b"").map_err(|_| format!("The Computer Use socket directory {} belongs to another user.", dir.display()))?;
        let _ = std::fs::remove_file(&probe);
        Ok(())
    })
    .await
    .map_err(|e| e.to_string())?
}
