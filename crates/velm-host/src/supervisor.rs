//! The supervisor: one task that owns velmd and its life cycle. Callers send commands and read the state from a
//! `watch` channel, so a status read never waits for the process.
//!
//! ```text
//! stopped --start--> starting --ready line + health + token check--> ready
//!    ^                  |                                              |
//!    |                  +--fails--> restarting --backoff--> starting   +--exits / health fails--> restarting
//!    +----stop----------+------------------------------------------------+
//! failed: a start that cannot work (velmd missing, bad arguments, refused folder) or too many failures in a row.
//!         The next start request (a call that needs velmd, or restart) tries again.
//! ```
//!
//! Rules kept here:
//! - One writer per folder: the host's folder lock (`velm-host.lock`) is held from the first start until stop or
//!   failure; velmd's own lock answers exit 75, which is retried with backoff.
//! - Restart with backoff (`Timing::backoff`); the count of failures resets after `stable_after` of good running.
//!   An instance that exits with 64 (usage) is not retried.
//! - The port of the last good start is asked for again first; if velmd cannot bind it (exit 1), the same start is
//!   retried at once with a free port.
//! - Every state change is published with the ready connection (port + token) only while velmd is ready.
//! - No start in a guessed folder: while [`Settings::waits_for_app`] is true, a start request is held (state
//!   `starting`, with [`WAITING_FOR_APP`] as the problem) until the app's first `velm:configure`, as the TypeScript
//!   adapter holds renderer calls. Callers wait as usual, up to their own limit.
//! - runtime.json is removed only by the host that holds the folder lock: another app's velmd may own the file.
use std::path::PathBuf;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use serde_json::Value;
use tokio::sync::{mpsc, oneshot, watch};
use tokio::task::JoinHandle;

use crate::error::{Code, Problem};
use crate::files;
use crate::http;
use crate::locate::{self, Found};
use crate::process::{Exit, Instance, LaunchSpec};
use crate::ready::{self, Line, Ready};
use crate::settings::{self, Configure, Settings};
use crate::token;

/// The problem a held start shows until the app gives its folders (`velm:configure`).
pub const WAITING_FOR_APP: &str = "Velm is waiting for the app to give its data folder.";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum State {
    /// `CODEBOT_VELM` is off.
    Disabled,
    /// This OS is not supported.
    Unsupported,
    Stopped,
    Starting,
    Ready,
    /// Waiting before the next try after a failure, or stopping the old instance for a restart on request.
    Restarting,
    Stopping,
    Failed,
}

/// How to reach a ready velmd.
#[derive(Clone, PartialEq, Eq)]
pub struct Connection {
    pub port: u16,
    pub token: String,
    pub pid: u32,
    pub version: Option<String>,
    pub sha: Option<String>,
    pub api: Option<u64>,
    /// Counts the instances that became ready; a new number means a new port and token.
    pub generation: u64,
}

impl Connection {
    pub fn url(&self) -> String {
        format!("http://127.0.0.1:{}", self.port)
    }
}

impl std::fmt::Debug for Connection {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Connection")
            .field("port", &self.port)
            .field("token", &token::REDACTED)
            .field("pid", &self.pid)
            .field("version", &self.version)
            .field("generation", &self.generation)
            .finish_non_exhaustive()
    }
}

/// Everything the status shows. Cheap to clone.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Snapshot {
    pub state: State,
    pub enabled: bool,
    pub supported: bool,
    pub os: String,
    /// Only while `Ready`.
    pub connection: Option<Connection>,
    /// The process id while one runs.
    pub pid: Option<u32>,
    /// Restarts after failures since the last start request.
    pub restarts: u32,
    pub generation: u64,
    /// The last problem; cleared when an instance becomes ready.
    pub problem: Option<Problem>,
    pub binary: Option<Found>,
    pub web: Option<Found>,
    pub data_dir: Option<PathBuf>,
}

impl Snapshot {
    fn initial(settings: &Settings) -> Self {
        let state = if !settings.enabled {
            State::Disabled
        } else if !settings.supported() {
            State::Unsupported
        } else {
            State::Stopped
        };
        Self {
            state,
            enabled: settings.enabled,
            supported: settings.supported(),
            os: settings.os.clone(),
            connection: None,
            pid: None,
            restarts: 0,
            generation: 0,
            problem: None,
            binary: None,
            web: locate::locate_web(settings, &locate::is_web_bundle).ok().flatten(),
            data_dir: settings.effective_data_dir().map(PathBuf::from),
        }
    }

