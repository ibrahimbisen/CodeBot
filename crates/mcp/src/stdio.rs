//! `StdioClientTransport` of `@modelcontextprotocol/sdk/client/stdio.js` with the error output kept by the probe
//! (`TailedStdioTransport` of `mcp-probe.ts`).
//!
//! The server starts with exactly the given environment (Node's `spawn` with `env`), stdin and stdout as pipes and
//! stderr kept: the last 8000 UTF-16 units, and whether more came. Each stdout line is one JSON-RPC message (a line
//! that is not one is reported and skipped; over 10 MB without a line end fails). The transport is closed when the
//! process has ended and its streams are closed (Node's `close` event). `close()` ends stdin, waits up to 2 seconds,
//! then sends SIGTERM, waits 2 more seconds, then SIGKILL.
use crate::client::{Events, Transport, TransportEvent};
use crate::js::{JsRecord, utf16_len, utf16_tail};
use crate::schema::is_jsonrpc_message;
use crate::sse::Utf8Stream;
use crate::{BoxFuture, Failure};
use regex::Regex;
use serde_json::Value;
use std::sync::{Arc, Mutex, OnceLock, PoisonError};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::process::ChildStdin;
use tokio::sync::watch;

/// `STDIO_DEFAULT_MAX_BUFFER_SIZE`.
const MAX_BUFFER: usize = 10 * 1024 * 1024;
/// `MCP_STDERR_KEPT`.
pub const STDERR_KEPT: usize = 8_000;
/// `MCP_STDERR_SETTLE_MS`.
const STDERR_SETTLE: Duration = Duration::from_millis(250);
const CLOSE_WAIT: Duration = Duration::from_millis(2_000);
/// Windows: start a console program without a console window (`windowsHide`).
#[cfg(windows)]
pub const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// `DEFAULT_INHERITED_ENV_VARS`.
#[cfg(not(windows))]
const DEFAULT_INHERITED_ENV_VARS: [&str; 6] = ["HOME", "LOGNAME", "PATH", "SHELL", "TERM", "USER"];
#[cfg(windows)]
const DEFAULT_INHERITED_ENV_VARS: [&str; 12] = [
    "APPDATA", "HOMEDRIVE", "HOMEPATH", "LOCALAPPDATA", "PATH", "PROCESSOR_ARCHITECTURE", "SYSTEMDRIVE", "SYSTEMROOT", "TEMP",
    "USERNAME", "USERPROFILE", "PROGRAMFILES",
];

/// `getDefaultEnvironment()`: the inherited variables that are set, without shell functions (`()...`).
pub fn default_environment() -> JsRecord {
    let mut environment = JsRecord::new();
    for key in DEFAULT_INHERITED_ENV_VARS {
        if let Some(value) = crate::shapes::env_value(key)
            && !value.starts_with("()")
        {
            environment.set(key, &value);
        }
    }
    environment
}

/// `StdioServerParameters`.
#[derive(Debug, Clone, Default)]
pub struct StdioParams {
    pub command: String,
    pub args: Vec<String>,
    pub cwd: Option<String>,
    /// The whole environment of the server.
    pub env: JsRecord,
}

/// The kept error output.
#[derive(Debug, Default)]
struct Tail {
    output: String,
    cut: bool,
}

struct Running {
    pid: Option<u32>,
    stdin: Arc<tokio::sync::Mutex<Option<ChildStdin>>>,
    exited: watch::Receiver<bool>,
    closed: watch::Receiver<bool>,
}

/// The transport.
pub struct StdioTransport {
    params: StdioParams,
    running: Mutex<Option<Running>>,
    events: Mutex<Option<Events>>,
    tail: Arc<Mutex<Tail>>,
    stderr_ended: watch::Sender<bool>,
}

impl StdioTransport {
    pub fn new(params: StdioParams) -> Self {
        Self {
            params,
            running: Mutex::new(None),
            events: Mutex::new(None),
            tail: Arc::default(),
            stderr_ended: watch::channel(false).0,
        }
    }

    /// `transport.pid` (`None` once closed).
    pub fn pid(&self) -> Option<u32> {
        self.running.lock().unwrap_or_else(PoisonError::into_inner).as_ref().and_then(|running| running.pid)
    }

    /// `output()`: the error output once it ended (at most 250 ms later), without terminal codes and trimmed, and
    /// whether it was cut.
    pub async fn output(&self) -> (String, bool) {
        let mut ended = self.stderr_ended.subscribe();
        let _ = tokio::time::timeout(STDERR_SETTLE, ended.wait_for(|done| *done)).await;
        let tail = self.tail.lock().unwrap_or_else(PoisonError::into_inner);
        let text = strip_vt_control_characters(&tail.output);
        (codebot_runtime::js_text::js_trim(&text).to_owned(), tail.cut)
    }

