//! Processes of the servers on this computer, started for the TypeScript `LocalServers`
//! (src/main/local-servers/local-servers.ts) when `CODEBOT_RUST_WORKSPACE` is on or the group `localServers` is routed
//! to Rust (`rustLocalServersEnabled`). The Rust core owns each process:
//! it sends every output line and the end of the process as events, writes control lines to the process input and
//! sends the stop signals. The server logic (ready line, member and marketplace relays, account publishing, restarts)
//! stays in TypeScript, which sees each process as a `ChildProcess` (src/main/rust-bridge/workspace-children.ts).
//!
//! Methods (main process only: `workspace:` never reaches the renderer):
//! - `workspace:local-server-process.spawn` `{ id, executable, args, env, cwd?, controlFd?, windowsHide? }` -> `{ pid }`
//! - `workspace:local-server-process.write` `{ id, data }` -> `{ written }`
//! - `workspace:local-server-process.end-input` `{ id }` -> `{ ended }`
//! - `workspace:local-server-process.kill` `{ id, signal: "SIGTERM" | "SIGKILL" }` -> `{ sent }`
//!
//! Events, to the connection that started the process: `workspace:local-server-process.line` `{ id, line }` (each
//! output line as [`LineSplitter`] cuts it) and `workspace:local-server-process.exit` `{ id, code, signal }` (like the
//! `exit` event of a Node child: `signal` is a name such as `SIGTERM`).
//!
//! A process gets the descriptors that Node gives the child of `LocalServers`: `stdio: ["pipe", "pipe", "pipe"]` with
//! the control lines on stdin (`controlFd` 0, macOS and Linux), or on Windows `["ignore", "pipe", "pipe", "pipe"]`
//! with them on descriptor 3 (`controlFd` 3), which the child opens with `new Socket({ fd: 3 })`. Windows children
//! start through `codebot_os::node_spawn`, which passes descriptor 3 in the C runtime's handle table exactly like
//! Node (this crate has no `unsafe`); there `windowsHide` is Node's option of the same name. Its stderr is read and
//! dropped, like `child.stderr.resume()` in TypeScript.
//!
//! Stopping is Node's too: SIGTERM and SIGKILL on macOS and Linux; on Windows both end the process at once
//! (`TerminateProcess`, exit code 1) and the exit event then has the signal and no code. `close` stops every process
//! like `terminate` in TypeScript: it ends the control input, sends SIGTERM except on Windows, where the child quits
//! because its control input ended, and sends SIGKILL after the grace time.
use crate::error::{Error, Result};
use codebot_bridge::server::EventSink;
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWriteExt};
use tokio::sync::mpsc;

/// Where the control lines go: the child's stdin, or on Windows the pipe of descriptor 0 or 3.
#[cfg(not(windows))]
type Control = tokio::process::ChildStdin;
#[cfg(windows)]
type Control = tokio::net::windows::named_pipe::NamedPipeServer;
#[cfg(not(windows))]
type Output = tokio::process::ChildStdout;
#[cfg(windows)]
type Output = tokio::net::windows::named_pipe::NamedPipeServer;
#[cfg(not(windows))]
type Errors = tokio::process::ChildStderr;
#[cfg(windows)]
type Errors = tokio::net::windows::named_pipe::NamedPipeServer;

pub const SPAWN: &str = "workspace:local-server-process.spawn";
pub const WRITE: &str = "workspace:local-server-process.write";
pub const END_INPUT: &str = "workspace:local-server-process.end-input";
pub const KILL: &str = "workspace:local-server-process.kill";
pub const LINE_EVENT: &str = "workspace:local-server-process.line";
pub const EXIT_EVENT: &str = "workspace:local-server-process.exit";
pub const METHODS: [&str; 4] = [SPAWN, WRITE, END_INPUT, KILL];

/// More than `LOCAL_SERVER_LIMIT` (5), so a restart can overlap the end of the process it replaces.
pub const MAX_CHILDREN: usize = 16;
/// A longer output line is dropped: one event must stay well below the 16 MiB frame limit of the bridge.
pub const MAX_LINE_BYTES: usize = 8 * 1024 * 1024;
/// How long the end of a process waits for its last output lines (a process it started can keep the pipe open).
const LAST_LINES_WAIT: Duration = Duration::from_secs(2);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
pub enum StopSignal {
    #[serde(rename = "SIGTERM")]
    Term,
    #[serde(rename = "SIGKILL")]
    Kill,
}

