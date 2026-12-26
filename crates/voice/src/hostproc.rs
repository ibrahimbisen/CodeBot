//! The app side of a voice host (the host parts of voice-transcription-service.ts and voice-speech-service.ts): the
//! child process, the one pending question, its timeout, the host restart when the model changes, and the idle stop.
use crate::host::{FLAG, Failure, HostKind};
use serde_json::{Map, Value};
use std::ffi::OsString;
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::sync::{mpsc, oneshot, watch};
use tokio_util::sync::CancellationToken;

pub const HOST_IDLE: Duration = Duration::from_secs(60);

/// How a host process starts: the program and its arguments before the host kind.
#[derive(Debug, Clone)]
pub struct HostCommand {
    pub program: PathBuf,
    pub arguments: Vec<OsString>,
}

impl HostCommand {
    /// The app's own executable with [`FLAG`] when its `main` runs hosts ([`crate::host::hooked`]); else the
    /// `codebot-voice-host` program next to it, so that a process without the hook never starts a copy of itself.
    pub fn current_exe() -> Self {
        let program = std::env::current_exe().unwrap_or_else(|_| PathBuf::from(std::env::args_os().next().unwrap_or_default()));
        if crate::host::hooked() {
            return Self { program, arguments: vec![OsString::from(FLAG)] };
        }
        let name = format!("codebot-voice-host{}", std::env::consts::EXE_SUFFIX);
        Self { program: program.with_file_name(name), arguments: Vec::new() }
    }
}

/// Why a question got no answer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AskError {
    Failure(Failure),
    HostExited,
    TimedOut,
}

type Answer = Result<Map<String, Value>, AskError>;

struct Running {
    generation: u64,
    requests: mpsc::UnboundedSender<String>,
    kill: CancellationToken,
    exited: watch::Receiver<bool>,
}

#[derive(Default)]
struct State {
    host: Option<Running>,
    host_model: Option<String>,
    pending: Option<(u64, oneshot::Sender<Answer>)>,
    next_request_id: u64,
    next_generation: u64,
    idle: Option<(u64, CancellationToken)>,
    next_idle: u64,
}

pub struct HostClient {
    kind: HostKind,
    command: HostCommand,
    idle_after: Duration,
    state: Arc<Mutex<State>>,
}

impl HostClient {
    pub fn new(kind: HostKind, command: HostCommand) -> Self {
        Self::with_idle(kind, command, HOST_IDLE)
    }

    pub fn with_idle(kind: HostKind, command: HostCommand, idle_after: Duration) -> Self {
        let state = State { next_request_id: 1, ..State::default() };
        Self { kind, command, idle_after, state: Arc::new(Mutex::new(state)) }
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The model of the running transcription host.
    pub fn host_model(&self) -> Option<String> {
        self.lock().host_model.clone()
    }

    /// `#ask(question, modelId, timeoutMs)`: sends one question and waits for its answer. A timeout or a dropped
    /// caller stops the host, as the interrupted Effect does.
    pub async fn ask(&self, mut question: Map<String, Value>, model: Option<&str>, timeout: Duration) -> Answer {
        let (id, answer) = {
            let mut state = self.lock();
            cancel_idle(&mut state);
            if let Some(model) = model
                && state.host_model.as_deref() != Some(model)
            {
                stop_host(&mut state);
            }
            if !self.ensure_host(&mut state) {
                drop(state);
                self.schedule_idle_stop();
                return Err(AskError::HostExited);
            }
            if let Some(model) = model {
                state.host_model = Some(model.to_owned());
            }
            let id = state.next_request_id;
            state.next_request_id += 1;
            let (settle, answer) = oneshot::channel();
            state.pending = Some((id, settle));
            question.insert("id".to_owned(), Value::from(id));
            if let Some(host) = &state.host {
                let _ = host.requests.send(Value::Object(question).to_string());
            }
            (id, answer)
        };
        let mut guard = AskGuard { client: self, id, settled: false };
        match tokio::time::timeout(timeout, answer).await {
            Ok(Ok(answer)) => {
                guard.settled = true;
                answer
            }
            Ok(Err(_)) => {
                guard.settled = true;
                Err(AskError::HostExited)
            }
            Err(_) => Err(AskError::TimedOut),
        }
    }

    fn ensure_host(&self, state: &mut State) -> bool {
        if state.host.is_some() {
            return true;
        }
        let mut command = tokio::process::Command::new(&self.command.program);
        command
            .args(&self.command.arguments)
            .arg(self.kind.name())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true);
        codebot_bridge::process::hide_console(command.as_std_mut());
        #[cfg(target_os = "macos")]
        command.env("MallocLargeCache", "0");
        let Ok(mut child) = command.spawn() else { return false };
        let (Some(mut stdin), Some(stdout)) = (child.stdin.take(), child.stdout.take()) else {
            let _ = child.start_kill();
            return false;
        };
        state.next_generation += 1;
        let generation = state.next_generation;
        let (requests, mut lines) = mpsc::unbounded_channel::<String>();
        let kill = CancellationToken::new();
        let (exited_sender, exited) = watch::channel(false);
        tokio::spawn(async move {
            while let Some(line) = lines.recv().await {
                if stdin.write_all(format!("{line}\n").as_bytes()).await.is_err() || stdin.flush().await.is_err() {
                    break;
                }
            }
        });
        let answers = Arc::clone(&self.state);
        tokio::spawn(async move {
            let mut reader = BufReader::new(stdout).lines();
            while let Ok(Some(line)) = reader.next_line().await {
                let Ok(Value::Object(answer)) = serde_json::from_str::<Value>(&line) else { continue };
                let Some(id) = answer.get("id").and_then(Value::as_u64) else { continue };
                let mut state = answers.lock().unwrap_or_else(PoisonError::into_inner);
                if state.host.as_ref().is_some_and(|host| host.generation == generation) {
                    settle(&mut state, id, answer_result(answer));
                }
            }
        });
        let exits = Arc::clone(&self.state);
        let stop = kill.clone();
        tokio::spawn(async move {
            tokio::select! {
                _ = child.wait() => {}
                () = stop.cancelled() => {
                    let _ = child.start_kill();
                    let _ = child.wait().await;
                }
            }
            {
                let mut state = exits.lock().unwrap_or_else(PoisonError::into_inner);
                if state.host.as_ref().is_some_and(|host| host.generation == generation) {
                    state.host = None;
                    state.host_model = None;
                    cancel_idle(&mut state);
                    if let Some((id, _)) = &state.pending {
                        let id = *id;
                        settle(&mut state, id, Err(AskError::HostExited));
                    }
                }
            }
            let _ = exited_sender.send(true);
        });
        state.host = Some(Running { generation, requests, kill, exited });
        true
    }