    /// The error a caller gets when this state cannot serve it.
    fn refusal(&self) -> Option<Problem> {
        match self.state {
            State::Disabled => Some(Problem::disabled()),
            State::Unsupported => Some(Problem::unsupported(&self.os)),
            _ => None,
        }
    }
}

enum Command {
    /// Wants velmd running. `done` answers once the state shows the attempt (or that it cannot start).
    Start {
        done: oneshot::Sender<()>,
    },
    Stop {
        done: oneshot::Sender<()>,
    },
    /// Stops the running velmd (if any) and starts a new one, with a fresh count of failures.
    Restart {
        done: oneshot::Sender<()>,
    },
    Configure {
        update: Configure,
        done: oneshot::Sender<Result<(), Problem>>,
    },
    Shutdown {
        done: oneshot::Sender<()>,
    },
}

/// Handle to the supervisor task.
pub struct Supervisor {
    commands: mpsc::Sender<Command>,
    snapshot: watch::Receiver<Snapshot>,
    task: Mutex<Option<JoinHandle<()>>>,
}

impl Supervisor {
    /// Starts the supervisor task (velmd is not started yet). Must be called inside a tokio runtime.
    pub fn spawn(settings: Settings) -> Self {
        let (commands_tx, commands_rx) = mpsc::channel(32);
        let (publish, snapshot) = watch::channel(Snapshot::initial(&settings));
        let actor = Actor {
            settings,
            commands: commands_rx,
            publish,
            lock: None,
            failures: 0,
            held_start: false,
        };
        let task = tokio::spawn(actor.run());
        Self {
            commands: commands_tx,
            snapshot,
            task: Mutex::new(Some(task)),
        }
    }

    pub fn snapshot(&self) -> Snapshot {
        self.snapshot.borrow().clone()
    }

    /// Every state change (the current value is marked as seen).
    pub fn subscribe(&self) -> watch::Receiver<Snapshot> {
        let mut receiver = self.snapshot.clone();
        receiver.mark_unchanged();
        receiver
    }

    /// Asks for velmd to run, without waiting for it.
    pub async fn start(&self) -> Result<(), Problem> {
        let (done, answered) = oneshot::channel();
        self.send(Command::Start { done }).await?;
        answered.await.map_err(|_| Problem::shutting_down())
    }

    /// The connection of a ready velmd; starts it when needed and waits up to `wait`.
    pub async fn ensure_ready(&self, wait: Duration) -> Result<Connection, Problem> {
        {
            let now = self.snapshot.borrow();
            if let (State::Ready, Some(connection)) = (now.state, &now.connection) {
                return Ok(connection.clone());
            }
            if let Some(refusal) = now.refusal() {
                return Err(refusal);
            }
        }
        let mut receiver = self.snapshot.clone();
        self.start().await?;
        wait_for_outcome(&mut receiver, wait).await
    }

    /// Stops velmd (in order) and waits until it has ended. The state becomes `stopped`.
    pub async fn stop(&self) -> Result<(), Problem> {
        let (done, answered) = oneshot::channel();
        self.send(Command::Stop { done }).await?;
        answered.await.map_err(|_| Problem::shutting_down())
    }

    /// Stops velmd if it runs and starts a new one; waits up to `wait` for the outcome and returns the state then.
    pub async fn restart(&self, wait: Duration) -> Result<Snapshot, Problem> {
        let mut receiver = self.snapshot.clone();
        let (done, answered) = oneshot::channel();
        self.send(Command::Restart { done }).await?;
        answered.await.map_err(|_| Problem::shutting_down())?;
        let _ = wait_for_outcome(&mut receiver, wait).await;
        Ok(self.snapshot())
    }

    /// Changes folders and origins. Refused (`VELM_RUNNING`) while velmd runs, unless nothing would change.
    pub async fn configure(&self, update: Configure) -> Result<(), Problem> {
        let (done, answered) = oneshot::channel();
        self.send(Command::Configure { update, done }).await?;
        answered.await.map_err(|_| Problem::shutting_down())?
    }

    /// Stops velmd and ends the supervisor. Safe to call more than once; later calls return at once.
    pub async fn shutdown(&self) {
        let (done, answered) = oneshot::channel();
        if self.commands.send(Command::Shutdown { done }).await.is_ok() {
            let _ = answered.await;
        }
        let task = self.task.lock().unwrap_or_else(|e| e.into_inner()).take();
        if let Some(task) = task {
            let _ = task.await;
        }
    }