    fn report(&self, event: TransportEvent) {
        if let Some(events) = self.events.lock().unwrap_or_else(PoisonError::into_inner).as_ref() {
            let _ = events.send(event);
        }
    }
}

/// The `Error` of a failed `spawn` (`spawn <command> ENOENT`, code `ENOENT`).
fn spawn_failure(command: &str, error: &std::io::Error) -> Failure {
    let code = match error.raw_os_error() {
        #[cfg(unix)]
        Some(number) => format!("{:?}", nix::errno::Errno::from_raw(number)),
        _ => match error.kind() {
            std::io::ErrorKind::NotFound => "ENOENT".to_owned(),
            std::io::ErrorKind::PermissionDenied => "EACCES".to_owned(),
            _ => "UNKNOWN".to_owned(),
        },
    };
    Failure::system(&code, format!("spawn {command} {code}"))
}

impl Transport for StdioTransport {
    fn start(&self, events: Events) -> BoxFuture<'_, Result<(), Failure>> {
        Box::pin(async move {
            if self.running.lock().unwrap_or_else(PoisonError::into_inner).is_some() {
                return Err(Failure::error(
                    "StdioClientTransport already started! If using Client class, note that connect() calls start() automatically.",
                ));
            }
            *self.events.lock().unwrap_or_else(PoisonError::into_inner) = Some(events.clone());
            let mut command = tokio::process::Command::new(&self.params.command);
            command
                .args(&self.params.args)
                .env_clear()
                .stdin(std::process::Stdio::piped())
                .stdout(std::process::Stdio::piped())
                .stderr(std::process::Stdio::piped());
            for (key, value) in self.params.env.entries() {
                command.env(key, value);
            }
            if let Some(cwd) = &self.params.cwd {
                command.current_dir(cwd);
            }
            // The SDK spawns with `windowsHide` in Electron: no console window (CREATE_NO_WINDOW).
            #[cfg(windows)]
            command.creation_flags(CREATE_NO_WINDOW);
            let mut child = match command.spawn() {
                Ok(child) => child,
                Err(error) => {
                    let failure = spawn_failure(&self.params.command, &error);
                    let _ = events.send(TransportEvent::Error(failure.clone()));
                    return Err(failure);
                }
            };
            let pid = child.id();
            let stdin = Arc::new(tokio::sync::Mutex::new(child.stdin.take()));
            let stdout = child.stdout.take();
            let stderr = child.stderr.take();
            let (exited_tx, exited) = watch::channel(false);
            let (closed_tx, closed) = watch::channel(false);
            let reader = {
                let events = events.clone();
                let stdin = Arc::clone(&stdin);
                tokio::spawn(async move {
                    let Some(mut stdout) = stdout else { return };
                    let mut buffer: Vec<u8> = Vec::new();
                    let mut chunk = vec![0u8; 64 * 1024];
                    loop {
                        let read = match stdout.read(&mut chunk).await {
                            Ok(0) | Err(_) => break,
                            Ok(read) => read,
                        };
                        if buffer.len() + read > MAX_BUFFER {
                            buffer.clear();
                            let _ = events.send(TransportEvent::Error(Failure::error(format!(
                                "ReadBuffer exceeded maximum size of {MAX_BUFFER} bytes"
                            ))));
                            stdin.lock().await.take();
                            continue;
                        }
                        buffer.extend_from_slice(&chunk[..read]);
                        while let Some(end) = buffer.iter().position(|byte| *byte == b'\n') {
                            let line: Vec<u8> = buffer.drain(..=end).collect();
                            let text = String::from_utf8_lossy(&line[..line.len() - 1]).into_owned();
                            let text = text.strip_suffix('\r').unwrap_or(&text);
                            match serde_json::from_str::<Value>(text) {
                                Ok(message) if is_jsonrpc_message(&message) => {
                                    let _ = events.send(TransportEvent::Message(message));
                                }
                                Ok(_) => {
                                    let _ = events.send(TransportEvent::Error(Failure::of(
                                        "ZodError",
                                        "ZodError",
                                        "Invalid input",
                                    )));
                                }
                                Err(error) => {
                                    let _ = events.send(TransportEvent::Error(Failure::of(
                                        "SyntaxError",
                                        "SyntaxError",
                                        crate::fetch::json_syntax_text(text, &error),
                                    )));
                                }
                            }
                        }
                    }
                })
            };
            let error_reader = {
                let tail = Arc::clone(&self.tail);
                let ended = self.stderr_ended.clone();
                tokio::spawn(async move {
                    if let Some(mut stderr) = stderr {
                        let mut decoder = Utf8Stream::default();
                        let mut chunk = vec![0u8; 16 * 1024];
                        let keep = |text: &str| {
                            let mut tail = tail.lock().unwrap_or_else(PoisonError::into_inner);
                            let mut output = std::mem::take(&mut tail.output);
                            output.push_str(text);
                            if utf16_len(&output) > STDERR_KEPT {
                                tail.cut = true;
                                output = utf16_tail(&output, STDERR_KEPT);
                            }
                            tail.output = output;
                        };
                        loop {
                            match stderr.read(&mut chunk).await {
                                Ok(0) | Err(_) => break,
                                Ok(read) => keep(&decoder.decode(&chunk[..read])),
                            }
                        }
                        keep(&decoder.finish());
                    }
                    let _ = ended.send(true);
                })
            };
            let events_closed = events.clone();
            tokio::spawn(async move {
                let _ = child.wait().await;
                let _ = exited_tx.send(true);
                let _ = reader.await;
                let _ = error_reader.await;
                let _ = closed_tx.send(true);
                let _ = events_closed.send(TransportEvent::Closed);
            });
            *self.running.lock().unwrap_or_else(PoisonError::into_inner) = Some(Running { pid, stdin, exited, closed });
            Ok(())
        })
    }

    fn send(&self, message: Value) -> BoxFuture<'_, Result<(), Failure>> {
        Box::pin(async move {
            let stdin = self
                .running
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .as_ref()
                .map(|running| Arc::clone(&running.stdin));
            let Some(stdin) = stdin else {
                return Err(Failure::error("Not connected"));
            };
            let mut line = serde_json::to_string(&message).unwrap_or_default();
            line.push('\n');
            let mut guard = stdin.lock().await;
            let Some(pipe) = guard.as_mut() else {
                return Err(Failure::error("Not connected"));
            };
            if let Err(error) = pipe.write_all(line.as_bytes()).await {
                self.report(TransportEvent::Error(Failure::system("EPIPE", error.to_string())));
            }
            Ok(())
        })
    }

    fn close(&self) -> BoxFuture<'_, ()> {
        Box::pin(async move {
            let running = self.running.lock().unwrap_or_else(PoisonError::into_inner).take();
            let Some(mut running) = running else { return };
            if let Ok(mut stdin) = tokio::time::timeout(CLOSE_WAIT, running.stdin.lock()).await {
                stdin.take();
            }
            let _ = tokio::time::timeout(CLOSE_WAIT, running.closed.wait_for(|done| *done)).await;
            if !*running.exited.borrow() {
                signal(running.pid, Signal::Term);
                let _ = tokio::time::timeout(CLOSE_WAIT, running.closed.wait_for(|done| *done)).await;
            }
            if !*running.exited.borrow() {
                signal(running.pid, Signal::Kill);
            }
        })
    }
}