impl StopSignal {
    /// The name in a Node `exit` event.
    pub fn name(self) -> &'static str {
        match self {
            StopSignal::Term => "SIGTERM",
            StopSignal::Kill => "SIGKILL",
        }
    }
}

struct Entry {
    pid: Option<u32>,
    input: tokio::sync::Mutex<Option<Control>>,
    signals: mpsc::UnboundedSender<StopSignal>,
}

/// The running processes by id. Cheap to clone.
#[derive(Clone, Default)]
pub struct Children {
    running: Arc<Mutex<HashMap<String, Arc<Entry>>>>,
    /// One start at a time: the id and the number of processes are checked and the new one added in one step.
    starting: Arc<tokio::sync::Mutex<()>>,
}

#[derive(Deserialize)]
struct SpawnInput {
    id: String,
    executable: String,
    #[serde(default)]
    args: Vec<String>,
    env: HashMap<String, String>,
    #[serde(default)]
    cwd: Option<String>,
    /// The descriptor of the control lines: 0 (stdin) or, on Windows, 3.
    #[serde(default, rename = "controlFd")]
    control_fd: u8,
    /// Node's `windowsHide` (used on Windows only, like in Node).
    #[serde(default, rename = "windowsHide")]
    #[cfg_attr(not(windows), allow(dead_code))]
    windows_hide: bool,
}

#[derive(Deserialize)]
struct IdInput {
    id: String,
}

#[derive(Deserialize)]
struct WriteInput {
    id: String,
    data: String,
}

#[derive(Deserialize)]
struct KillInput {
    id: String,
    signal: StopSignal,
}

fn parse<T: serde::de::DeserializeOwned>(params: &Value) -> Result<T> {
    serde_json::from_value(params.clone()).map_err(|e| Error::InvalidParams(e.to_string()))
}