    async fn send(&self, command: Command) -> Result<(), Problem> {
        self.commands.send(command).await.map_err(|_| Problem::shutting_down())
    }
}

/// Waits until the state is ready (the connection), failed, stopped or refused (the problem), or until `wait` ends.
async fn wait_for_outcome(receiver: &mut watch::Receiver<Snapshot>, wait: Duration) -> Result<Connection, Problem> {
    let deadline = tokio::time::Instant::now() + wait;
    loop {
        {
            let now = receiver.borrow_and_update();
            match now.state {
                State::Ready => {
                    if let Some(connection) = &now.connection {
                        return Ok(connection.clone());
                    }
                }
                State::Failed => {
                    return Err(now
                        .problem
                        .clone()
                        .unwrap_or_else(|| Problem::new(Code::VelmUnavailable, "Velm could not start.")));
                }
                State::Stopped => return Err(Problem::new(Code::VelmStopped, "Velm was stopped.")),
                State::Disabled | State::Unsupported => {
                    return Err(now.refusal().unwrap_or_else(Problem::disabled));
                }
                State::Starting | State::Restarting | State::Stopping => {}
            }
        }
        match tokio::time::timeout_at(deadline, receiver.changed()).await {
            Ok(Ok(())) => {}
            Ok(Err(_)) => return Err(Problem::shutting_down()),
            Err(_) => {
                let now = receiver.borrow();
                let why = now
                    .problem
                    .as_ref()
                    .map(|p| format!(" Last problem: {}", p.message))
                    .unwrap_or_default();
                return Err(Problem::new(
                    Code::VelmUnavailable,
                    format!("Velm did not become ready in time.{why}"),
                ));
            }
        }
    }
}

enum Next {
    Idle,
    Launch,
    Backoff(Duration),
    Exit,
}

/// What to do with a command that came while an instance starts or runs.
enum Interrupt {
    Stop(oneshot::Sender<()>),
    Restart(oneshot::Sender<()>),
    Shutdown(Option<oneshot::Sender<()>>),
}

/// How a start ended.
enum Startup {
    Ready(Ready),
    Interrupted(Interrupt),
    Failed {
        problem: Problem,
        retryable: bool,
        bind_failed: bool,
    },
}

struct Actor {
    settings: Settings,
    commands: mpsc::Receiver<Command>,
    publish: watch::Sender<Snapshot>,
    /// The folder lock, held while velmd is wanted.
    lock: Option<std::fs::File>,
    /// Failed starts in a row.
    failures: u32,
    /// A start that waits for the app's folders (`Settings::waits_for_app`); it runs after the next configure.
    held_start: bool,
}

impl Actor {
    async fn run(mut self) {
        let mut next = Next::Idle;
        loop {
            next = match next {
                Next::Idle => self.idle().await,
                Next::Launch => self.launch().await,
                Next::Backoff(delay) => self.backoff(delay).await,
                Next::Exit => break,
            };
        }
        self.release();
        self.update(|s| {
            if matches!(
                s.state,
                State::Starting | State::Ready | State::Restarting | State::Stopping
            ) {
                s.state = State::Stopped;
            }
            s.connection = None;
            s.pid = None;
        });
        // Commands that arrive from now on find the channel closed.
        self.commands.close();
        while let Ok(command) = self.commands.try_recv() {
            refuse(command);
        }
    }

    fn update(&self, change: impl FnOnce(&mut Snapshot)) {
        self.publish.send_modify(change);
    }

    /// Gives the folder back. runtime.json goes only when this host held the folder: otherwise it is another app's
    /// (a second instance that found the folder in use, or a folder this host never started velmd in).
    fn release(&mut self) {
        if self.lock.take().is_some()
            && let Some(dir) = self.settings.effective_data_dir()
            && let Err(error) = files::remove_runtime(dir)
        {
            tracing::warn!(%error, "velm: runtime.json could not be removed");
        }
    }

