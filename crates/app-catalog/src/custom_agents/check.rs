//! `checkAcpAgent` (src/backend/acp-agent-check.ts): starts the agent in a new empty folder, asks it to `initialize`
//! (ACP version 1) and, for the model list, to open a session, then stops its whole process group. The answer is the
//! agent's name, version, protocol version, capability names and model names; a failure is one of the texts of
//! `error.provider.customAgentCheck*`, with the agent's last error line (secrets masked).
//!
//! The client side of the connection is the one of `ClientSideConnection` over `ndJsonStream` (`@agentclientprotocol/sdk`):
//! request ids from 0, a parse error answer for a line that is not JSON, `cancelled` for a permission request and
//! "method not found" for the agent's other requests. When the agent's output ends, the open requests fail.
use std::collections::HashMap;
use std::path::Path;
use std::process::Stdio;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use codebot_providers::acp_config::{EFFORT_CATEGORIES, models_from_session_setup};
use codebot_providers::process::{Platform, cli_spawn_target};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::process::{ChildStdin, ChildStdout, Command};
use tokio::sync::{mpsc, oneshot, watch};

use crate::error::ChannelError;
use crate::js::{js_len, js_slice_to, js_trim};

/// `AGENT_CHECK_TIMEOUT_MS`.
pub const CHECK_TIMEOUT: Duration = Duration::from_secs(20);
const MODEL_LIST_TIMEOUT: Duration = Duration::from_secs(10);
const STOP_GRACE: Duration = Duration::from_secs(2);
const DETAIL_LIMIT: usize = 300;
const PROTOCOL_VERSION: i64 = 1;
/// `INPUT_LIMITS.agentName`, `INPUT_LIMITS.modelName`, `INPUT_LIMITS.identifier`.
const AGENT_NAME_LIMIT: usize = 80;
const MODEL_NAME_LIMIT: usize = 160;
const IDENTIFIER_LIMIT: usize = 128;
/// `CUSTOM_AGENT_LIMITS.capabilities` and `CUSTOM_AGENT_LIMITS.checkModels`.
const CAPABILITY_LIMIT: usize = 32;
const MODEL_LIMIT: usize = 256;

pub mod text {
    /// `error.provider.customAgentCheckTimedOut`.
    pub const TIMED_OUT: &str = "The agent did not answer in 20 seconds.";
    /// `error.provider.customAgentCheckStopped`.
    pub const STOPPED: &str = "The agent stopped before it answered.";
    /// `error.provider.customAgentCheckFailed`.
    pub const FAILED: &str = "The agent did not answer as an ACP agent.";
    /// `error.provider.customAgentProtocolVersion` with `{version}`.
    pub fn protocol_version(version: &str) -> String {
        format!("The agent uses ACP version {version}. CodeBot uses version 1.")
    }
}

/// `AgentCheckTarget`.
pub struct CheckTarget {
    pub executable: String,
    pub args: Vec<String>,
    /// The agent's variables, in order.
    pub env: Vec<(String, String)>,
    /// `PATH` for the agent (`agentLaunchPath()`).
    pub path: Option<String>,
    pub timeout: Duration,
    pub list_models: bool,
}

/// How the check ended when it did not give an answer.
enum Failure {
    /// `CheckFailure` and `TimeoutError`: the text alone.
    Text(String),
    /// `CheckEnd`: the agent ended (or did not start).
    Stopped,
    /// Any other failure: an error answer, or the agent's output ended before the answer.
    Other,
}

type Answer = Result<Value, Value>;
type Pending = Arc<Mutex<HashMap<i64, oneshot::Sender<Answer>>>>;

/// The client side of the agent's JSON-RPC lines.
struct Connection {
    stdin: tokio::sync::Mutex<ChildStdin>,
    pending: Pending,
    next: Mutex<i64>,
}

impl Connection {
    async fn write(&self, message: &Value) {
        let mut line = message.to_string();
        line.push('\n');
        let mut stdin = self.stdin.lock().await;
        // A write to an agent that ended fails; the end of its output fails the open requests.
        if stdin.write_all(line.as_bytes()).await.is_ok() {
            let _ = stdin.flush().await;
        }
    }