/// Ids come from `randomUUID()` in TypeScript.
fn valid_id(id: &str) -> bool {
    (1..=64).contains(&id.len()) && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

/// Cuts output into lines so that `LocalServers` reads the same lines as from a Node child. It reads a child's
/// stdout with `onJsonLines` (src/main/rust-bridge/json-lines.ts), and `RustLocalServerProcess` writes each line
/// event back with `\n`: so a line here is the bytes before each `\n`, passed on as they are (a `\r` before the `\n`
/// stays, and `onJsonLines` drops it as it does for a Node child), and the bytes after the last `\n` are a line when
/// the output ends. Nothing else ends a line: node:readline would also end one at a lone `\r`, U+2028 and U+2029 and
/// cut a JSON line in two. Bytes that are not UTF-8 become U+FFFD, as `toString("utf8")` makes them per line there.
/// Lines longer than `max` bytes are dropped (one event must fit the bridge's frame limit).
pub struct LineSplitter {
    line: Vec<u8>,
    too_long: bool,
    max: usize,
}

impl LineSplitter {
    pub fn new(max: usize) -> Self {
        Self { line: Vec::new(), too_long: false, max }
    }

    pub fn push(&mut self, bytes: &[u8], lines: &mut Vec<String>) {
        for &byte in bytes {
            match byte {
                b'\n' => self.end_line(lines),
                _ if self.too_long => {}
                _ if self.line.len() >= self.max => {
                    tracing::warn!(max = self.max, "a line of a server on this computer was too long and was dropped");
                    self.line.clear();
                    self.too_long = true;
                }
                _ => self.line.push(byte),
            }
        }
    }

    fn end_line(&mut self, lines: &mut Vec<String>) {
        if !std::mem::take(&mut self.too_long) {
            lines.push(String::from_utf8_lossy(&self.line).into_owned());
        }
        self.line.clear();
    }

    /// The text after the last line end, when there is some.
    pub fn finish(mut self, lines: &mut Vec<String>) {
        if !self.line.is_empty() || self.too_long {
            self.end_line(lines);
        }
    }
}

async fn send_lines(id: &str, mut output: impl AsyncRead + Unpin, sink: EventSink) {
    let mut splitter = LineSplitter::new(MAX_LINE_BYTES);
    let mut chunk = vec![0u8; 64 * 1024];
    let mut lines = Vec::new();
    loop {
        let read = match output.read(&mut chunk).await {
            Ok(0) | Err(_) => break,
            Ok(read) => read,
        };
        splitter.push(&chunk[..read], &mut lines);
        for line in lines.drain(..) {
            if !sink.emit(LINE_EVENT, json!({ "id": id, "line": line })).await {
                return;
            }
        }
    }
    splitter.finish(&mut lines);
    for line in lines {
        sink.emit(LINE_EVENT, json!({ "id": id, "line": line })).await;
    }
}

/// Reads stderr and drops it, like `child.stderr.resume()` in TypeScript, so the child never waits on a full pipe.
async fn drain(mut errors: Errors) {
    let mut chunk = vec![0u8; 16 * 1024];
    while matches!(errors.read(&mut chunk).await, Ok(read) if read > 0) {}
}

/// `code` and `signal` of a Node `exit` event.
type ExitFields = (Option<i64>, Option<String>);

/// A started process, as `start` gives it.
struct Started {
    pid: Option<u32>,
    control: Control,
    output: Output,
    errors: Errors,
    process: Process,
}

#[cfg(not(windows))]
struct Process(tokio::process::Child);

#[cfg(not(windows))]
impl Process {
    async fn wait(&mut self) -> std::io::Result<ExitFields> {
        let status = self.0.wait().await?;
        #[cfg(unix)]
        {
            use std::os::unix::process::ExitStatusExt;
            if let Some(number) = status.signal() {
                let name = nix::sys::signal::Signal::try_from(number).map_or_else(|_| format!("SIG{number}"), |s| s.as_str().to_owned());
                return Ok((None, Some(name)));
            }
        }
        Ok((status.code().map(i64::from), None))
    }

    fn signal(&mut self, signal: StopSignal) {
        #[cfg(unix)]
        if signal == StopSignal::Term {
            if let Some(pid) = self.0.id().and_then(|id| i32::try_from(id).ok()) {
                let _ = nix::sys::signal::kill(nix::unistd::Pid::from_raw(pid), nix::sys::signal::Signal::SIGTERM);
            }
            return;
        }
        let _ = signal;
        let _ = self.0.start_kill();
    }
}

#[cfg(not(windows))]
async fn start(input: &SpawnInput) -> Result<Started> {
    use std::process::Stdio;
    if input.control_fd != 0 {
        return Err(Error::InvalidParams("Control lines go to descriptor 3 on Windows only; here they go to stdin.".into()));
    }
    // No console flag: not compiled on Windows.
    let mut command = tokio::process::Command::new(&input.executable);
    command.args(&input.args).env_clear().envs(&input.env).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).kill_on_drop(true);
    if let Some(cwd) = &input.cwd {
        command.current_dir(std::path::PathBuf::from(cwd));
    }
    let mut child = command.spawn()?;
    Ok(Started {
        pid: child.id(),
        control: child.stdin.take().expect("piped"),
        output: child.stdout.take().expect("piped"),
        errors: child.stderr.take().expect("piped"),
        process: Process(child),
    })
}

#[cfg(windows)]
struct Process {
    child: codebot_os::node_spawn::Child,
    /// The last stop signal that ended the process (libuv's `exit_signal`).
    stopped_by: Option<StopSignal>,
}

#[cfg(windows)]
impl Process {
    async fn wait(&mut self) -> std::io::Result<ExitFields> {
        let code = self.child.wait().await?;
        // Like Node on Windows: after a kill that worked, `exit` has the signal and no code.
        Ok(match self.stopped_by {
            Some(signal) => (None, Some(signal.name().to_owned())),
            None => (Some(i64::from(code)), None),
        })
    }

    fn signal(&mut self, signal: StopSignal) {
        if matches!(self.child.terminate(), Ok(true)) {
            self.stopped_by = Some(signal);
        }
    }
}

