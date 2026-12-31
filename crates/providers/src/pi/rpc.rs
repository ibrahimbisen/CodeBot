//! `PiRpc` of `src/backend/pi-rpc.ts`: one `pi --mode rpc` process. Commands go to stdin as JSON lines with a random
//! `id`; `response` records answer them, every other record and each stderr record (`createDiagnosticStream`) go out
//! as [`RpcSignal`]s, in order, and the end of the process is one [`RpcSignal::Exit`] (none after a stop). A stop ends
//! stdin, then sends SIGTERM to the process group after 1 s and SIGKILL after 3 s (Windows: `taskkill /T /F`).

use super::PiFailure;
use super::diagnostics::{DiagnosticStream, js_trim};
use super::texts;
use crate::process::SpawnTarget;
use regex::Regex;
use serde_json::{Map, Value};
use std::collections::HashMap;
use std::path::Path;
use std::process::Stdio;
use std::sync::{Arc, Mutex, OnceLock, PoisonError};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::process::Command;
use tokio::sync::{mpsc, oneshot, watch};

/// `PI_REQUEST_TIMEOUT_MS`.
pub const PI_REQUEST_TIMEOUT: Duration = Duration::from_secs(30);

/// `PI_RECORD_LIMIT_BYTES`.
pub const PI_RECORD_LIMIT_BYTES: usize = 256 * 1024 * 1024;

/// `PI_EXTENSION_FAILURE_DETAIL_LIMIT` (UTF-16 units).
const PI_EXTENSION_FAILURE_DETAIL_LIMIT: usize = 500;

/// `GROUP_KILL_GRACE_MS` of `provider-process-group.ts`.
const GROUP_KILL_GRACE: Duration = Duration::from_secs(2);

const STOP_TERM_AFTER: Duration = Duration::from_secs(1);
const STOP_KILL_AFTER: Duration = Duration::from_secs(3);

/// The time limit of one command: `timeoutMs` of `request` (`undefined`: the default, `null`: none).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Wait {
    Default,
    For(Duration),
    Forever,
}

impl Wait {
    /// `timeoutMs ?? default` where the caller's option may be absent.
    pub fn or_default(value: Option<Duration>) -> Wait {
        value.map_or(Wait::Default, Wait::For)
    }
}

/// What the process gives besides the answers (`record`, `diagnostic` and `exit` events of TS).
#[derive(Debug, Clone, PartialEq)]
pub enum RpcSignal {
    Record(Map<String, Value>),
    Diagnostic(String),
    /// The process ended without a stop: `closed` is `PiProcessClosedError`.
    Exit(PiFailure),
}

type Redact = Arc<dyn Fn(&str) -> String + Send + Sync>;

enum Inbound {
    Response(Map<String, Value>),
    Signal(RpcSignal),
}

/// The ordered stream of one process. An answer reaches its command when the stream gets to it, so the records that
/// came before it are handled first (TS handles them in the same `data` event, before the waiting fiber goes on).
/// The stream ends after the process closed.
pub struct RpcSignals {
    receiver: mpsc::UnboundedReceiver<Inbound>,
    rpc: std::sync::Weak<Shared>,
}

impl RpcSignals {
    pub async fn recv(&mut self) -> Option<RpcSignal> {
        loop {
            match self.receiver.recv().await? {
                Inbound::Response(record) => {
                    if let Some(shared) = self.rpc.upgrade() {
                        PiRpc { shared }.answer(record);
                    }
                }
                Inbound::Signal(signal) => return Some(signal),
            }
        }
    }
}

struct State {
    started: bool,
    stopping: bool,
    failed: bool,
    /// The spawn failed: the failure goes out at the next command (Node's async `error` event).
    doomed: Option<String>,
    writer: Option<mpsc::UnboundedSender<String>>,
    pending: HashMap<String, oneshot::Sender<Result<Map<String, Value>, PiFailure>>>,
    pid: Option<u32>,
    kill: Option<mpsc::UnboundedSender<()>>,
}

struct Shared {
    _provider: String,
    redact: Redact,
    state: Mutex<State>,
    signals: Mutex<Option<mpsc::UnboundedSender<Inbound>>>,
    exited: watch::Sender<bool>,
    closed: watch::Sender<bool>,
}

