//! Provider CLI process handling: spawn targets for every platform, environment, stderr
//! diagnostics, exit explanation and process-tree kill. No `unsafe`: process groups use
//! `CommandExt::process_group`, and signals go through the `kill` / `taskkill` programs.

use std::path::PathBuf;
use std::process::Stdio;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use regex::Regex;
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::process::{Child, ChildStderr, ChildStdin, ChildStdout, Command};
use tokio::sync::{mpsc, watch};

pub const STDERR_END_WAIT: Duration = Duration::from_millis(250);
pub const LAST_OUTPUT_WAIT: Duration = Duration::from_millis(500);
pub const GROUP_KILL_GRACE: Duration = Duration::from_secs(2);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Platform {
    Windows,
    Unix,
}

impl Platform {
    pub const fn current() -> Platform {
        if cfg!(windows) { Platform::Windows } else { Platform::Unix }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SpawnTarget {
    pub command: String,
    pub args: Vec<String>,
    /// Windows only: pass `args` without Rust's own quoting (`cmd.exe /s /c "..."`).
    pub windows_verbatim: bool,
}

/// Port of `cliSpawnTarget`. `.bat` and `.cmd` launchers must run through `cmd.exe`.
pub fn cli_spawn_target(executable: &str, argv: &[String], platform: Platform, comspec: Option<&str>) -> SpawnTarget {
    let launcher = platform == Platform::Windows && {
        let lower = executable.to_ascii_lowercase();
        lower.ends_with(".bat") || lower.ends_with(".cmd")
    };
    if !launcher {
        return SpawnTarget { command: executable.into(), args: argv.to_vec(), windows_verbatim: false };
    }
    let mut parts = vec![format!("\"{}\"", executable.replace('%', "%%cd:~,%"))];
    parts.extend(argv.iter().map(|argument| batch_argument(argument)));
    SpawnTarget {
        command: comspec.map(str::trim).filter(|value| !value.is_empty()).unwrap_or("cmd.exe").into(),
        args: vec!["/d".into(), "/s".into(), "/c".into(), format!("\"{}\"", parts.join(" "))],
        windows_verbatim: true,
    }
}

pub const RUN_OUTPUT_LIMIT: usize = 64 * 1024;

pub async fn run_command(target: &SpawnTarget, env: &[(String, String)], timeout: Duration) -> Result<(), String> {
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
    {
        command.args(&target.args);
    }
    command
        .env_clear()
        .envs(env.iter().map(|(key, value)| (key, value)))
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    let mut child = codebot_bridge::process::start_installed(|| command.spawn()).map_err(|error| error.to_string())?;
    let (stdout, stderr) = (child.stdout.take(), child.stderr.take());
    let ran = tokio::time::timeout(timeout, async {
        let (out, err) = tokio::join!(read_limited(stdout), read_limited(stderr));
        out?;
        let err = err?;
        let status = child.wait().await.map_err(|error| error.to_string())?;
        Ok::<_, String>((status, err))
    })
    .await;
    match ran {
        Ok(Ok((status, _))) if status.success() => Ok(()),
        Ok(Ok((status, err))) => Err(format!("{} failed ({status}): {}", target.command, String::from_utf8_lossy(&err).trim())),
        Ok(Err(reason)) => {
            let _ = child.kill().await;
            Err(reason)
        }
        Err(_) => {
            let _ = child.kill().await;
            Err(format!("{} timed out after {} ms", target.command, timeout.as_millis()))
        }
    }
}

async fn read_limited<R: tokio::io::AsyncRead + Unpin>(stream: Option<R>) -> Result<Vec<u8>, String> {
    use tokio::io::AsyncReadExt;
    let Some(mut stream) = stream else { return Ok(Vec::new()) };
    let mut kept = Vec::new();
    let mut chunk = [0u8; 8192];
    loop {
        let read = stream.read(&mut chunk).await.map_err(|error| error.to_string())?;
        if read == 0 {
            return Ok(kept);
        }
        if kept.len() + read > RUN_OUTPUT_LIMIT {
            return Err("maxBuffer length exceeded".into());
        }
        kept.extend_from_slice(&chunk[..read]);
    }
}

pub fn batch_argument(argument: &str) -> String {
    static SAFE: OnceLock<Regex> = OnceLock::new();
    let safe = SAFE.get_or_init(|| Regex::new(r"^[\w\-.,/:=@+\\]+$").unwrap());
    if safe.is_match(argument) {
        return argument.to_string();
    }
    let mut quoted = String::from("\"");
    let mut backslashes = 0usize;
    for character in argument.chars() {
        if character == '\\' {
            backslashes += 1;
        } else {
            if character == '"' {
                quoted.push_str(&"\\".repeat(backslashes));
                quoted.push('"');
            }
            backslashes = 0;
        }
        if character == '%' {
            quoted.push_str("%%cd:~,%");
        } else {
            quoted.push(character);
        }
    }
    quoted.push_str(&"\\".repeat(backslashes));
    quoted.push('"');
    quoted
}

/// Port of `codexEnvironment`: the inherited environment plus `extra`, minus the app sandbox marker.
pub fn codex_environment(
    inherited: impl IntoIterator<Item = (String, String)>,
    extra: &[(String, String)],
) -> Vec<(String, String)> {
    let mut env: Vec<(String, String)> = inherited.into_iter().collect();
    for (key, value) in extra {
        env.retain(|(existing, _)| existing != key);
        env.push((key.clone(), value.clone()));
    }
    env.retain(|(key, _)| !key.eq_ignore_ascii_case("CODEX_WINDOWS_REGISTERED_CORE"));
    env
}

#[derive(Debug, Clone)]
pub struct SpawnSpec {
    pub executable: String,
    pub args: Vec<String>,
    /// Full child environment (already merged). Built by [`codex_environment`] or the caller.
    pub env: Vec<(String, String)>,
    pub cwd: Option<PathBuf>,
    /// Human name used in exit messages, such as "Codex App Server".
    pub label: String,
    /// `Some(verbatim)`: `executable` and `args` are already the final command (the app wrapped
    /// them for confinement or a `.cmd` launcher), so skip the launcher rewrite. `verbatim` is the
    /// Windows raw-argument flag.
    pub prepared: Option<bool>,
    /// `causeLine`: the first stderr record that it accepts is the exit detail when no crash record came.
    pub cause_line: Option<fn(&str) -> bool>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExitInfo {
    pub code: Option<i32>,
    pub signal: Option<i32>,
    /// Crash record, or the last stderr record, with the log timestamp removed.
    pub detail: Option<String>,
    pub message: String,
}

pub struct ProviderProcess {
    pub pid: Option<u32>,
    stop_tx: mpsc::UnboundedSender<()>,
    exited: watch::Receiver<Option<ExitInfo>>,
}

pub struct Spawned {
    pub process: ProviderProcess,
    pub stdin: ChildStdin,
    pub stdout: ChildStdout,
    /// Redacted stderr records, one per diagnostic.
    pub diagnostics: mpsc::UnboundedReceiver<String>,
}

fn crash_record() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"\bpanicked at\b|^(?:\S+\s+)?FATAL\s|^(?:[A-Za-z]*Error|error|fatal)(?: ?\[[^\]]+\])?:\s*\S").unwrap()
    })
}