    /// Nothing runs. Waits for a command.
    async fn idle(&mut self) -> Next {
        let Some(command) = self.commands.recv().await else {
            return Next::Exit;
        };
        match command {
            Command::Start { done } | Command::Restart { done } => {
                let next = self.begin();
                let _ = done.send(());
                next
            }
            Command::Stop { done } => {
                let held = std::mem::take(&mut self.held_start);
                if held || self.publish.borrow().state == State::Failed {
                    self.update(|s| {
                        s.state = State::Stopped;
                        if held {
                            s.problem = None;
                        }
                    });
                }
                let _ = done.send(());
                Next::Idle
            }
            Command::Configure { update, done } => {
                let result = self.configure(&update);
                // The app has given its folders: a held start runs now (published before the answer).
                let next = if result.is_ok() && std::mem::take(&mut self.held_start) {
                    self.begin()
                } else {
                    Next::Idle
                };
                let _ = done.send(result);
                next
            }
            Command::Shutdown { done } => {
                let _ = done.send(());
                Next::Exit
            }
        }
    }

    /// A start request taken while idle: refuse it (off, unsupported), hold it until the app gives its folders, or
    /// publish `starting`.
    fn begin(&mut self) -> Next {
        if !self.settings.enabled {
            self.update(|s| {
                s.state = State::Disabled;
                s.problem = Some(Problem::disabled());
            });
            return Next::Idle;
        }
        if !self.settings.supported() {
            let problem = Problem::unsupported(&self.settings.os);
            self.update(|s| {
                s.state = State::Unsupported;
                s.problem = Some(problem);
            });
            return Next::Idle;
        }
        self.failures = 0;
        if self.settings.waits_for_app() {
            if !self.held_start {
                tracing::info!(
                    "velm: a start waits for the app's folders (velm:configure); without the app, \
                     CODEBOT_USER_DATA or CODEBOT_VELM_DATA_DIR name them"
                );
            }
            self.held_start = true;
            self.update(|s| {
                s.state = State::Starting;
                s.restarts = 0;
                s.problem = Some(Problem::new(Code::VelmUnavailable, WAITING_FOR_APP));
            });
            return Next::Idle;
        }
        self.update(|s| {
            s.state = State::Starting;
            s.restarts = 0;
            s.problem = None;
        });
        Next::Launch
    }

    /// The app's `velm:configure` while nothing runs. A taken one also ends the wait for the app's folders.
    fn configure(&mut self, update: &Configure) -> Result<(), Problem> {
        let mut next = self.settings.clone();
        next.apply(update)
            .map_err(|message| Problem::new(Code::VelmInvalidParams, message))?;
        next.awaits_app = false;
        let web = locate::locate_web(&next, &locate::is_web_bundle).ok().flatten();
        let data_dir = next.effective_data_dir().map(PathBuf::from);
        self.settings = next;
        self.update(|s| {
            s.web = web;
            s.data_dir = data_dir;
        });
        Ok(())
    }

    /// A configure that came while velmd is wanted: fine when it changes nothing, else refused.
    fn configure_while_running(&self, update: &Configure) -> Result<(), Problem> {
        let mut next = self.settings.clone();
        next.apply(update)
            .map_err(|message| Problem::new(Code::VelmInvalidParams, message))?;
        if next == self.settings {
            Ok(())
        } else {
            Err(Problem::new(
                Code::VelmRunning,
                "Stop Velm before its folders or origins change.",
            ))
        }
    }

    /// Checks and prepares everything before a process starts. `Err((problem, retryable))`.
    fn prepare(&mut self) -> Result<(PathBuf, Found), (Problem, bool)> {
        if !self.settings.enabled {
            return Err((Problem::disabled(), false));
        }
        if !self.settings.supported() {
            return Err((Problem::unsupported(&self.settings.os), false));
        }
        let Some(dir) = self.settings.effective_data_dir().map(PathBuf::from) else {
            return Err((
                Problem::new(Code::VelmDataDir, "No app data folder is known for Velm's boards."),
                false,
            ));
        };
        settings::check_data_dir(&dir).map_err(|message| (Problem::new(Code::VelmDataDir, message), false))?;
        std::fs::create_dir_all(&dir).map_err(|e| {
            (
                Problem::new(Code::VelmDataDir, format!("{} cannot be created: {e}", dir.display())),
                false,
            )
        })?;
        if self.lock.is_none() {
            match files::lock(&dir) {
                Ok(file) => {
                    self.lock = Some(file);
                    // Nothing of ours runs on this folder now, so a runtime file is left from an app that ended
                    // without its clean stop. The native app must not find a dead address there.
                    if let Err(error) = files::remove_runtime(&dir) {
                        tracing::warn!(%error, "velm: an old runtime.json could not be removed");
                    }
                }
                Err(files::LockError::InUse) => {
                    let message = format!("Another CodeBot uses the Velm folder {}.", dir.display());
                    return Err((Problem::new(Code::VelmDataInUse, message), true));
                }
                Err(files::LockError::Io(e)) => {
                    return Err((
                        Problem::new(Code::VelmDataDir, format!("{} cannot be locked: {e}", dir.display())),
                        false,
                    ));
                }
            }
        }
        let binary = locate::locate_velmd(&self.settings, &|path| path.is_file())
            .map_err(|e| (Problem::new(Code::VelmdNotFound, e.to_string()), false))?;
        let web = match locate::locate_web(&self.settings, &locate::is_web_bundle) {
            Ok(found) => found,
            Err(error) => {
                tracing::warn!(%error, "velm: no web bundle");
                None
            }
        };
        self.update(|s| {
            s.binary = Some(binary.clone());
            s.web = web;
            s.data_dir = Some(dir.clone());
        });
        Ok((dir, binary))
    }