/// One Pi process.
#[derive(Clone)]
pub struct PiRpc {
    shared: Arc<Shared>,
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

fn extension_failure_pattern() -> &'static Regex {
    static CELL: OnceLock<Regex> = OnceLock::new();
    CELL.get_or_init(|| Regex::new(r"^(?:Error:\s*)?(Failed to load extension\b.*)$").expect("extension pattern"))
}

/// `text.slice(0, limit)` in UTF-16 units.
pub fn utf16_slice(text: &str, limit: usize) -> String {
    let mut units = 0;
    let mut out = String::new();
    for c in text.chars() {
        units += c.len_utf16();
        if units > limit {
            break;
        }
        out.push(c);
    }
    out
}

#[cfg(unix)]
fn signal_name(signal: i32) -> String {
    match signal {
        1 => "SIGHUP",
        2 => "SIGINT",
        3 => "SIGQUIT",
        4 => "SIGILL",
        5 => "SIGTRAP",
        6 => "SIGABRT",
        8 => "SIGFPE",
        9 => "SIGKILL",
        10 => "SIGBUS",
        11 => "SIGSEGV",
        12 => "SIGSYS",
        13 => "SIGPIPE",
        14 => "SIGALRM",
        15 => "SIGTERM",
        _ => return format!("signal {signal}"),
    }
    .to_string()
}

#[cfg(unix)]
async fn signal_group(leader: u32, signal: &str) -> bool {
    Command::new("kill")
        .args([format!("-{signal}"), "--".into(), format!("-{leader}")])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .await
        .map(|status| status.success())
        .unwrap_or(false)
}

#[cfg(windows)]
async fn taskkill_tree(pid: u32) -> Option<i32> {
    let root = std::env::var("SystemRoot").unwrap_or_else(|_| "C:\\Windows".into());
    let taskkill = Path::new(&root).join("System32").join("taskkill.exe");
    let mut command = Command::new(taskkill);
    command.args(["/pid", &pid.to_string(), "/T", "/F"]).stdout(Stdio::null()).stderr(Stdio::null());
    command.creation_flags(0x0800_0000);
    match command.status().await {
        Ok(status) if status.success() => None,
        Ok(status) => Some(status.code().unwrap_or(-1)),
        Err(_) => Some(-1),
    }
}

/// Node's text of a failed `spawn` (`spawn <command> ENOENT`).
fn spawn_error_text(command: &str, error: &std::io::Error) -> String {
    let code = match error.kind() {
        std::io::ErrorKind::NotFound => "ENOENT".to_string(),
        std::io::ErrorKind::PermissionDenied => "EACCES".to_string(),
        _ => error.raw_os_error().map(|code| format!("errno {code}")).unwrap_or_else(|| error.to_string()),
    };
    format!("spawn {command} {code}")
}

/// `piRecord(line)`: a JSON object with a string `type`.
fn pi_record(line: &str) -> Option<Map<String, Value>> {
    match codebot_line_json::parse_value(line.as_bytes()) {
        Ok(Value::Object(record)) if record.get("type").is_some_and(Value::is_string) => Some(record),
        _ => None,
    }
}

impl PiRpc {
    pub fn new(provider: &str, redact: Redact) -> (PiRpc, RpcSignals) {
        let (signals, receiver) = mpsc::unbounded_channel();
        let rpc = PiRpc {
            shared: Arc::new(Shared {
                _provider: provider.to_string(),
                redact,
                state: Mutex::new(State {
                    started: false,
                    stopping: false,
                    failed: false,
                    doomed: None,
                    writer: None,
                    pending: HashMap::new(),
                    pid: None,
                    kill: None,
                }),
                signals: Mutex::new(Some(signals)),
                exited: watch::channel(false).0,
                closed: watch::channel(false).0,
            }),
        };
        let signals = RpcSignals { receiver, rpc: Arc::downgrade(&rpc.shared) };
        (rpc, signals)
    }

    /// Two handles of the same process.
    pub fn same(&self, other: &PiRpc) -> bool {
        Arc::ptr_eq(&self.shared, &other.shared)
    }

    pub fn pid(&self) -> Option<u32> {
        lock(&self.shared.state).pid
    }