fn log_timestamp() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"^\d{4}-\d{2}-\d{2}T\d{2}:\d{2}:\d{2}(?:\.\d+)?(?:Z|[+-]\d{2}:?\d{2})?\s+").unwrap())
}

pub fn redact_diagnostic(message: &str) -> String {
    static TOKEN: OnceLock<Regex> = OnceLock::new();
    static EMAIL: OnceLock<Regex> = OnceLock::new();
    let token = TOKEN.get_or_init(|| Regex::new(r"(?i)(?:sk|sess|Bearer|token)[-_a-zA-Z0-9.=]{8,}").unwrap());
    let email = EMAIL.get_or_init(|| Regex::new(r"(?i)[A-Z0-9._%+-]+@[A-Z0-9.-]+\.[A-Z]{2,}").unwrap());
    let step = token.replace_all(message, "[redacted]");
    email.replace_all(&step, "[redacted-email]").into_owned()
}

#[derive(Default)]
struct StderrState {
    last: Option<String>,
    crash: Option<String>,
    cause: Option<String>,
}

/// Starts the CLI. Fails with the OS error when the executable cannot start.
pub fn spawn_provider(spec: &SpawnSpec) -> std::io::Result<Spawned> {
    let target = match spec.prepared {
        Some(windows_verbatim) => SpawnTarget { command: spec.executable.clone(), args: spec.args.clone(), windows_verbatim },
        None => cli_spawn_target(&spec.executable, &spec.args, Platform::current(), std::env::var("ComSpec").ok().as_deref()),
    };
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
        command.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    #[cfg(not(windows))]
    {
        command.args(&target.args);
    }
    #[cfg(unix)]
    command.process_group(0);
    command
        .env_clear()
        .envs(spec.env.iter().map(|(key, value)| (key, value)))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    codebot_bridge::process::leave_out_own_variables(command.as_std_mut());
    if let Some(cwd) = &spec.cwd {
        command.current_dir(cwd);
    }
    let mut child = codebot_bridge::process::start_installed(|| command.spawn())?;
    let pid = child.id();
    let stdin = child.stdin.take().expect("piped stdin");
    let stdout = child.stdout.take().expect("piped stdout");
    let stderr = child.stderr.take().expect("piped stderr");

    let (diag_tx, diagnostics) = mpsc::unbounded_channel();
    let state = Arc::new(Mutex::new(StderrState::default()));
    let stderr_done = tokio::spawn(read_stderr(stderr, diag_tx, state.clone(), spec.cause_line));
    let (stop_tx, mut stop_rx) = mpsc::unbounded_channel::<()>();
    let (exit_tx, exited) = watch::channel(None);
    let label = spec.label.clone();
    tokio::spawn(async move {
        let status = tokio::select! {
            status = child.wait() => status,
            _ = stop_rx.recv() => {
                kill_tree(&mut child, pid).await;
                child.wait().await
            }
        };
        // The process group must not outlive its leader (`endProcessGroupOnExit`).
        #[cfg(unix)]
        if let Some(pid) = pid {
            signal_group(pid, "TERM").await;
            tokio::spawn(async move {
                tokio::time::sleep(GROUP_KILL_GRACE).await;
                signal_group(pid, "KILL").await;
            });
        }
        let _ = tokio::time::timeout(STDERR_END_WAIT, stderr_done).await;
        let (code, signal) = match &status {
            Ok(status) => (status.code(), exit_signal(status)),
            Err(_) => (None, None),
        };
        let detail = {
            let state = state.lock().unwrap();
            state
                .crash
                .clone()
                .or_else(|| state.cause.clone())
                .or_else(|| state.last.clone())
                .map(|text| log_timestamp().replace(&text, "").into_owned())
        };
        let message = match (signal, code) {
            (Some(signal), _) => format!("{label} exited with signal {signal}."),
            (None, Some(0)) => format!("{label} exited with code 0."),
            (None, Some(code)) => format!("{label} exited with code {code}."),
            (None, None) => format!("{label} exited with code unknown."),
        };
        let _ = exit_tx.send(Some(ExitInfo { code, signal, detail, message }));
    });
    Ok(Spawned { process: ProviderProcess { pid, stop_tx, exited }, stdin, stdout, diagnostics })
}