    /// Starts velmd and, when it gets ready, serves it until it ends or a command stops it.
    async fn launch(&mut self) -> Next {
        let (dir, binary) = match self.prepare() {
            Ok(prepared) => prepared,
            Err((problem, retryable)) => return self.failed(problem, retryable),
        };
        let mut port = files::read_last_port(&dir).unwrap_or(0);
        loop {
            let token = match token::new_token() {
                Ok(token) => token,
                Err(e) => {
                    return self.failed(
                        Problem::new(Code::VelmdSpawnFailed, format!("no random token: {e}")),
                        false,
                    );
                }
            };
            let spec = LaunchSpec {
                binary: binary.path.clone(),
                data_dir: dir.clone(),
                port,
                app_origins: self.settings.app_origins.clone(),
                token,
                parent_pid: std::process::id(),
            };
            let mut instance = match Instance::spawn(&spec) {
                Ok(instance) => instance,
                Err(e) => {
                    let problem = Problem::new(
                        Code::VelmdSpawnFailed,
                        format!("{} could not start: {e}", spec.binary.display()),
                    );
                    return self.failed(problem, true);
                }
            };
            tracing::info!(pid = instance.pid, port, binary = %spec.binary.display(), "velm: velmd started");
            let pid = instance.pid;
            self.update(|s| s.pid = Some(pid));
            match self.await_ready(&mut instance, &spec).await {
                Startup::Ready(ready) => return self.serve(instance, spec, ready).await,
                Startup::Interrupted(interrupt) => {
                    let state = stopping_state(&interrupt);
                    self.update(|s| s.state = state);
                    let _ = instance.stop(&self.settings.timing).await;
                    return self.interrupted(interrupt);
                }
                Startup::Failed {
                    problem,
                    retryable,
                    bind_failed,
                } => {
                    let (exit, tail) = instance.kill().await;
                    if bind_failed && port != 0 {
                        tracing::info!(port, "velm: the last port is taken; trying a free one");
                        port = 0;
                        continue;
                    }
                    return self.failed(with_tail(problem, &exit, &tail), retryable);
                }
            }
        }
    }