    /// `start(target, cwd, env)`: runs in the caller's tokio runtime.
    pub fn start(&self, target: &SpawnTarget, cwd: &Path, env: &[(String, String)]) -> Result<(), PiFailure> {
        {
            let mut state = lock(&self.shared.state);
            if state.started {
                return Err(PiFailure::Other("Pi process is already running.".into()));
            }
            state.started = true;
        }
        let mut command = Command::new(&target.command);
        #[cfg(windows)]
        {
            if target.windows_verbatim {
                for argument in &target.args {
                    command.raw_arg(argument);
                }
            } else {
                command.args(&target.args);
            }
            command.creation_flags(0x0800_0000);
        }
        #[cfg(not(windows))]
        command.args(&target.args);
        #[cfg(unix)]
        command.process_group(0);
        command
            .env_clear()
            .envs(env.iter().map(|(key, value)| (key, value)))
            .current_dir(cwd)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        codebot_bridge::process::leave_out_own_variables(command.as_std_mut());
        let mut child = match codebot_bridge::process::start_installed(|| command.spawn()) {
            Ok(child) => child,
            Err(error) => {
                lock(&self.shared.state).doomed = Some(spawn_error_text(&target.command, &error));
                let rpc = self.clone();
                tokio::spawn(async move {
                    tokio::time::sleep(Duration::from_millis(1)).await;
                    rpc.fail_doomed();
                });
                return Ok(());
            }
        };
        let pid = child.id();
        let mut stdin = child.stdin.take().expect("piped stdin");
        let mut stdout = child.stdout.take().expect("piped stdout");
        let mut stderr = child.stderr.take().expect("piped stderr");
        let (writer, mut lines) = mpsc::unbounded_channel::<String>();
        let (kill, mut kills) = mpsc::unbounded_channel::<()>();
        {
            let mut state = lock(&self.shared.state);
            state.writer = Some(writer);
            state.pid = pid;
            state.kill = Some(kill);
        }
        let write_rpc = self.clone();
        tokio::spawn(async move {
            while let Some(line) = lines.recv().await {
                if let Err(error) = stdin.write_all(line.as_bytes()).await {
                    write_rpc.fail(PiFailure::Other(error.to_string()));
                    return;
                }
                let _ = stdin.flush().await;
            }
            let _ = stdin.shutdown().await;
        });
        let extension_failure: Arc<Mutex<Option<String>>> = Arc::default();
        let stderr_rpc = self.clone();
        let stderr_failure = Arc::clone(&extension_failure);
        let stderr_done = tokio::spawn(async move {
            let redact = Arc::clone(&stderr_rpc.shared.redact);
            let signals = stderr_rpc.clone();
            let found = stderr_failure;
            let mut stream = DiagnosticStream::new(
                move |text: &str| redact(text),
                move |line: String| {
                    {
                        let mut found = lock(&found);
                        if found.is_none()
                            && let Some(caps) = extension_failure_pattern().captures(js_trim(&line))
                        {
                            *found = caps.get(1).map(|m| m.as_str().to_string());
                        }
                    }
                    signals.signal(Inbound::Signal(RpcSignal::Diagnostic(line)));
                },
            );
            let mut decoder = Utf8Decoder::default();
            let mut buffer = vec![0u8; 64 * 1024];
            loop {
                match stderr.read(&mut buffer).await {
                    Ok(0) | Err(_) => break,
                    Ok(read) => stream.push(&decoder.write(&buffer[..read])),
                }
            }
            stream.push(&decoder.end());
            stream.flush();
        });
        let stdout_rpc = self.clone();
        let stdout_done = tokio::spawn(async move {
            let mut decoder = Utf8Decoder::default();
            let mut buffered = String::new();
            let mut buffer = vec![0u8; 64 * 1024];
            loop {
                let read = match stdout.read(&mut buffer).await {
                    Ok(0) | Err(_) => break,
                    Ok(read) => read,
                };
                buffered.push_str(&decoder.write(&buffer[..read]));
                let mut invalid = false;
                while let Some(newline) = buffered.find('\n') {
                    let line: String = buffered[..newline].to_string();
                    buffered.drain(..=newline);
                    if line.len() > PI_RECORD_LIMIT_BYTES {
                        invalid = true;
                        break;
                    }
                    if let Some(record) = if js_trim(&line).is_empty() { None } else { pi_record(&line) } {
                        stdout_rpc.record(record);
                    }
                }
                if invalid || buffered.len() > PI_RECORD_LIMIT_BYTES {
                    buffered.clear();
                    stdout_rpc.fail(PiFailure::Other("Pi returned an invalid RPC record.".into()));
                    stdout_rpc.terminate().await;
                }
            }
        });
        let close_rpc = self.clone();
        tokio::spawn(async move {
            let status = tokio::select! {
                status = child.wait() => status,
                _ = kills.recv() => {
                    let _ = child.start_kill();
                    child.wait().await
                }
            };
            let _ = close_rpc.shared.exited.send(true);
            #[cfg(unix)]
            if let Some(pid) = pid
                && signal_group(pid, "TERM").await
            {
                tokio::spawn(async move {
                    tokio::time::sleep(GROUP_KILL_GRACE).await;
                    signal_group(pid, "KILL").await;
                });
            }
            let _ = stdout_done.await;
            let _ = stderr_done.await;
            let (code, signal) = match &status {
                Ok(status) => (status.code(), exit_signal(status)),
                Err(_) => (None, None),
            };
            let failure = lock(&extension_failure).clone();
            let error = match failure {
                Some(detail) if code != Some(0) && signal.is_none() => PiFailure::Other(texts::with(
                    texts::PI_EXTENSION_FAILED,
                    &[("detail", &utf16_slice(&detail, PI_EXTENSION_FAILURE_DETAIL_LIMIT))],
                )),
                _ => {
                    let what = match (signal, code) {
                        (Some(signal), _) => signal,
                        (None, Some(code)) => code.to_string(),
                        (None, None) => "unknown".into(),
                    };
                    PiFailure::Closed(format!("Pi process closed ({what})."))
                }
            };
            close_rpc.fail(error);
            {
                let mut state = lock(&close_rpc.shared.state);
                state.writer = None;
                state.kill = None;
            }
            close_rpc.shared.signals.lock().unwrap_or_else(PoisonError::into_inner).take();
            let _ = close_rpc.shared.closed.send(true);
        });
        Ok(())
    }