#[cfg(unix)]
fn exit_signal(status: &std::process::ExitStatus) -> Option<i32> {
    use std::os::unix::process::ExitStatusExt;
    status.signal()
}

#[cfg(not(unix))]
fn exit_signal(_: &std::process::ExitStatus) -> Option<i32> {
    None
}

async fn read_stderr(
    stderr: ChildStderr,
    tx: mpsc::UnboundedSender<String>,
    state: Arc<Mutex<StderrState>>,
    cause_line: Option<fn(&str) -> bool>,
) {
    let mut lines = BufReader::new(stderr).split(b'\n');
    while let Ok(Some(line)) = lines.next_segment().await {
        let message = redact_diagnostic(strip_ansi(&String::from_utf8_lossy(&line)).trim());
        if message.is_empty() {
            continue;
        }
        {
            let mut state = state.lock().unwrap();
            if crash_record().is_match(&message) {
                state.crash = Some(message.clone());
            }
            if state.cause.is_none() && cause_line.is_some_and(|accepts| accepts(&message)) {
                state.cause = Some(message.clone());
            }
            state.last = Some(message.clone());
        }
        let _ = tx.send(message);
    }
}

fn strip_ansi(text: &str) -> String {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new("\u{1b}(?:\\[[0-9;?]*[ -/]*[@-~]|[@-Z\\\\-_])").unwrap()).replace_all(text, "").into_owned()
}