    /// Waits for the ready line, then checks health and the token. Commands are answered meanwhile.
    async fn await_ready(&mut self, instance: &mut Instance, spec: &LaunchSpec) -> Startup {
        let deadline = tokio::time::Instant::now() + self.settings.timing.ready_timeout;
        let line = loop {
            tokio::select! {
                line = instance.machine_line() => break line,
                _ = tokio::time::sleep_until(deadline) => {
                    let seconds = self.settings.timing.ready_timeout.as_secs_f32();
                    let problem = Problem::new(Code::VelmdStartTimeout, format!("velmd did not get ready within {seconds:.0} s."));
                    return Startup::Failed { problem, retryable: true, bind_failed: false };
                }
                command = self.commands.recv() => {
                    if let Some(interrupt) = self.answer_while_running(command) {
                        return Startup::Interrupted(interrupt);
                    }
                }
            }
        };
        match line {
            Some(Line::Ready(ready)) => match self.check_started(&ready, instance.pid, &spec.token).await {
                Ok(()) => {
                    instance.port = Some(ready.port);
                    Startup::Ready(ready)
                }
                Err((problem, retryable)) => Startup::Failed {
                    problem,
                    retryable,
                    bind_failed: false,
                },
            },
            Some(Line::Error { code, message }) => {
                let (problem, retryable) = match code.as_str() {
                    "data-locked" => (Problem::new(Code::VelmDataInUse, format!("velmd: {message}")), true),
                    "usage" => (
                        Problem::new(Code::VelmdUsage, format!("velmd refused its start: {message}")),
                        false,
                    ),
                    _ => (
                        Problem::new(Code::VelmdExited, format!("velmd could not start ({code}): {message}")),
                        true,
                    ),
                };
                Startup::Failed {
                    problem,
                    retryable,
                    bind_failed: code == "startup",
                }
            }
            Some(Line::BadReady(why)) => Startup::Failed {
                problem: Problem::new(Code::VelmdTooOld, format!("velmd's ready line is not usable: {why}")),
                retryable: false,
                bind_failed: false,
            },
            Some(Line::Stopped { .. } | Line::Other) | None => {
                // stdout ended without a machine line: velmd is ending. Its exit code says why.
                let exit = tokio::time::timeout(Duration::from_secs(5), instance.wait()).await.ok();
                let code = exit.as_ref().and_then(|e| e.code);
                let shown = exit
                    .as_ref()
                    .map_or_else(|| "no exit yet".to_owned(), ToString::to_string);
                let (problem, retryable) = match code {
                    Some(ready::EXIT_USAGE) => (
                        Problem::new(Code::VelmdUsage, format!("velmd refused its start ({shown}).")),
                        false,
                    ),
                    Some(ready::EXIT_DATA_LOCKED) => (
                        Problem::new(
                            Code::VelmDataInUse,
                            format!("Another velmd holds the Velm folder ({shown})."),
                        ),
                        true,
                    ),
                    _ => (
                        Problem::new(Code::VelmdExited, format!("velmd ended before it was ready ({shown}).")),
                        true,
                    ),
                };
                Startup::Failed {
                    problem,
                    retryable,
                    bind_failed: code == Some(ready::EXIT_STARTUP),
                }
            }
        }
    }

    /// After the ready line: the API version, the health route (same pid) and the token (the board list answers 200).
    async fn check_started(&self, ready: &Ready, pid: u32, token: &str) -> Result<(), (Problem, bool)> {
        match ready.api {
            Some(api) if api >= ready::MIN_API => {}
            other => {
                let shown = other.map_or_else(|| "none".to_owned(), |v| v.to_string());
                return Err((
                    Problem::new(
                        Code::VelmdTooOld,
                        format!(
                            "velmd speaks sidecar API {shown}; this app needs {} or newer.",
                            ready::MIN_API
                        ),
                    ),
                    false,
                ));
            }
        }
        if let Some(url) = &ready.url
            && *url != format!("http://127.0.0.1:{}", ready.port)
        {
            tracing::warn!(
                url,
                port = ready.port,
                "velm: velmd names another URL; 127.0.0.1 is used"
            );
        }
        let timing = &self.settings.timing;
        let health = check_health(ready.port, timing.health_timeout.max(Duration::from_secs(2)))
            .await
            .map_err(|why| (Problem::new(Code::VelmdUnhealthy, why), true))?;
        // The process that printed the ready line must be the one that answers (a development wrapper script may
        // start velmd as its child, so the ready line's pid counts when it has one).
        let expected = ready.pid.unwrap_or(pid);
        if let Some(theirs) = health.get("pid").and_then(Value::as_u64)
            && theirs != u64::from(expected)
        {
            let message = format!(
                "Port {} is answered by process {theirs}, not by the velmd that was started ({expected}).",
                ready.port
            );
            return Err((Problem::new(Code::VelmdExited, message), true));
        }
        let request = http::Request {
            method: "GET",
            path: "/api/v1/boards",
            token: Some(token),
            body: None,
        };
        match http::send(ready.port, &request, timing.request_timeout).await {
            Ok(response) if response.status == 200 => Ok(()),
            Ok(response) if response.status == 401 => Err((
                Problem::new(Code::VelmdUsage, "velmd did not accept the token it was given."),
                false,
            )),
            Ok(response) => Err((
                Problem::http(
                    response.status,
                    format!("velmd's board list answered {}: {}", response.status, response.text()),
                ),
                true,
            )),
            Err(error) => Err((Problem::new(Code::VelmdUnhealthy, error.to_string()), true)),
        }
    }