#[cfg(windows)]
async fn start(input: &SpawnInput) -> Result<Started> {
    use codebot_os::node_spawn::{SpawnOptions, Stdio, spawn};
    let control = usize::from(input.control_fd);
    let stdio = if control == 3 { vec![Stdio::Ignore, Stdio::Pipe, Stdio::Pipe, Stdio::Pipe] } else { vec![Stdio::Pipe; 3] };
    let options = SpawnOptions {
        program: input.executable.clone(),
        args: input.args.clone(),
        env: input.env.iter().map(|(name, value)| (name.clone(), value.clone())).collect(),
        cwd: input.cwd.clone(),
        stdio,
        hide_windows: input.windows_hide,
    };
    let mut child = spawn(&options).await?;
    let mut pipe = |fd: usize| child.take_pipe(fd).ok_or_else(|| Error::Other(format!("The pipe of descriptor {fd} is missing.")));
    let (control, output, errors) = (pipe(control)?, pipe(1)?, pipe(2)?);
    Ok(Started { pid: Some(child.id()), control, output, errors, process: Process { child, stopped_by: None } })
}

impl Children {
    fn entry(&self, id: &str) -> Option<Arc<Entry>> {
        self.running.lock().unwrap().get(id).cloned()
    }

    pub fn count(&self) -> usize {
        self.running.lock().unwrap().len()
    }

    pub async fn call(&self, method: &str, params: &Value, events: &EventSink) -> Result<Value> {
        match method {
            SPAWN => self.spawn(parse(params)?, events.clone()).await,
            WRITE => {
                let input: WriteInput = parse(params)?;
                let Some(entry) = self.entry(&input.id) else { return Ok(json!({ "written": false })) };
                let mut slot = entry.input.lock().await;
                let Some(stdin) = slot.as_mut() else { return Ok(json!({ "written": false })) };
                let written = stdin.write_all(input.data.as_bytes()).await.is_ok() && stdin.flush().await.is_ok();
                if !written {
                    *slot = None;
                }
                Ok(json!({ "written": written }))
            }
            END_INPUT => {
                let input: IdInput = parse(params)?;
                let Some(entry) = self.entry(&input.id) else { return Ok(json!({ "ended": false })) };
                let ended = entry.input.lock().await.take().is_some();
                Ok(json!({ "ended": ended }))
            }
            KILL => {
                let input: KillInput = parse(params)?;
                let sent = self.entry(&input.id).is_some_and(|entry| entry.signals.send(input.signal).is_ok());
                Ok(json!({ "sent": sent }))
            }
            other => Err(Error::Other(format!("Unknown workspace method {other}."))),
        }
    }

    async fn spawn(&self, input: SpawnInput, sink: EventSink) -> Result<Value> {
        if !valid_id(&input.id) {
            return Err(Error::InvalidParams("The process id is not valid.".into()));
        }
        if !Path::new(&input.executable).is_absolute() {
            return Err(Error::InvalidParams("The program of a server on this computer must be an absolute path.".into()));
        }
        if !matches!(input.control_fd, 0 | 3) {
            return Err(Error::InvalidParams("Control lines go to descriptor 0 or 3.".into()));
        }
        let starting = self.starting.lock().await;
        {
            let running = self.running.lock().unwrap();
            if running.contains_key(&input.id) {
                return Err(Error::InvalidParams("A process with this id runs already.".into()));
            }
            if running.len() >= MAX_CHILDREN {
                return Err(Error::Other("Too many servers on this computer are running.".into()));
            }
        }
        let Started { pid, control, output, errors, mut process } = start(&input).await?;
        let (signals, mut signal_rx) = mpsc::unbounded_channel();
        let entry = Arc::new(Entry { pid, input: tokio::sync::Mutex::new(Some(control)), signals });
        self.running.lock().unwrap().insert(input.id.clone(), entry.clone());
        drop(starting);

        let id = input.id;
        let reader = tokio::spawn({
            let (id, sink) = (id.clone(), sink.clone());
            async move { send_lines(&id, output, sink).await }
        });
        tokio::spawn(drain(errors));
        let map = self.running.clone();
        tokio::spawn(async move {
            let status = loop {
                tokio::select! {
                    status = process.wait() => break status,
                    Some(signal) = signal_rx.recv() => process.signal(signal),
                }
            };
            let _ = tokio::time::timeout(LAST_LINES_WAIT, reader).await;
            {
                let mut running = map.lock().unwrap();
                if running.get(&id).is_some_and(|current| Arc::ptr_eq(current, &entry)) {
                    running.remove(&id);
                }
            }
            let (code, signal) = status.unwrap_or_else(|error| {
                tracing::warn!(%error, "cannot read the end of a server process on this computer");
                (None, None)
            });
            sink.emit(EXIT_EVENT, json!({ "id": id, "code": code, "signal": signal })).await;
        });
        Ok(json!({ "pid": pid }))
    }