    fn fail_doomed(&self) {
        let doomed = lock(&self.shared.state).doomed.clone();
        if let Some(message) = doomed {
            self.fail(PiFailure::Other(message));
            lock(&self.shared.signals).take();
            let _ = self.shared.exited.send(true);
            let _ = self.shared.closed.send(true);
        }
    }

    /// `fail(error)`: once; every waiting command fails with the (redacted) text; `exit` goes out unless stopping.
    fn fail(&self, error: PiFailure) {
        let (pending, stopping) = {
            let mut state = lock(&self.shared.state);
            if state.failed {
                return;
            }
            state.failed = true;
            (std::mem::take(&mut state.pending), state.stopping)
        };
        let message = (self.shared.redact)(&error.message());
        let safe = match error {
            PiFailure::Closed(_) if !stopping => PiFailure::Closed(message),
            _ => PiFailure::Other(message),
        };
        for (_, resume) in pending {
            let _ = resume.send(Err(safe.clone()));
        }
        if !stopping {
            self.signal(Inbound::Signal(RpcSignal::Exit(safe)));
        }
    }

    fn signal(&self, inbound: Inbound) {
        if let Some(sender) = lock(&self.shared.signals).as_ref() {
            let _ = sender.send(inbound);
        }
    }

    /// `#record(value)`: a `response` waits in the stream for its turn ([`RpcSignals::recv`]).
    fn record(&self, value: Map<String, Value>) {
        if value.get("type").and_then(Value::as_str) != Some("response") {
            self.signal(Inbound::Signal(RpcSignal::Record(value)));
            return;
        }
        self.signal(Inbound::Response(value));
    }