pub fn forward_then_exit(
    process: Arc<ProviderProcess>,
    mut diagnostics: mpsc::UnboundedReceiver<String>,
    mut diagnostic: impl FnMut(String) + Send + 'static,
    exited: impl FnOnce(ExitInfo) + Send + 'static,
) {
    tokio::spawn(async move {
        let mut exit = std::pin::pin!(async { process.wait_exit().await });
        let info = loop {
            tokio::select! {
                biased;
                message = diagnostics.recv() => match message {
                    Some(message) => diagnostic(message),
                    None => break exit.as_mut().await,
                },
                info = exit.as_mut() => {
                    while let Ok(message) = diagnostics.try_recv() {
                        diagnostic(message);
                    }
                    break info;
                }
            }
        };
        exited(info);
        while let Some(message) = diagnostics.recv().await {
            diagnostic(message);
        }
    });
}

impl ProviderProcess {
    /// Asks the supervisor to end the whole process tree. Returns when the process has exited.
    pub async fn stop(&self) -> ExitInfo {
        let _ = self.stop_tx.send(());
        self.wait_exit().await
    }

    pub async fn wait_exit(&self) -> ExitInfo {
        let mut exited = self.exited.clone();
        loop {
            if let Some(info) = exited.borrow_and_update().clone() {
                return info;
            }
            if exited.changed().await.is_err() {
                return ExitInfo { code: None, signal: None, detail: None, message: "process supervisor ended".into() };
            }
        }
    }

    pub fn exit_watch(&self) -> watch::Receiver<Option<ExitInfo>> {
        self.exited.clone()
    }