    /// Stops every process like `terminate` in TypeScript: close its control input, SIGTERM (not on Windows, where it
    /// would end the process at once: the child quits because its control input ended), SIGKILL after `grace`.
    pub async fn close(&self, grace: Duration) {
        // No process starts while they stop.
        let _starting = self.starting.lock().await;
        let entries: Vec<Arc<Entry>> = self.running.lock().unwrap().values().cloned().collect();
        if entries.is_empty() {
            return;
        }
        for entry in &entries {
            // A write that waits on a full pipe holds the input; the signals below still end the process.
            if let Ok(mut input) = entry.input.try_lock() {
                input.take();
            }
            #[cfg(not(windows))]
            let _ = entry.signals.send(StopSignal::Term);
        }
        let ended = async {
            while self.count() > 0 {
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        };
        if tokio::time::timeout(grace, ended).await.is_err() {
            for entry in self.running.lock().unwrap().values() {
                let _ = entry.signals.send(StopSignal::Kill);
            }
            let ended = async {
                while self.count() > 0 {
                    tokio::time::sleep(Duration::from_millis(50)).await;
                }
            };
            let _ = tokio::time::timeout(Duration::from_secs(2), ended).await;
        }
        tracing::debug!(pids = ?entries.iter().map(|e| e.pid).collect::<Vec<_>>(), "servers on this computer stopped");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn split(chunks: &[&[u8]]) -> Vec<String> {
        split_max(8, chunks)
    }

    fn split_max(max: usize, chunks: &[&[u8]]) -> Vec<String> {
        let mut splitter = LineSplitter::new(max);
        let mut lines = Vec::new();
        for chunk in chunks {
            splitter.push(chunk, &mut lines);
        }
        splitter.finish(&mut lines);
        lines
    }

    #[test]
    fn cuts_lines_at_newlines_only() {
        // The bytes of the TypeScript test "gives LocalServers the lines a Node child gives"
        // (workspace-children.test.ts): these events read back through `onJsonLines` like the bytes themselves.
        let mixed = "one\r\ntwo\rthree\n\u{2028}x\u{2029}\nlast\r";
        assert_eq!(split_max(64, &[mixed.as_bytes()]), ["one\r", "two\rthree", "\u{2028}x\u{2029}", "last\r"]);
        assert_eq!(split(&[b"a\nb\r\nc\rd"]), ["a", "b\r", "c\rd"]);
        assert_eq!(split(&[b"one\r", b"\ntwo\n"]), ["one\r", "two"], "a line over two reads");
        assert_eq!(split(&[b"\n\n"]), ["", ""], "empty lines count");
        assert_eq!(split(&[b"x\n"]), ["x"], "no empty line after the last line end");
        assert_eq!(split(&[b"caf\xc3", b"\xa9\n\xff\n"]), ["caf\u{e9}", "\u{fffd}"]);
        assert_eq!(split(&[b"123456789\nok\n12345678\n"]), ["ok", "12345678"], "a line over the limit is dropped");
        assert_eq!(split(&[b"123456789"]), Vec::<String>::new());
    }

    #[test]
    fn checks_ids() {
        assert!(valid_id("2f1c-9a_b") && !valid_id("") && !valid_id("a/b") && !valid_id(&"a".repeat(65)));
    }
}