    /// velmd is ready: publish the connection, write the runtime files, then watch the process and its health.
    async fn serve(&mut self, mut instance: Instance, spec: LaunchSpec, ready: Ready) -> Next {
        let ready_at = Instant::now();
        let generation = self.publish.borrow().generation + 1;
        let connection = Connection {
            port: ready.port,
            token: spec.token.clone(),
            pid: ready.pid.unwrap_or(instance.pid),
            version: ready.version.clone(),
            sha: ready.sha.clone(),
            api: ready.api,
            generation,
        };
        self.write_runtime_files(&spec, &connection);
        tracing::info!(
            pid = connection.pid,
            port = connection.port,
            generation,
            "velm: velmd is ready"
        );
        self.update(|s| {
            s.state = State::Ready;
            s.connection = Some(connection.clone());
            s.pid = Some(connection.pid);
            s.generation = generation;
            s.problem = None;
        });

        let timing = self.settings.timing.clone();
        let mut ticks = tokio::time::interval_at(
            tokio::time::Instant::now() + timing.health_interval,
            timing.health_interval,
        );
        ticks.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        let mut misses = 0u32;
        loop {
            tokio::select! {
                exit = instance.wait() => {
                    // `failed` publishes the new state and drops the connection in one change.
                    self.remove_runtime_file();
                    let (_, tail) = instance.kill().await;
                    if ready_at.elapsed() >= timing.stable_after {
                        self.failures = 0;
                    }
                    let retryable = exit.code != Some(ready::EXIT_USAGE);
                    let problem = Problem::new(Code::VelmdExited, format!("velmd ended ({exit})."));
                    return self.failed(with_tail(problem, &exit, &tail), retryable);
                }
                _ = ticks.tick() => {
                    match check_health(connection.port, timing.health_timeout).await {
                        Ok(_) => misses = 0,
                        Err(why) => {
                            misses += 1;
                            tracing::warn!(misses, why, "velm: velmd health check failed");
                            if misses >= timing.health_misses {
                                self.remove_runtime_file();
                                let (exit, tail) = instance.kill().await;
                                if ready_at.elapsed() >= timing.stable_after {
                                    self.failures = 0;
                                }
                                let problem = Problem::new(Code::VelmdUnhealthy, format!("velmd stopped answering ({why})."));
                                return self.failed(with_tail(problem, &exit, &tail), true);
                            }
                        }
                    }
                }
                command = self.commands.recv() => {
                    if let Some(interrupt) = self.answer_while_running(command) {
                        let state = stopping_state(&interrupt);
                        self.update(|s| {
                            s.state = state;
                            s.connection = None;
                        });
                        self.remove_runtime_file();
                        let (exit, _) = instance.stop(&timing).await;
                        tracing::info!(%exit, "velm: velmd stopped");
                        return self.interrupted(interrupt);
                    }
                }
            }
        }
    }

    /// Answers a command that does not end the running instance; returns the ones that do.
    fn answer_while_running(&mut self, command: Option<Command>) -> Option<Interrupt> {
        match command {
            None => Some(Interrupt::Shutdown(None)),
            Some(Command::Start { done }) => {
                let _ = done.send(());
                None
            }
            Some(Command::Configure { update, done }) => {
                let _ = done.send(self.configure_while_running(&update));
                None
            }
            Some(Command::Stop { done }) => Some(Interrupt::Stop(done)),
            Some(Command::Restart { done }) => Some(Interrupt::Restart(done)),
            Some(Command::Shutdown { done }) => Some(Interrupt::Shutdown(Some(done))),
        }
    }

    /// After the instance was stopped for `interrupt`.
    fn interrupted(&mut self, interrupt: Interrupt) -> Next {
        match interrupt {
            Interrupt::Stop(done) => {
                self.release();
                self.update(|s| {
                    s.state = State::Stopped;
                    s.connection = None;
                    s.pid = None;
                });
                let _ = done.send(());
                Next::Idle
            }
            Interrupt::Restart(done) => {
                self.update(|s| {
                    s.connection = None;
                    s.pid = None;
                });
                let next = self.begin();
                let _ = done.send(());
                next
            }
            Interrupt::Shutdown(done) => {
                if let Some(done) = done {
                    let _ = done.send(());
                }
                Next::Exit
            }
        }
    }