#[derive(Debug, Clone, Copy)]
enum Signal {
    Term,
    Kill,
}

fn signal(pid: Option<u32>, which: Signal) {
    #[cfg(unix)]
    if let Some(pid) = pid.and_then(|pid| i32::try_from(pid).ok()) {
        let signal = match which {
            Signal::Term => nix::sys::signal::Signal::SIGTERM,
            Signal::Kill => nix::sys::signal::Signal::SIGKILL,
        };
        let _ = nix::sys::signal::kill(nix::unistd::Pid::from_raw(pid), signal);
    }
    #[cfg(windows)]
    {
        let _ = which;
        if let Some(pid) = pid {
            end_tree(pid);
        }
    }
    #[cfg(not(any(unix, windows)))]
    let _ = (pid, which);
}

#[cfg(windows)]
pub(crate) fn end_tree(pid: u32) {
    use std::os::windows::process::CommandExt;
    let root = std::env::var("SystemRoot").unwrap_or_else(|_| "C:\\Windows".into());
    let taskkill = std::path::Path::new(&root).join("System32").join("taskkill.exe");
    let _ = std::process::Command::new(taskkill)
        .args(["/T", "/F", "/PID", &pid.to_string()])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .creation_flags(CREATE_NO_WINDOW)
        .spawn();
}