    fn schedule_idle_stop(&self) {
        let mut state = self.lock();
        cancel_idle(&mut state);
        if state.host.is_none() {
            return;
        }
        let Ok(runtime) = tokio::runtime::Handle::try_current() else { return };
        let token = CancellationToken::new();
        state.next_idle += 1;
        let idle = state.next_idle;
        state.idle = Some((idle, token.clone()));
        let shared = Arc::clone(&self.state);
        let idle_after = self.idle_after;
        runtime.spawn(async move {
            tokio::select! {
                () = token.cancelled() => {}
                () = tokio::time::sleep(idle_after) => {
                    let mut state = shared.lock().unwrap_or_else(PoisonError::into_inner);
                    if state.idle.as_ref().is_some_and(|(mine, _)| *mine == idle) {
                        stop_host(&mut state);
                    }
                }
            }
        });
    }

    /// `#endHost()`: stops the host and waits until it has exited.
    pub async fn end_host(&self) {
        let exited = {
            let mut state = self.lock();
            let Some(host) = &state.host else { return };
            let exited = host.exited.clone();
            stop_host(&mut state);
            exited
        };
        let mut exited = exited;
        let _ = exited.wait_for(|exited| *exited).await;
    }

    /// `#stopHost()`.
    pub fn stop_host(&self) {
        stop_host(&mut self.lock());
    }

    /// Ends the host for good at shutdown; a question still waiting ends as if the host exited.
    pub fn shutdown(&self) {
        let mut state = self.lock();
        stop_host(&mut state);
        state.pending = None;
    }

    pub fn is_running(&self) -> bool {
        self.lock().host.is_some()
    }
}

/// The cleanup of an interrupted or timed out question.
struct AskGuard<'a> {
    client: &'a HostClient,
    id: u64,
    settled: bool,
}

impl Drop for AskGuard<'_> {
    fn drop(&mut self) {
        {
            let mut state = self.client.lock();
            if state.pending.as_ref().is_some_and(|(id, _)| *id == self.id) {
                state.pending = None;
            }
            if !self.settled {
                stop_host(&mut state);
            }
        }
        self.client.schedule_idle_stop();
    }
}

fn settle(state: &mut State, id: u64, answer: Answer) {
    if state.pending.as_ref().is_none_or(|(pending, _)| *pending != id) {
        return;
    }
    if let Some((_, settle)) = state.pending.take() {
        let _ = settle.send(answer);
    }
}

fn cancel_idle(state: &mut State) {
    if let Some((_, idle)) = state.idle.take() {
        idle.cancel();
    }
}

fn stop_host(state: &mut State) {
    cancel_idle(state);
    state.host_model = None;
    if let Some(host) = state.host.take() {
        host.kill.cancel();
    }
}

fn answer_result(answer: Map<String, Value>) -> Answer {
    match answer.get("error").and_then(Value::as_str) {
        Some(error) => Err(AskError::Failure(Failure::from_name(error).unwrap_or(Failure::InferenceFailed))),
        None => Ok(answer),
    }
}