    async fn request(&self, method: &str, params: Value) -> Result<Value, Failure> {
        let id = {
            let mut next = self.next.lock().unwrap_or_else(PoisonError::into_inner);
            let id = *next;
            *next += 1;
            id
        };
        let (answer, reply) = oneshot::channel();
        self.pending.lock().unwrap_or_else(PoisonError::into_inner).insert(id, answer);
        self.write(&json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params })).await;
        match reply.await {
            Ok(Ok(result)) => Ok(result),
            _ => Err(Failure::Other),
        }
    }
}

/// The client's answer to a request of the agent.
fn client_answer(id: &Value, method: &str) -> Value {
    if method == "session/request_permission" {
        json!({ "jsonrpc": "2.0", "id": id, "result": { "outcome": { "outcome": "cancelled" } } })
    } else {
        let message = format!("\"Method not found\": {method}");
        json!({ "jsonrpc": "2.0", "id": id, "error": { "code": -32601, "message": message, "data": { "method": method } } })
    }
}

/// Reads the agent's lines until its output ends; then the open requests fail.
async fn read_lines(stdout: ChildStdout, pending: Pending, replies: mpsc::UnboundedSender<Value>) {
    let mut lines = BufReader::new(stdout).split(b'\n');
    while let Ok(Some(bytes)) = lines.next_segment().await {
        let line = String::from_utf8_lossy(&bytes).into_owned();
        let line = js_trim(&line);
        if line.is_empty() {
            continue;
        }
        let message = match serde_json::from_str::<Value>(line) {
            Ok(message @ (Value::Object(_) | Value::Array(_))) => message,
            Ok(other) => {
                let error = json!({ "code": -32600, "message": "Invalid request", "data": other });
                let _ = replies.send(json!({ "jsonrpc": "2.0", "id": null, "error": error }));
                continue;
            }
            Err(_) => {
                let error = json!({ "code": -32700, "message": "Parse error" });
                let _ = replies.send(json!({ "jsonrpc": "2.0", "id": null, "error": error }));
                continue;
            }
        };
        let Some(object) = message.as_object() else { continue };
        match (object.get("method").and_then(Value::as_str), object.get("id")) {
            (None, Some(id)) => {
                let Some(id) = id.as_i64() else { continue };
                let Some(answer) = pending.lock().unwrap_or_else(PoisonError::into_inner).remove(&id) else { continue };
                let result = match object.get("error") {
                    Some(error) => Err(error.clone()),
                    None => Ok(object.get("result").cloned().unwrap_or(Value::Null)),
                };
                let _ = answer.send(result);
            }
            (Some(method), Some(id)) if !id.is_null() => {
                let _ = replies.send(client_answer(id, method));
            }
            _ => {}
        }
    }
    pending.lock().unwrap_or_else(PoisonError::into_inner).clear();
}

/// `checkResult(initialization, executable, models)`.
fn check_result(initialization: &Value, executable: &str, models: Vec<String>) -> Value {
    let info = initialization.get("agentInfo");
    let text_of = |key: &str| info.and_then(|info| info.get(key)).and_then(Value::as_str).filter(|text| !text.is_empty());
    let base = Path::new(executable).file_name().map(|name| name.to_string_lossy().into_owned()).unwrap_or_default();
    let name = text_of("title").or_else(|| text_of("name")).map_or(base, str::to_owned);
    let version = text_of("version").map(|version| js_slice_to(version, 160).to_owned());
    let mut capabilities = capability_names(initialization.get("agentCapabilities"));
    capabilities.truncate(CAPABILITY_LIMIT);
    json!({
        "agentName": js_slice_to(&name, AGENT_NAME_LIMIT),
        "version": version,
        "protocolVersion": PROTOCOL_VERSION,
        "capabilities": capabilities,
        "models": models,
    })
}