/// `stripVTControlCharacters(text)` of Node's `util`.
pub fn strip_vt_control_characters(text: &str) -> String {
    static PATTERN: OnceLock<Regex> = OnceLock::new();
    let pattern = PATTERN.get_or_init(|| {
        Regex::new(concat!(
            r"[\x{1B}\x{9B}][\[\]()#;?]*",
            r"(?:(?:(?:(?:;[-a-zA-Z\d/#&.:=?%@~_]+)*",
            r"|[a-zA-Z\d]+(?:;[-a-zA-Z\d/#&.:=?%@~_]*)*)?",
            r"(?:\x{07}|\x{1B}\x{5C}|\x{9C}))",
            r"|(?:(?:\d{1,4}(?:;\d{0,4})*)?",
            r"[\dA-PR-TZcf-ntqry=><~]))",
        ))
        .expect("terminal code pattern")
    });
    pattern.replace_all(text, "").into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::client::{Client, RequestOptions};
    use serde_json::json;

    const SERVER: &str = r#"
while IFS= read -r line; do
  case "$line" in
    *'"initialize"'*) printf '%s\n' '{"jsonrpc":"2.0","id":0,"result":{"protocolVersion":"2025-06-18","capabilities":{},"serverInfo":{"name":"s","version":"1"}}}' ;;
    *'"tools/list"'*) printf 'not json\n{"jsonrpc":"2.0","id":1,"result":{"tools":[{"name":"one"}]}}\n' ;;
  esac
done
"#;

    #[cfg(unix)]
    #[tokio::test]
    async fn talks_to_a_server_and_keeps_its_errors() {
        let mut env = default_environment();
        env.set("X", "1");
        let transport = Arc::new(StdioTransport::new(StdioParams {
            command: "/bin/sh".into(),
            args: vec!["-c".into(), format!("echo 'starting \x1b[31mred\x1b[0m' >&2; {SERVER}")],
            cwd: None,
            env,
        }));
        let client = Client::new("codebot-probe", "1");
        client.connect(Arc::clone(&transport) as Arc<dyn Transport>, None).await.expect("connected");
        let page = client
            .request("tools/list", None, &crate::schema::listed_tools_page(), RequestOptions::default())
            .await
            .expect("tools");
        assert_eq!(page, json!({ "tools": [{ "name": "one" }] }));
        assert!(transport.pid().is_some());
        client.close().await;
        assert!(transport.pid().is_none());
        assert_eq!(transport.output().await, ("starting red".to_owned(), false));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_server_that_does_not_read_is_ended() {
        let transport = Arc::new(StdioTransport::new(StdioParams {
            command: "/bin/sh".into(),
            args: vec!["-c".into(), "exec sleep 60".into()],
            cwd: None,
            env: default_environment(),
        }));
        let (events, mut receiver) = tokio::sync::mpsc::unbounded_channel();
        transport.start(events).await.expect("started");
        let sender = Arc::clone(&transport);
        let sending = tokio::spawn(async move { sender.send(json!({ "text": "x".repeat(1024 * 1024) })).await });
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert!(!sending.is_finished());
        tokio::time::timeout(Duration::from_secs(20), async {
            transport.close().await;
            while let Some(event) = receiver.recv().await {
                if matches!(event, TransportEvent::Closed) {
                    break;
                }
            }
        })
        .await
        .expect("the server ended");
    }

    #[tokio::test]
    async fn a_missing_command_fails_like_node() {
        let transport =
            StdioTransport::new(StdioParams { command: "/no/such/server".into(), ..StdioParams::default() });
        let (events, _receiver) = tokio::sync::mpsc::unbounded_channel();
        let failure = transport.start(events).await.expect_err("missing");
        assert_eq!(failure.message, "spawn /no/such/server ENOENT");
        assert_eq!(failure.text_code(), Some("ENOENT"));
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn a_server_that_does_not_stop_by_itself_is_ended() {
        let root = std::env::var("SystemRoot").unwrap_or_else(|_| "C:\\Windows".into());
        let transport = StdioTransport::new(StdioParams {
            command: format!("{root}\\System32\\cmd.exe"),
            args: vec!["/c".into(), format!("{root}\\System32\\ping.exe -n 60 127.0.0.1")],
            cwd: None,
            env: default_environment(),
        });
        let (events, mut receiver) = tokio::sync::mpsc::unbounded_channel();
        transport.start(events).await.expect("started");
        let begin = std::time::Instant::now();
        transport.close().await;
        while let Some(event) = receiver.recv().await {
            if matches!(event, TransportEvent::Closed) {
                break;
            }
        }
        assert!(begin.elapsed() < Duration::from_secs(20));
    }

    #[test]
    fn strips_terminal_codes() {
        assert_eq!(
            strip_vt_control_characters("\x1b[1;31mError\x1b[0m: \x1b]8;;http://x\x07link\x1b]8;;\x07"),
            "Error: link"
        );
    }
}