    fn answer(&self, mut value: Map<String, Value>) {
        let Some(id) = value.get("id").and_then(Value::as_str).map(str::to_string) else { return };
        let Some(resume) = lock(&self.shared.state).pending.remove(&id) else { return };
        if value.get("success") == Some(&Value::Bool(true)) {
            let data = match value.remove("data") {
                Some(Value::Object(data)) => data,
                _ => Map::new(),
            };
            let _ = resume.send(Ok(data));
        } else {
            let error = value.get("error").and_then(Value::as_str).unwrap_or("Pi request failed.");
            let _ = resume.send(Err(PiFailure::Other((self.shared.redact)(error))));
        }
    }

    /// `request(command, timeoutMs)`.
    pub async fn request(&self, command: Map<String, Value>, wait: Wait) -> Result<Map<String, Value>, PiFailure> {
        self.begin(command, wait).await
    }

    /// `request(command, timeoutMs)` whose line is written now; the answer comes when the returned future is awaited.
    pub fn begin(
        &self,
        command: Map<String, Value>,
        wait: Wait,
    ) -> impl std::future::Future<Output = Result<Map<String, Value>, PiFailure>> + Send + 'static {
        let id = uuid::Uuid::new_v4().to_string();
        let method = command.get("type").map(js_string).unwrap_or_else(|| "undefined".into());
        let (resume, answer) = oneshot::channel();
        lock(&self.shared.state).pending.insert(id.clone(), resume);
        let mut line = command;
        line.insert("id".into(), Value::String(id.clone()));
        let early = match self.send(&line) {
            Ok(()) => None,
            Err(error) => {
                lock(&self.shared.state).pending.remove(&id);
                Some(error)
            }
        };
        if early.is_none() {
            self.fail_doomed_now();
        }
        let rpc = self.clone();
        async move {
            if let Some(error) = early {
                return Err(error);
            }
            let limit = match wait {
                Wait::Default => Some(PI_REQUEST_TIMEOUT),
                Wait::For(limit) => Some(limit),
                Wait::Forever => None,
            };
            let result = match limit {
                Some(limit) => match tokio::time::timeout(limit, answer).await {
                    Ok(result) => result,
                    Err(_) => {
                        lock(&rpc.shared.state).pending.remove(&id);
                        return Err(PiFailure::Timeout { provider_name: "Pi".into(), method });
                    }
                },
                None => answer.await,
            };
            result.unwrap_or_else(|_| Err(PiFailure::Other("Pi is not running.".into())))
        }
    }

    fn fail_doomed_now(&self) {
        if lock(&self.shared.state).doomed.is_some() {
            self.fail_doomed();
        }
    }

    /// `send(record)`: one line to stdin.
    pub fn send(&self, record: &Map<String, Value>) -> Result<(), PiFailure> {
        let state = lock(&self.shared.state);
        if state.doomed.is_some() && !state.failed {
            return Ok(());
        }
        let Some(writer) = state.writer.as_ref() else {
            return Err(PiFailure::Other("Pi is not running.".into()));
        };
        let mut line = serde_json::to_string(record).map_err(|error| PiFailure::Other(error.to_string()))?;
        line.push('\n');
        writer.send(line).map_err(|_| PiFailure::Other("Pi is not running.".into()))
    }

    /// `child.kill("SIGTERM")` of an invalid record.
    async fn terminate(&self) {
        #[cfg(unix)]
        if let Some(pid) = self.pid() {
            let _ = Command::new("kill")
                .args(["-TERM", &pid.to_string()])
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status()
                .await;
            return;
        }
        let kill = lock(&self.shared.state).kill.clone();
        if let Some(kill) = kill {
            let _ = kill.send(());
        }
    }

    /// `stop()`.
    pub async fn stop(&self) {
        let (pid, writer) = {
            let mut state = lock(&self.shared.state);
            state.stopping = true;
            if !state.started || state.doomed.is_some() {
                return;
            }
            (state.pid, state.writer.take())
        };
        let mut closed = self.shared.closed.subscribe();
        if *self.shared.exited.borrow() {
            return;
        }
        #[cfg(windows)]
        {
            drop(writer);
            if let Some(pid) = pid {
                let failed = taskkill_tree(pid).await;
                if failed.is_some_and(|code| code != 128) && !*self.shared.exited.borrow() {
                    let _ = taskkill_tree(pid).await;
                }
            }
            let kill = lock(&self.shared.state).kill.clone();
            if let Some(kill) = kill
                && !*self.shared.exited.borrow()
            {
                let _ = kill.send(());
            }
            let mut exited = self.shared.exited.subscribe();
            let _ = exited.wait_for(|exited| *exited).await;
            let _ = &mut closed;
        }
        #[cfg(not(windows))]
        {
            drop(writer);
            let wait_closed = async {
                let _ = closed.wait_for(|closed| *closed).await;
            };
            tokio::pin!(wait_closed);
            let started = tokio::time::Instant::now();
            let mut termed = false;
            loop {
                let next = if termed { started + STOP_KILL_AFTER } else { started + STOP_TERM_AFTER };
                tokio::select! {
                    () = &mut wait_closed => break,
                    () = tokio::time::sleep_until(next) => {
                        #[cfg(unix)]
                        if let Some(pid) = pid {
                            signal_group(pid, if termed { "KILL" } else { "TERM" }).await;
                        }
                        if termed {
                            let _ = (&mut wait_closed).await;
                            break;
                        }
                        termed = true;
                    }
                }
            }
            #[cfg(unix)]
            if let Some(pid) = pid {
                signal_group(pid, "KILL").await;
            }
        }
    }

    /// The process has ended (`exit`).
    pub fn has_exited(&self) -> bool {
        *self.shared.exited.borrow()
    }
}