/// `capabilityNames(agentCapabilities)`.
fn capability_names(capabilities: Option<&Value>) -> Vec<String> {
    let Some(capabilities) = capabilities.filter(|value| !value.is_null()) else { return Vec::new() };
    let mut names = Vec::new();
    if capabilities.get("loadSession") == Some(&Value::Bool(true)) {
        names.push("loadSession".to_owned());
    }
    for (prefix, key) in [("", "promptCapabilities"), ("mcp:", "mcpCapabilities"), ("session:", "sessionCapabilities")] {
        let Some(group) = capabilities.get(key).and_then(Value::as_object) else { continue };
        for (name, value) in group {
            if name.starts_with('_') || matches!(value, Value::Bool(false) | Value::Null) {
                continue;
            }
            let name = format!("{prefix}{name}");
            if js_len(&name) <= IDENTIFIER_LIMIT {
                names.push(name);
            }
        }
    }
    names
}

/// `modelNames(models)`: trimmed names (or ids), without repeats, at most 256.
fn model_names(session: &Value) -> Vec<String> {
    let mut names: Vec<String> = Vec::new();
    for model in models_from_session_setup(session, EFFORT_CATEGORIES) {
        let trimmed = js_trim(&model.name);
        let name = js_slice_to(if trimmed.is_empty() { &model.id } else { trimmed }, MODEL_NAME_LIMIT).to_owned();
        if !name.is_empty() && !names.contains(&name) {
            names.push(name);
        }
        if names.len() >= MODEL_LIMIT {
            break;
        }
    }
    names
}

/// `String(value)` of a JSON value (`undefined` when there is none).
fn js_string(value: Option<&Value>) -> String {
    match value {
        None => "undefined".to_owned(),
        Some(Value::Null) => "null".to_owned(),
        Some(Value::Bool(flag)) => flag.to_string(),
        Some(Value::Number(number)) => codebot_services::js::number_text(number.as_f64().unwrap_or(f64::NAN)),
        Some(Value::String(text)) => text.clone(),
        Some(Value::Array(items)) => items
            .iter()
            .map(|item| if item.is_null() { String::new() } else { js_string(Some(item)) })
            .collect::<Vec<_>>()
            .join(","),
        Some(Value::Object(_)) => "[object Object]".to_owned(),
    }
}

/// `maskValues(redactText(text), secrets)`.
fn redact(text: &str, secrets: &[String]) -> String {
    let mut result = codebot_runtime::redaction::redact_text(text);
    for secret in secrets {
        result = result.split(secret.as_str()).collect::<Vec<_>>().join("[redacted]");
    }
    result
}

/// `checkError(error, lastStderr, redact)`.
fn check_error(failure: Failure, last_stderr: Option<String>, secrets: &[String]) -> ChannelError {
    let text = match failure {
        Failure::Text(text) => return ChannelError::plain(text),
        Failure::Stopped => text::STOPPED,
        Failure::Other => text::FAILED,
    };
    let detail =
        last_stderr.map(|line| format!(" {}", js_slice_to(&redact(&line, secrets), DETAIL_LIMIT))).unwrap_or_default();
    ChannelError::plain(format!("{text}{detail}"))
}

/// Waits until the flag is set (or its sender is gone).
async fn flagged(mut flag: watch::Receiver<bool>) {
    let _ = flag.wait_for(|set| *set).await;
}

/// `stopGroup(child)`: the whole process group gets `SIGTERM`, `SIGKILL` after 2 seconds, and `SIGKILL` again when the
/// leader has ended (Windows: the process tree).
async fn stop_group(pid: Option<u32>, exited: watch::Receiver<bool>) {
    let Some(pid) = pid else { return };
    #[cfg(unix)]
    {
        let Ok(leader) = i32::try_from(pid) else { return };
        let group = nix::unistd::Pid::from_raw(-leader);
        let signal = |signal| {
            let _ = nix::sys::signal::kill(group, signal);
        };
        if *exited.borrow() {
            signal(nix::sys::signal::Signal::SIGKILL);
            return;
        }
        signal(nix::sys::signal::Signal::SIGTERM);
        if tokio::time::timeout(STOP_GRACE, flagged(exited.clone())).await.is_err() {
            signal(nix::sys::signal::Signal::SIGKILL);
            flagged(exited).await;
        }
        signal(nix::sys::signal::Signal::SIGKILL);
    }
    #[cfg(windows)]
    {
        let root = std::env::var("SystemRoot").unwrap_or_else(|_| "C:\\Windows".into());
        let taskkill = Path::new(&root).join("System32").join("taskkill.exe");
        let _ = Command::new(taskkill).args(["/pid", &pid.to_string(), "/T", "/F"]).creation_flags(0x0800_0000).status().await;
        flagged(exited).await;
    }
}