    pub fn has_exited(&self) -> bool {
        self.exited.borrow().is_some()
    }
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

async fn kill_tree(child: &mut Child, pid: Option<u32>) {
    #[cfg(unix)]
    if let Some(pid) = pid {
        signal_group(pid, "TERM").await;
        if tokio::time::timeout(GROUP_KILL_GRACE, child.wait()).await.is_ok() {
            return;
        }
        signal_group(pid, "KILL").await;
    }
    #[cfg(windows)]
    if let Some(pid) = pid {
        let root = std::env::var("SystemRoot").unwrap_or_else(|_| "C:\\Windows".into());
        let taskkill = std::path::Path::new(&root).join("System32").join("taskkill.exe");
        // Exit code 128 means the process was already gone.
        let _ = Command::new(taskkill).args(["/pid", &pid.to_string(), "/T", "/F"]).creation_flags(0x0800_0000).status().await;
    }
    let _ = child.start_kill();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    fn shell(script: &str) -> SpawnTarget {
        SpawnTarget { command: "/bin/sh".into(), args: vec!["-c".into(), script.into()], windows_verbatim: false }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_run_ends_ok_only_when_the_command_exits_with_zero() {
        let env = codex_environment(std::env::vars(), &[("RUN_CODE".into(), "3".into())]);
        assert_eq!(run_command(&shell("exit 0"), &env, Duration::from_secs(5)).await, Ok(()));
        let failed = run_command(&shell("echo refused >&2; exit $RUN_CODE"), &env, Duration::from_secs(5)).await.unwrap_err();
        assert!(failed.contains("refused"), "{failed}");
        assert!(run_command(&SpawnTarget { command: "/no/such/cli".into(), args: Vec::new(), windows_verbatim: false }, &env, Duration::from_secs(5)).await.is_err());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_run_that_takes_too_long_or_writes_too_much_is_ended() {
        let env = codex_environment(std::env::vars(), &[]);
        let started = std::time::Instant::now();
        let slow = run_command(&shell("exec sleep 30"), &env, Duration::from_millis(300)).await.unwrap_err();
        assert!(slow.contains("timed out"), "{slow}");
        assert!(started.elapsed() < Duration::from_secs(5));
        let loud = run_command(&shell("head -c 70000 /dev/zero"), &env, Duration::from_secs(5)).await.unwrap_err();
        assert!(loud.contains("maxBuffer"), "{loud}");
        assert_eq!(run_command(&shell("head -c 60000 /dev/zero"), &env, Duration::from_secs(5)).await, Ok(()));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn the_error_output_goes_on_after_text_that_is_not_utf8() {
        let mut child = Command::new("/bin/sh").args(["-c", r"printf 'bad \377 text\nthe real cause\n' >&2"]).stderr(Stdio::piped()).spawn().unwrap();
        let (tx, mut rx) = mpsc::unbounded_channel();
        let state = Arc::new(Mutex::new(StderrState::default()));
        read_stderr(child.stderr.take().unwrap(), tx, state.clone(), None).await;
        child.wait().await.unwrap();
        assert_eq!(rx.recv().await.as_deref(), Some("bad \u{fffd} text"));
        assert_eq!(rx.recv().await.as_deref(), Some("the real cause"));
        assert_eq!(state.lock().unwrap().last.as_deref(), Some("the real cause"));
    }

    #[test]
    fn posix_target_is_direct() {
        let target = cli_spawn_target("/usr/bin/codex", &["app-server".into()], Platform::Unix, None);
        assert_eq!(target.command, "/usr/bin/codex");
        assert!(!target.windows_verbatim);
    }

    #[test]
    fn windows_cmd_launcher_goes_through_cmd() {
        let target = cli_spawn_target(
            "C:\\Users\\a b\\codex.CMD",
            &["app-server".into(), "-c".into(), "model=\"x y\"".into(), "--listen".into(), "stdio://".into()],
            Platform::Windows,
            None,
        );
        assert_eq!(target.command, "cmd.exe");
        assert_eq!(&target.args[..3], ["/d", "/s", "/c"]);
        assert_eq!(
            target.args[3],
            "\"\"C:\\Users\\a b\\codex.CMD\" app-server -c \"model=\"\"x y\"\"\" --listen stdio://\""
        );
        assert!(target.windows_verbatim);
    }

    #[test]
    fn windows_exe_is_direct_and_percent_is_escaped() {
        assert!(!cli_spawn_target("C:\\codex.exe", &[], Platform::Windows, None).windows_verbatim);
        assert_eq!(batch_argument("50%"), "\"50%%cd:~,%\"");
    }

    #[test]
    fn environment_drops_sandbox_marker_case_insensitively() {
        let env = codex_environment(
            vec![("PATH".into(), "/bin".into()), ("codex_windows_registered_core".into(), "1".into())],
            &[("A".into(), "b".into())],
        );
        assert_eq!(env, vec![("PATH".to_string(), "/bin".to_string()), ("A".to_string(), "b".to_string())]);
    }

    #[test]
    fn diagnostics_are_redacted() {
        assert_eq!(redact_diagnostic("bad sk-abcdefghij1234 for a@b.com"), "bad [redacted] for [redacted-email]");
    }
}