#[cfg(unix)]
fn exit_signal(status: &std::process::ExitStatus) -> Option<String> {
    use std::os::unix::process::ExitStatusExt;
    status.signal().map(signal_name)
}

#[cfg(not(unix))]
fn exit_signal(_: &std::process::ExitStatus) -> Option<String> {
    None
}

/// `String(value)` of a JSON value.
pub fn js_string(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        Value::Null => "null".into(),
        Value::Bool(flag) => flag.to_string(),
        Value::Number(number) => number.to_string(),
        Value::Array(_) => "".into(),
        Value::Object(_) => "[object Object]".into(),
    }
}

/// Node's `StringDecoder("utf8")`: a sequence cut between chunks waits for its end; bad bytes become U+FFFD.
#[derive(Default)]
pub struct Utf8Decoder {
    held: Vec<u8>,
}

impl Utf8Decoder {
    pub fn write(&mut self, chunk: &[u8]) -> String {
        self.held.extend_from_slice(chunk);
        let keep = incomplete_tail(&self.held);
        let ready: Vec<u8> = self.held.drain(..self.held.len() - keep).collect();
        String::from_utf8_lossy(&ready).into_owned()
    }

    pub fn end(&mut self) -> String {
        let rest = std::mem::take(&mut self.held);
        String::from_utf8_lossy(&rest).into_owned()
    }
}

/// The length of a UTF-8 sequence at the end of `bytes` that is not complete yet.
fn incomplete_tail(bytes: &[u8]) -> usize {
    for back in 1..=bytes.len().min(3) {
        let byte = bytes[bytes.len() - back];
        if byte & 0b1100_0000 == 0b1000_0000 {
            continue;
        }
        let need = match byte {
            0xC0..=0xDF => 2,
            0xE0..=0xEF => 3,
            0xF0..=0xF7 => 4,
            _ => 1,
        };
        return if need > back { back } else { 0 };
    }
    0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_split_sequence_waits_for_its_end() {
        let mut decoder = Utf8Decoder::default();
        let bytes = "é€".as_bytes();
        assert_eq!(decoder.write(&bytes[..1]), "");
        assert_eq!(decoder.write(&bytes[1..3]), "é");
        assert_eq!(decoder.write(&bytes[3..]), "€");
        assert_eq!(decoder.write(&[0xff, b'a']), "\u{fffd}a");
    }

    #[test]
    fn records_need_a_string_type() {
        assert!(pi_record(r#"{"type":"x"}"#).is_some());
        assert!(pi_record(r#"{"type":1}"#).is_none());
        assert!(pi_record("[1]").is_none());
        assert!(pi_record("nope").is_none());
    }

    #[test]
    fn utf16_slices_keep_whole_characters() {
        assert_eq!(utf16_slice("ab😀c", 3), "ab");
        assert_eq!(utf16_slice("ab😀c", 4), "ab😀");
    }
}