/// `checkAcpAgent(target)`.
pub async fn check_acp_agent(target: CheckTarget) -> Result<Value, ChannelError> {
    let folder = tempfile::Builder::new()
        .prefix("codebot-agent-check-")
        .tempdir()
        .map_err(|error| ChannelError::plain(error.to_string()))?;
    let outcome = check_in(&target, folder.path()).await;
    if let Err(error) = folder.close() {
        tracing::warn!(error = %error, "An agent check folder was not removed.");
    }
    outcome
}

async fn check_in(target: &CheckTarget, folder: &Path) -> Result<Value, ChannelError> {
    let secrets: Vec<String> =
        target.env.iter().map(|(_, value)| value.clone()).filter(|value| js_len(value) >= 4).collect();
    let spawn_target =
        cli_spawn_target(&target.executable, &target.args, Platform::current(), std::env::var("ComSpec").ok().as_deref());
    let mut command = Command::new(&spawn_target.command);
    #[cfg(windows)]
    {
        if spawn_target.windows_verbatim {
            for argument in &spawn_target.args {
                command.raw_arg(argument);
            }
        } else {
            command.args(&spawn_target.args);
        }
        command.creation_flags(0x0800_0000);
    }
    #[cfg(not(windows))]
    command.args(&spawn_target.args);
    #[cfg(unix)]
    command.process_group(0);
    if let Some(path) = &target.path {
        command.env("PATH", path);
    }
    command
        .envs(target.env.iter().map(|(name, value)| (name, value)))
        .current_dir(folder)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    // Node gives a spawn failure as the `error` event of the child: the check ends as "stopped".
    let Ok(mut child) = command.spawn() else { return Err(check_error(Failure::Stopped, None, &secrets)) };
    let pid = child.id();
    let (Some(stdin), Some(stdout), Some(mut stderr)) = (child.stdin.take(), child.stdout.take(), child.stderr.take())
    else {
        let _ = child.start_kill();
        return Err(check_error(Failure::Stopped, None, &secrets));
    };
    let (exit_tx, exited) = watch::channel(false);
    tokio::spawn(async move {
        let _ = child.wait().await;
        let _ = exit_tx.send(true);
    });
    let last_stderr: Arc<Mutex<Option<String>>> = Arc::default();
    let (stderr_tx, stderr_done) = watch::channel(false);
    let last = Arc::clone(&last_stderr);
    tokio::spawn(async move {
        let mut buffer = vec![0u8; 64 * 1024];
        while let Ok(count) = stderr.read(&mut buffer).await {
            if count == 0 {
                break;
            }
            let chunk = String::from_utf8_lossy(&buffer[..count]).into_owned();
            let mut lines = chunk.split('\n').map(|line| line.strip_suffix('\r').unwrap_or(line));
            if let Some(line) = lines.rfind(|line| !line.is_empty()) {
                *last.lock().unwrap_or_else(PoisonError::into_inner) = Some(line.to_owned());
            }
        }
        let _ = stderr_tx.send(true);
    });
    let pending: Pending = Arc::default();
    let (replies, mut outgoing) = mpsc::unbounded_channel::<Value>();
    let (stdout_tx, stdout_done) = watch::channel(false);
    let reader = {
        let pending = Arc::clone(&pending);
        tokio::spawn(async move {
            read_lines(stdout, pending, replies).await;
            let _ = stdout_tx.send(true);
        })
    };
    let connection = Arc::new(Connection { stdin: tokio::sync::Mutex::new(stdin), pending, next: Mutex::new(0) });
    let answering = {
        let connection = Arc::clone(&connection);
        tokio::spawn(async move {
            while let Some(reply) = outgoing.recv().await {
                connection.write(&reply).await;
            }
        })
    };
    // Node's `close` event of the child: it ended and its output streams closed.
    let ended = {
        let (exited, stdout_done, stderr_done) = (exited.clone(), stdout_done.clone(), stderr_done.clone());
        async move {
            flagged(exited).await;
            flagged(stdout_done).await;
            flagged(stderr_done).await;
        }
    };
    let outcome = run_check(&connection, ended, target, folder).await;
    // An agent that stops closes stdout first: its last error line can still be on the way.
    if outcome.is_err() {
        let _ = tokio::time::timeout(Duration::from_millis(250), flagged(stderr_done)).await;
    }
    let last_line = last_stderr.lock().unwrap_or_else(PoisonError::into_inner).clone();
    answering.abort();
    stop_group(pid, exited).await;
    reader.abort();
    outcome.map_err(|failure| check_error(failure, last_line, &secrets))
}