    /// The running instance is ending: other readers must not find its address any more.
    fn remove_runtime_file(&self) {
        if let Some(dir) = self.settings.effective_data_dir()
            && let Err(error) = files::remove_runtime(dir)
        {
            tracing::warn!(%error, "velm: runtime.json could not be removed");
        }
    }

    fn write_runtime_files(&self, spec: &LaunchSpec, connection: &Connection) {
        if let Err(error) = files::write_last_port(&spec.data_dir, connection.port) {
            tracing::warn!(%error, "velm: the last port could not be saved");
        }
        let info = files::RuntimeInfo {
            url: connection.url(),
            port: connection.port,
            pid: connection.pid,
            token: connection.token.clone(),
            version: connection.version.clone(),
            started_at: files::now_ms(),
        };
        if let Err(error) = files::write_runtime(&spec.data_dir, &info) {
            tracing::warn!(%error, "velm: runtime.json could not be written");
        }
    }

    /// A start or a running instance failed: back off and retry, or give up.
    fn failed(&mut self, problem: Problem, retryable: bool) -> Next {
        self.failures += 1;
        tracing::warn!(failures = self.failures, retryable, %problem, "velm: velmd failed");
        let give_up = !retryable || self.failures >= self.settings.timing.max_failures;
        if give_up {
            self.release();
            self.update(|s| {
                s.state = match problem.code {
                    Code::VelmDisabled => State::Disabled,
                    Code::VelmUnsupported => State::Unsupported,
                    _ => State::Failed,
                };
                s.connection = None;
                s.pid = None;
                s.problem = Some(problem);
            });
            Next::Idle
        } else {
            let delay = self.settings.timing.backoff(self.failures);
            self.update(|s| {
                s.state = State::Restarting;
                s.connection = None;
                s.pid = None;
                s.restarts += 1;
                s.problem = Some(problem);
            });
            Next::Backoff(delay)
        }
    }

    /// Waits before the next try; stop, restart and shutdown still work.
    async fn backoff(&mut self, delay: Duration) -> Next {
        let deadline = tokio::time::Instant::now() + delay;
        loop {
            tokio::select! {
                _ = tokio::time::sleep_until(deadline) => {
                    self.update(|s| s.state = State::Starting);
                    return Next::Launch;
                }
                command = self.commands.recv() => {
                    if let Some(interrupt) = self.answer_while_running(command) {
                        return self.interrupted(interrupt);
                    }
                }
            }
        }
    }
}

/// The state while an instance is stopped for `interrupt`: a restart shows as `starting` (with `restarting`), so the
/// renderer never sees a short `stopped` in between.
fn stopping_state(interrupt: &Interrupt) -> State {
    match interrupt {
        Interrupt::Restart(_) => State::Restarting,
        Interrupt::Stop(_) | Interrupt::Shutdown(_) => State::Stopping,
    }
}

/// Answers a command that came after the supervisor ended.
fn refuse(command: Command) {
    match command {
        Command::Configure { done, .. } => {
            let _ = done.send(Err(Problem::shutting_down()));
        }
        Command::Start { done } | Command::Stop { done } | Command::Restart { done } | Command::Shutdown { done } => {
            drop(done);
        }
    }
}

/// `GET /api/v1/health` (no token): 200 with `"ok": true`. Returns the answer's JSON.
pub async fn check_health(port: u16, timeout: Duration) -> Result<Value, String> {
    let request = http::Request {
        method: "GET",
        path: "/api/v1/health",
        token: None,
        body: None,
    };
    let response = http::send(port, &request, timeout).await.map_err(|e| e.to_string())?;
    if response.status != 200 {
        return Err(format!("the health route answered {}", response.status));
    }
    let value: Value =
        serde_json::from_slice(&response.body).map_err(|_| "the health answer is not JSON".to_owned())?;
    if value.get("ok").and_then(Value::as_bool) != Some(true) {
        return Err("the health answer does not say ok".to_owned());
    }
    Ok(value)
}

/// Adds the last stderr lines to a problem's message (the token is already removed from them).
fn with_tail(mut problem: Problem, exit: &Exit, tail: &[String]) -> Problem {
    let lines: Vec<&String> = tail
        .iter()
        .rev()
        .take(5)
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect();
    if !lines.is_empty() {
        let joined: Vec<&str> = lines.iter().map(|l| l.as_str()).collect();
        problem.message = format!("{} Last output: {}", problem.message, joined.join(" | "));
    }
    tracing::debug!(%exit, "velm: velmd ended");
    problem
}