/// The requests of the check, each raced with the end of the agent.
async fn run_check(
    connection: &Connection,
    ended: impl Future<Output = ()>,
    target: &CheckTarget,
    folder: &Path,
) -> Result<Value, Failure> {
    let mut ended = std::pin::pin!(ended);
    let initialize = connection.request(
        "initialize",
        json!({
            "protocolVersion": PROTOCOL_VERSION,
            "clientCapabilities": {
                "fs": { "readTextFile": false, "writeTextFile": false },
                "terminal": false,
                "elicitation": { "form": {} },
                "session": { "configOptions": { "boolean": {} } },
            },
            "clientInfo": { "name": "codebot", "title": "CodeBot", "version": "0.1.0" },
        }),
    );
    let raced = async {
        tokio::select! {
            biased;
            answer = initialize => answer,
            () = &mut ended => Err(Failure::Stopped),
        }
    };
    let initialization = match tokio::time::timeout(target.timeout, raced).await {
        Ok(answer) => answer?,
        Err(_) => return Err(Failure::Text(text::TIMED_OUT.to_owned())),
    };
    let version = initialization.get("protocolVersion");
    if version.and_then(Value::as_f64) != Some(PROTOCOL_VERSION as f64) {
        return Err(Failure::Text(text::protocol_version(&js_string(version))));
    }
    let models = if target.list_models {
        let session =
            connection.request("session/new", json!({ "cwd": folder.display().to_string(), "mcpServers": [] }));
        let raced = async {
            tokio::select! {
                biased;
                answer = session => answer.ok(),
                () = &mut ended => None,
            }
        };
        match tokio::time::timeout(MODEL_LIST_TIMEOUT, raced).await {
            Ok(Some(session)) => model_names(&session),
            _ => Vec::new(),
        }
    } else {
        Vec::new()
    };
    Ok(check_result(&initialization, &target.executable, models))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn capabilities_and_results_follow_acp_agent_check() {
        let capabilities = json!({
            "loadSession": true,
            "promptCapabilities": { "image": true, "audio": false, "_meta": {}, "embeddedContext": {} },
            "mcpCapabilities": { "http": true, "sse": null },
            "sessionCapabilities": { "list": {} },
        });
        assert_eq!(
            capability_names(Some(&capabilities)),
            ["loadSession", "image", "embeddedContext", "mcp:http", "session:list"]
        );
        let result = check_result(&json!({ "agentInfo": { "name": "x", "title": "" } }), "/bin/agent", vec![]);
        assert_eq!(result["agentName"], "x");
        assert_eq!(result["version"], Value::Null);
        let result = check_result(&json!({}), "/usr/local/bin/my-agent", vec![]);
        assert_eq!(result["agentName"], "my-agent");
        let failure = check_error(Failure::Stopped, Some("token sk-abcdef failed".into()), &["sk-abcdef".into()]);
        assert_eq!(failure.message, "The agent stopped before it answered. token [redacted] failed");
        assert_eq!(js_string(Some(&json!(2.0))), "2");
        assert_eq!(js_string(Some(&json!([1, null, "a"]))), "1,,a");
        assert_eq!(js_string(None), "undefined");
    }
}
