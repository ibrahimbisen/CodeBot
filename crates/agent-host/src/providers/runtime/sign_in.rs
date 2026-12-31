//! The provider sign-in flows of `ProviderRuntime` (`src/backend/agent/provider-runtime.ts`): `connectProvider`,
//! `cancelProviderSignIn`, `signInProviderOnHost`, `startProviderCodeLogin`, `submitProviderCodeLogin`,
//! `cancelProviderCodeLogin` and `saveCodexApiKey`, with the flows that they run:
//!
//! - `CodexLoginFlow` (`codex-login.ts`): the ChatGPT sign-in of Codex in the browser (`account/login/start` with
//!   `chatgpt`), its device code (`chatgptDeviceCode`) and the API key (`apiKey`). The end comes as the
//!   `account/login/completed` notification of the login client.
//! - `CliLoginFlow` (`cli-login-flow.ts`): a provider CLI that signs in by itself (`claude auth login`, `grok login`,
//!   `kimi login`), the ACP `authenticate` dialogue (`acp-sign-in.ts`: Antigravity, Cursor), and the code sign-ins of
//!   `cli-code-login.ts` (a device code, a link, or a pasted code). When the CLI ends well, the provider starts again
//!   with the new sign-in (`#authenticateClient`, `#activateProviderClient`).
//! - `captureBrowser` (`browser-capture.ts`) and the `open` shim of `acp-sign-in.ts`: the sign-in page that the CLI
//!   would open goes to `open_page` (the system browser here, a private tab of the host for a peer).
//!
//! Only the providers that the Rust app runs have a CLI flow (Codex, Claude, Grok, Kimi, Antigravity, Cursor); any
//! other provider is checked again (`external`). No sign-in link, code or token is logged.
use super::*;
use codebot_providers::acp_sign_in::{self, Action as AcpAction, SignInFlow, SignInOptions, SignInPageSite};
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::sync::mpsc;

/// `openExternal` / `openPage`: opens a sign-in page; the error is the text to show.
pub type OpenPage = Arc<dyn Fn(String) -> BoxFuture<Result<(), String>> + Send + Sync>;

pub(super) const CLI_LOGIN_TIMEOUT: Duration = Duration::from_millis(10 * 60_000);
const CODEX_LOGIN_TIMEOUT: Duration = Duration::from_millis(10 * 60_000);
const PROMPT_TIMEOUT: Duration = Duration::from_millis(30_000);
const PAGE_POLL: Duration = Duration::from_millis(250);
const SAVED_SIGN_IN_POLL: Duration = Duration::from_millis(1_000);
const KILL_GRACE: Duration = Duration::from_millis(2_000);
const MAX_OUTPUT_CHARS: usize = 64 * 1024;
const MAX_CODE_LENGTH: usize = 2048;
const UNVERIFIED: &str = "CodeBot could not verify the ChatGPT connection. Try again.";

/// The sign-ins that run now (`#codexLogin`, `#cliLogin`).
#[derive(Default)]
pub(super) struct SignIns {
    codex: Mutex<Option<Arc<CodexLogin>>>,
    cli: Mutex<HashMap<String, Arc<CliLogin>>>,
}

/// `PendingCodexLogin`.
struct CodexLogin {
    client: Arc<ClientHandle>,
    cli: CliInfo,
    login_id: String,
    completing: AtomicBool,
    ended: watch::Sender<Option<bool>>,
    timer: Mutex<Option<tokio::task::AbortHandle>>,
}

impl CodexLogin {
    fn end(&self, signed_in: bool) {
        if let Some(timer) = lock(&self.timer).take() {
            timer.abort();
        }
        self.ended.send_if_modified(|ended| {
            if ended.is_some() {
                return false;
            }
            *ended = Some(signed_in);
            true
        });
    }
}

/// The flow of a code sign-in: what the CLI shows (`CliCodePrompt["flow"]`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum CodeFlow {
    Device,
    Paste,
    Link,
}

/// `CliCodePrompt`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum CodePrompt {
    Device { user_code: String, verification_url: String, verification_url_complete: Option<String> },
    Paste { verification_url: String },
    Link { verification_url: String },
}

type Prompt = Result<Option<CodePrompt>, String>;

fn first_prompt(sender: &watch::Sender<Option<Prompt>>, prompt: Prompt) -> bool {
    sender.send_if_modified(|kept| {
        let first = kept.is_none();
        if first {
            *kept = Some(prompt);
        }
        first
    })
}

/// `PendingCliLogin`.
struct CliLogin {
    cli: CliInfo,
    child: Option<Arc<LoginChild>>,
    /// The temporary folders of the browser capture and the `open` shim.
    folders: Vec<PathBuf>,
    /// The code input of a paste sign-in (`code.submit`).
    paste: Option<PasteInput>,
    /// The prompt of a code sign-in: `None` while the CLI has not shown it.
    prompt: watch::Receiver<Option<Result<Option<CodePrompt>, String>>>,
    /// The end of the task: `Some(true)` when the provider runs with the new sign-in.
    settled: watch::Sender<Option<bool>>,
    task: Mutex<Option<tokio::task::AbortHandle>>,
    cancelled: AtomicBool,
}

impl CliLogin {
    fn settle(&self, signed_in: bool) {
        self.settled.send_if_modified(|settled| {
            if settled.is_some() {
                return false;
            }
            *settled = Some(signed_in);
            true
        });
    }

    async fn release(&self) {
        if let Some(child) = &self.child {
            child.stop().await;
        }
        for folder in &self.folders {
            let _ = std::fs::remove_dir_all(folder);
        }
    }
}

pub(super) struct PasteInput {
    pub(super) child: Arc<LoginChild>,
    pub(super) piped: bool,
    pub(super) submitted: Arc<AtomicBool>,
}

/// A started sign-in CLI (`CliLoginProcess`).
pub(super) struct CliProcess {
    pub(super) child: Option<Arc<LoginChild>>,
    pub(super) folders: Vec<PathBuf>,
    pub(super) done: BoxFuture<Result<(), ProviderError>>,
    pub(super) paste: Option<PasteInput>,
    pub(super) prompt: Option<watch::Receiver<Option<Result<Option<CodePrompt>, String>>>>,
}

// ---------------------------------------------------------------- the CLI process

/// A sign-in CLI in its own process group, with its output as text.
pub(super) struct LoginChild {
    pid: Option<u32>,
    exit: watch::Receiver<Option<Option<i32>>>,
    stdin: Mutex<Option<mpsc::UnboundedSender<Vec<u8>>>>,
    stopped: AtomicBool,
}

pub(super) struct SpawnedLogin {
    pub(super) child: Arc<LoginChild>,
    stdout: mpsc::UnboundedReceiver<String>,
    stderr: mpsc::UnboundedReceiver<String>,
}

impl LoginChild {
    /// `child.stdin.write(text)`; false when the input is closed.
    pub(super) fn write(&self, bytes: Vec<u8>) -> bool {
        lock(&self.stdin).as_ref().is_some_and(|stdin| stdin.send(bytes).is_ok())
    }

    pub(super) fn close_input(&self) {
        lock(&self.stdin).take();
    }

    pub(super) fn exited(&self) -> bool {
        self.exit.borrow().is_some()
    }

    /// The exit code, when the CLI ended (`None` inside: a signal).
    pub(super) async fn wait(&self) -> Option<i32> {
        let mut exit = self.exit.clone();
        loop {
            if let Some(code) = *exit.borrow_and_update() {
                return code;
            }
            if exit.changed().await.is_err() {
                return None;
            }
        }
    }

    /// `stopProcessTree(child)`: TERM to the group, then KILL after a grace time.
    pub(super) async fn stop(&self) {
        if self.stopped.swap(true, Ordering::SeqCst) || self.exited() {
            return;
        }
        self.close_input();
        let Some(pid) = self.pid else { return };
        signal_group(pid, "TERM").await;
        if tokio::time::timeout(KILL_GRACE, self.wait()).await.is_err() {
            signal_group(pid, "KILL").await;
        }
    }
}

#[cfg(unix)]
pub(crate) async fn signal_group(leader: u32, signal: &str) {
    let _ = tokio::process::Command::new("kill")
        .args([format!("-{signal}"), "--".into(), format!("-{leader}")])
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .await;
}

#[cfg(not(unix))]
pub(crate) async fn signal_group(leader: u32, _signal: &str) {
    let mut command = tokio::process::Command::new("taskkill");
    codebot_bridge::process::hide_console(command.as_std_mut());
    let _ = command
        .args(["/pid".to_string(), leader.to_string(), "/t".into(), "/f".into()])
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .await;
}

/// Starts a sign-in CLI: `cliSpawnTarget(executable, argv)` with the app's environment and `env` over it.
pub(super) fn spawn_login(io: &tokio::runtime::Handle, executable: &str, argv: &[String], env: &[(String, String)]) -> Result<SpawnedLogin, String> {
    let _entered = io.enter();
    let platform = codebot_providers::process::Platform::current();
    let comspec = std::env::var("ComSpec").ok();
    let target = codebot_providers::process::cli_spawn_target(executable, argv, platform, comspec.as_deref());
    let mut command = tokio::process::Command::new(&target.command);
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
        .envs(env.iter().map(|(key, value)| (key, value)))
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true);
    let mut child = codebot_bridge::process::start_installed(|| command.spawn()).map_err(|error| error.to_string())?;
    let pid = child.id();
    let mut stdin = child.stdin.take();
    let stdout = child.stdout.take();
    let stderr = child.stderr.take();
    let (input, mut inputs) = mpsc::unbounded_channel::<Vec<u8>>();
    io.spawn(async move {
        while let Some(bytes) = inputs.recv().await {
            let Some(writer) = stdin.as_mut() else { break };
            if writer.write_all(&bytes).await.is_err() || writer.flush().await.is_err() {
                break;
            }
        }
        drop(stdin);
    });
    let (out_tx, out_rx) = mpsc::unbounded_channel();
    let (err_tx, err_rx) = mpsc::unbounded_channel();
    type Stream = Box<dyn tokio::io::AsyncRead + Send + Unpin>;
    let streams: [(Option<Stream>, mpsc::UnboundedSender<String>); 2] = [
        (stdout.map(|stream| Box::new(stream) as Stream), out_tx),
        (stderr.map(|stream| Box::new(stream) as Stream), err_tx),
    ];
    for (stream, sender) in streams {
        let Some(mut stream) = stream else { continue };
        io.spawn(async move {
            let mut chunk = [0u8; 8192];
            let mut pending: Vec<u8> = Vec::new();
            loop {
                match stream.read(&mut chunk).await {
                    Ok(0) | Err(_) => break,
                    Ok(read) => {
                        pending.extend_from_slice(&chunk[..read]);
                        // Keep an incomplete UTF-8 sequence for the next chunk.
                        let valid = match std::str::from_utf8(&pending) {
                            Ok(_) => pending.len(),
                            Err(error) if error.error_len().is_none() => error.valid_up_to(),
                            Err(_) => pending.len(),
                        };
                        let text = String::from_utf8_lossy(&pending[..valid]).into_owned();
                        pending.drain(..valid);
                        if !text.is_empty() && sender.send(text).is_err() {
                            break;
                        }
                    }
                }
            }
            if !pending.is_empty() {
                let _ = sender.send(String::from_utf8_lossy(&pending).into_owned());
            }
        });
    }
    let (exit_tx, exit) = watch::channel(None);
    io.spawn(async move {
        let code = child.wait().await.ok().and_then(|status| status.code());
        exit_tx.send_replace(Some(code));
    });
    Ok(SpawnedLogin {
        child: Arc::new(LoginChild { pid, exit, stdin: Mutex::new(Some(input)), stopped: AtomicBool::new(false) }),
        stdout: out_rx,
        stderr: err_rx,
    })
}

/// The app's environment with the CLI's own `PATH` and `env` over it.
pub(super) fn login_env(cli: &CliInfo, env: &[(String, String)]) -> Vec<(String, String)> {
    let mut all = cli::cli_path_environment(cli);
    all.extend(env.iter().cloned());
    all
}

/// A new private temporary folder (`mkdtemp(join(tmpdir(), "codebot-sign-in-"))`).
fn private_folder() -> Result<PathBuf, String> {
    let folder = std::env::temp_dir().join(format!("codebot-sign-in-{}", uuid::Uuid::new_v4().simple()));
    std::fs::create_dir(&folder).map_err(|error| error.to_string())?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&folder, std::fs::Permissions::from_mode(0o700));
    }
    Ok(folder)
}

fn quote_single(path: &Path) -> String {
    path.display().to_string().replace('\'', "'\\''")
}

fn write_script(path: &Path, script: &str) -> Result<(), String> {
    std::fs::write(path, script).map_err(|error| error.to_string())?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700)).map_err(|error| error.to_string())?;
    }
    Ok(())
}

fn browser_script(windows: bool, page: &Path) -> (&'static str, String) {
    if windows {
        let text = "@echo off\r\nsetlocal EnableDelayedExpansion\r\nset \"address=%~1\"\r\n>>\"%~dp0page\" echo(!address!\r\n";
        ("browser.cmd", text.to_string())
    } else {
        ("browser.sh", format!("#!/bin/sh\nprintf '%s\\n' \"$1\" >> '{}'\n", quote_single(page)))
    }
}

/// `firstPage(text)`: the first `https:` address without a user name or password.
fn first_page(text: &str) -> Option<String> {
    text.lines().find_map(|line| {
        let url = url::Url::parse(line.trim()).ok()?;
        (url.scheme() == "https" && url.username().is_empty() && url.password().is_none()).then(|| url.to_string())
    })
}

/// `captureBrowser(openPage)`: a `BROWSER` script that writes the page, and a watch that opens it with `open`.
fn capture_browser(io: &tokio::runtime::Handle, open: OpenPage) -> Result<(PathBuf, Vec<(String, String)>, tokio::task::AbortHandle), String> {
    let folder = private_folder()?;
    let page = folder.join("page");
    let (name, script) = browser_script(cfg!(windows), &page);
    let command = folder.join(name);
    write_script(&command, &script)?;
    let task = io.spawn(async move {
        loop {
            if let Ok(text) = tokio::fs::read_to_string(&page).await
                && let Some(url) = first_page(&text)
            {
                codebot_runtime::redaction::register_secret_value(&url, false);
                let _ = open(url).await;
                return;
            }
            tokio::time::sleep(PAGE_POLL).await;
        }
    });
    Ok((folder, vec![("BROWSER".to_string(), command.display().to_string())], task.abort_handle()))
}

/// `waitForSignInProcess(child, command)`: the CLI must end with code 0 in time; `failure_text` reads its output.
async fn wait_for_sign_in(
    child: Arc<LoginChild>,
    mut output: Option<mpsc::UnboundedReceiver<String>>,
    timeout: Duration,
    failure_text: Option<fn(&str) -> Option<String>>,
    provider: &str,
) -> Result<(), ProviderError> {
    let read = async {
        let mut text = String::new();
        if let Some(output) = output.as_mut() {
            while let Some(chunk) = output.recv().await {
                if text.len() < MAX_OUTPUT_CHARS {
                    text.push_str(&chunk);
                }
            }
        }
        text
    };
    let waited = tokio::time::timeout(timeout, async { tokio::join!(child.wait(), read) }).await;
    match waited {
        Ok((Some(0), _)) => Ok(()),
        Ok((code, text)) => {
            if let Some(message) = failure_text.and_then(|failure| failure(&text)) {
                return Err(ProviderError::SignIn(message));
            }
            let code = code.map_or_else(|| "unknown".to_string(), |code| code.to_string());
            Err(ProviderError::Other(format!("{} sign-in exited with code {code}.", label(provider))))
        }
        Err(_) => {
            child.stop().await;
            Err(ProviderError::Other(text("error.provider.acpSignInTimedOut")))
        }
    }
}

/// `claudeSignInFailure(output)`.
fn claude_sign_in_failure(output: &str) -> Option<String> {
    let lower = output.to_lowercase();
    (lower.contains("couldn't save your login") || lower.contains("couldn\u{2019}t save your login") || lower.contains("couldnt save your login"))
        .then(|| text("error.provider.claudeLoginNotSaved"))
}

// ---------------------------------------------------------------- the code prompt (`cli-code-login.ts`)

/// `stripTerminalCodes(value)`.
fn strip_terminal_codes(value: &str) -> String {
    let chars: Vec<char> = value.chars().collect();
    let mut result = String::new();
    let mut index = 0;
    while index < chars.len() {
        let character = chars[index];
        if character == '\u{1b}' && chars.get(index + 1) == Some(&']') {
            index += 2;
            while index < chars.len() && chars[index] != '\u{7}' && chars[index] != '\u{1b}' {
                index += 1;
            }
            index += if chars.get(index) == Some(&'\u{1b}') { 2 } else { 1 };
            result.push(' ');
            continue;
        }
        if character == '\u{1b}' && chars.get(index + 1) == Some(&'[') {
            index += 2;
            while index < chars.len() && !chars[index].is_ascii_alphabetic() {
                index += 1;
            }
            index += 1;
            continue;
        }
        result.push(if character == '\r' { '\n' } else { character });
        index += 1;
    }
    result
}

fn regex(pattern: &'static str) -> regex::Regex {
    regex::Regex::new(pattern).expect("valid regex")
}

/// `parseCliCodePrompt(flow, output)`.
fn parse_code_prompt(flow: CodeFlow, output: &str) -> Option<CodePrompt> {
    let text = strip_terminal_codes(output);
    if flow == CodeFlow::Device
        && let Some(event) = device_code_event(&text)
    {
        return Some(event);
    }
    let open_url = if flow == CodeFlow::Device {
        regex(r#"(?i)\bopen:[ \t]*(https://[^\s"'<>]+)[\s"'<>]"#).captures(&text).map(|found| found[1].to_string())
    } else {
        None
    };
    let url = open_url.or_else(|| regex(r#"https://[^\s"'<>]+[\s"'<>]"#).find(&text).map(|found| {
        let found = found.as_str();
        found[..found.len() - found.chars().last().map_or(0, char::len_utf8)].to_string()
    }))?;
    let parsed = url::Url::parse(&url).ok()?;
    match flow {
        CodeFlow::Paste => regex(r"(?i)paste (?:the authorization )?code")
            .is_match(&text)
            .then(|| CodePrompt::Paste { verification_url: parsed.to_string() }),
        CodeFlow::Link => Some(CodePrompt::Link { verification_url: parsed.to_string() }),
        CodeFlow::Device => {
            let user_code = code_after_confirm_line(&text).or_else(|| code_on_enter_line(&text))?;
            let mut base = parsed.clone();
            base.set_query(None);
            Some(CodePrompt::Device {
                user_code,
                verification_url: base.to_string(),
                verification_url_complete: parsed.query().is_some().then(|| parsed.to_string()),
            })
        }
    }
}

/// `codeAfterConfirmLine(text)`.
fn code_after_confirm_line(text: &str) -> Option<String> {
    let lines: Vec<&str> = text.split('\n').map(str::trim).collect();
    let confirm = lines.iter().position(|line| regex(r"(?i)confirm this code|enter this one-time code").is_match(line))?;
    let rest = if lines.len() > confirm + 1 { &lines[confirm + 1..lines.len() - 1] } else { &[][..] };
    let code = rest.iter().find(|line| !line.is_empty())?;
    regex(r"^[A-Z0-9]{3,12}(?:-[A-Z0-9]{3,12})*$").is_match(code).then(|| code.to_string())
}

/// `deviceCodeEvent(text)`: a JSON line `{ type: "verification_url", data: { verification_url, user_code } }`.
fn device_code_event(text: &str) -> Option<CodePrompt> {
    let lines: Vec<&str> = text.split('\n').collect();
    let complete = if lines.is_empty() { &[][..] } else { &lines[..lines.len() - 1] };
    for line in complete {
        let Ok(event) = serde_json::from_str::<Value>(line.trim()) else { continue };
        if event.get("type").and_then(Value::as_str) != Some("verification_url") {
            continue;
        }
        let data = event.get("data");
        let (Some(url), Some(user_code)) = (
            data.and_then(|data| data.get("verification_url")).and_then(Value::as_str),
            data.and_then(|data| data.get("user_code")).and_then(Value::as_str),
        ) else {
            continue;
        };
        if !regex(r"^[A-Za-z0-9]{3,12}(?:-[A-Za-z0-9]{3,12})*$").is_match(user_code) {
            continue;
        }
        let Ok(page) = url::Url::parse(url) else { continue };
        if page.scheme() != "https" {
            continue;
        }
        let mut base = page.clone();
        base.set_query(None);
        return Some(CodePrompt::Device {
            user_code: user_code.to_string(),
            verification_url: base.to_string(),
            verification_url_complete: page.query().is_some().then(|| page.to_string()),
        });
    }
    None
}

/// `codeOnEnterLine(text)`.
fn code_on_enter_line(text: &str) -> Option<String> {
    regex(r"(?i)enter (?:this )?code(?:[^:\n]*:)?[ \t]*([A-Z0-9]{3,12}(?:-[A-Z0-9]{3,12})*)[ \t]*\n")
        .captures(text)
        .map(|found| found[1].to_string())
}

/// `normalizePastedCode(code)`.
pub fn normalize_pasted_code(code: &str) -> Result<String, String> {
    let value = code.trim();
    if value.is_empty() || value.encode_utf16().count() > MAX_CODE_LENGTH || value.chars().any(|c| (c as u32) < 0x20 || c as u32 == 0x7f) {
        return Err(text("error.provider.codeLoginBadCode"));
    }
    Ok(value.to_string())
}

pub(super) fn prompt_json(prompt: &CodePrompt, expires_at: f64) -> Value {
    match prompt {
        CodePrompt::Device { user_code, verification_url, verification_url_complete } => {
            let mut value = json!({
                "kind": "code",
                "userCode": user_code,
                "verificationUrl": verification_url,
                "expiresAt": expires_at,
            });
            if let Some(complete) = verification_url_complete {
                value["verificationUrlComplete"] = json!(complete);
            }
            value
        }
        CodePrompt::Paste { verification_url } => {
            json!({ "kind": "paste", "verificationUrl": verification_url, "expiresAt": expires_at })
        }
        CodePrompt::Link { verification_url } => {
            json!({ "kind": "link", "verificationUrl": verification_url, "expiresAt": expires_at })
        }
    }
}

// ---------------------------------------------------------------- the provider commands

/// `driver.signIn.kind` of the drivers that the Rust app runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SignInKind {
    Browser,
    CliCommand,
    AcpAuthenticate,
    Terminal,
    MuseDevice,
    External,
}

fn sign_in_kind(provider: &str) -> SignInKind {
    match provider {
        "codex" => SignInKind::Browser,
        "claude" | "grok" | "kimi" | "copilot" | "hermes" => SignInKind::CliCommand,
        "antigravity" | "cursor" | "cline" | "devin" | "mistral" => SignInKind::AcpAuthenticate,
        "pi" => SignInKind::Terminal,
        "muse" => SignInKind::MuseDevice,
        _ => SignInKind::External,
    }
}

/// `driver.codeSignIn`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CodeSignIn {
    CodexDevice,
    MuseDevice,
    Cli { flow: CodeFlow, piped: bool, close_input: bool },
    /// `kind: "acp-delegated"`: the agent gives a sign-in link that the app shows (Mistral).
    AcpDelegated,
}

fn code_sign_in(provider: &str) -> Option<CodeSignIn> {
    match provider {
        "codex" => Some(CodeSignIn::CodexDevice),
        "muse" => Some(CodeSignIn::MuseDevice),
        "claude" => Some(CodeSignIn::Cli { flow: CodeFlow::Paste, piped: false, close_input: false }),
        "grok" | "kimi" => Some(CodeSignIn::Cli { flow: CodeFlow::Device, piped: false, close_input: false }),
        "antigravity" => Some(CodeSignIn::Cli { flow: CodeFlow::Paste, piped: true, close_input: false }),
        "cursor" => Some(CodeSignIn::Cli { flow: CodeFlow::Link, piped: false, close_input: false }),
        "cline" => Some(CodeSignIn::Cli { flow: CodeFlow::Device, piped: false, close_input: false }),
        "copilot" | "hermes" => Some(CodeSignIn::Cli { flow: CodeFlow::Device, piped: false, close_input: true }),
        "mistral" => Some(CodeSignIn::AcpDelegated),
        _ => None,
    }
}

/// `HERMES_NOUS_SIGN_IN`: the Nous Portal sign-in of Hermes.
const HERMES_NOUS_SIGN_IN: [&str; 5] = ["auth", "add", "nous", "--type", "oauth"];

fn pairs(values: &[(&str, &str)]) -> Vec<(String, String)> {
    values.iter().map(|(key, value)| (key.to_string(), value.to_string())).collect()
}

/// `antigravityGeminiHome({ ...process.env, ...accountEnvironment })`: an added account has its own `GEMINI_HOME`.
pub(super) fn gemini_home_in(account: &[(String, String)]) -> PathBuf {
    let home = std::env::home_dir().unwrap_or_default();
    let own = account.iter().rev().find(|(name, _)| name == "GEMINI_HOME").map(|(_, value)| value.clone());
    super::super::antigravity::gemini_home(own.or_else(|| std::env::var("GEMINI_HOME").ok()).as_deref(), &home)
}

/// `kimiLoginEnv(base, cli, region)`.
fn kimi_login_env(code: bool, cli: &CliInfo, region: &str) -> Vec<(String, String)> {
    let mut env = pairs(&[("KIMI_CLI_NO_AUTO_UPDATE", "1")]);
    if code && !cfg!(windows) {
        env.push(("BROWSER".into(), "true".into()));
    }
    if codebot_providers::kimi::is_python_kimi_cli(&cli.version) {
        let mut region: Vec<(String, String)> =
            codebot_providers::kimi::kimi_python_login_env(region == "global").into_iter().collect();
        region.sort();
        env.extend(region);
    }
    env
}

/// `kimiLoginArgs(cli, env, { code, region })`: the arguments that this Kimi CLI takes, from `kimi login --help`.
async fn kimi_login_args(cli: &CliInfo, env: &[(String, String)], code: bool, region: &str) -> Result<Vec<String>, ProviderError> {
    let platform = codebot_providers::process::Platform::current();
    let target = codebot_providers::process::cli_spawn_target(&cli.executable, &["login".into(), "--help".into()], platform, None);
    let mut command = tokio::process::Command::new(&target.command);
    #[cfg(windows)]
    if target.windows_verbatim {
        for argument in &target.args {
            command.raw_arg(argument);
        }
    } else {
        command.args(&target.args);
    }
    #[cfg(not(windows))]
    command.args(&target.args);
    command
        .envs(login_env(cli, env))
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true);
    codebot_bridge::process::hide_console(command.as_std_mut());
    let probe = tokio::time::timeout(Duration::from_secs(10), command.output()).await;
    let help = match probe {
        Ok(Ok(output)) => {
            let raw = format!("{}\n{}", String::from_utf8_lossy(&output.stdout), String::from_utf8_lossy(&output.stderr));
            strip_terminal_codes(&raw)
        }
        _ if code => return Err(ProviderError::Other(with_provider("error.provider.noCodeSignIn", "kimi"))),
        _ => String::new(),
    };
    if regex(r"(?i)\bkimi\b").is_match(&help) {
        if regex(r"--json(?:\s|[,=]|$)").is_match(&help) {
            return Ok(if code { vec!["login".into(), "--json".into()] } else { vec!["login".into()] });
        }
        if regex(r"--region\b").is_match(&help) && help.contains("device-code") {
            return Ok(vec!["login".into(), "--region".into(), region.to_string()]);
        }
    }
    if !code {
        return Ok(vec!["login".into()]);
    }
    Err(ProviderError::Other(with_provider("error.provider.noCodeSignIn", "kimi")))
}

/// `kimiSavedSignIn`: the version of the saved Kimi sign-in.
fn kimi_saved_version(cli: &CliInfo, env: &[(String, String)]) -> Option<String> {
    let seen: codebot_providers::kimi::Env = env.iter().cloned().collect();
    let env = codebot_providers::kimi::process_env_with(&seen);
    codebot_providers::kimi::saved_sign_in_version(
        codebot_providers::kimi::is_python_kimi_cli(&cli.version),
        &env,
        &codebot_providers::kimi::home_directory(),
    )
}

/// `orNewSavedSignIn(done, watch)`: the CLI ends well, or the saved sign-in changes.
fn or_new_saved_sign_in(
    done: BoxFuture<Result<(), ProviderError>>,
    saved: Option<(CliInfo, Vec<(String, String)>)>,
) -> BoxFuture<Result<(), ProviderError>> {
    let Some((cli, env)) = saved else { return done };
    let before = kimi_saved_version(&cli, &env);
    Box::pin(async move {
        let watch = async {
            loop {
                tokio::time::sleep(SAVED_SIGN_IN_POLL).await;
                let now = kimi_saved_version(&cli, &env);
                if now.is_some() && now != before {
                    return;
                }
            }
        };
        tokio::select! {
            result = done => match result {
                Ok(()) => Ok(()),
                Err(error) => {
                    let now = kimi_saved_version(&cli, &env);
                    if now.is_some() && now != before { Ok(()) } else { Err(error) }
                }
            },
            () = watch => Ok(()),
        }
    })
}

// ---------------------------------------------------------------- the runtime

impl ProviderRuntime {
    fn codex_login(&self) -> Option<Arc<CodexLogin>> {
        lock(&self.sign_ins.codex).clone()
    }

    /// A sign-in of the provider runs.
    pub(super) fn signs_in(&self, provider: &str) -> bool {
        self.cli_login(provider).is_some() || (provider == "codex" && self.codex_login().is_some())
    }

    /// The providers whose sign-in runs now.
    pub(super) fn signing_in(&self) -> HashSet<String> {
        let mut providers: HashSet<String> = lock(&self.sign_ins.cli).keys().cloned().collect();
        if self.codex_login().is_some() {
            providers.insert("codex".into());
        }
        providers
    }

    /// How many sign-ins run now.
    pub(super) fn sign_in_count(&self) -> usize {
        lock(&self.sign_ins.cli).len() + usize::from(self.codex_login().is_some())
    }

    fn cli_login(&self, provider: &str) -> Option<Arc<CliLogin>> {
        lock(&self.sign_ins.cli).get(provider).cloned()
    }

    /// `connectProvider(provider, openExternal, region)`.
    pub async fn connect_provider(&self, provider: &str, open: OpenPage, region: &str) -> Result<Value, ProviderError> {
        self.connect_provider_on(provider, open, false, region).await
    }

    /// `#connectProvider(provider, openExternal, onHost, region)`.
    async fn connect_provider_on(&self, provider: &str, open: OpenPage, on_host: bool, region: &str) -> Result<Value, ProviderError> {
        let state_of = |runtime: &Self| runtime.state().row(provider).as_ref().and_then(st::row_state).map(str::to_string);
        let before = state_of(self);
        let start = {
            let mut state = self.state();
            state.start_failures.remove(provider);
            state.provider_starts.get(provider).cloned()
        };
        if let Some(start) = &start {
            let _ = start.wait().await;
            let state = self.state();
            if state.has_client(provider) && state.accounts.contains_key(provider) {
                drop(state);
                return Ok(self.status());
            }
        }
        let mut waited = false;
        loop {
            let refresh = self.state().provider_refresh.clone();
            let Some(refresh) = refresh else { break };
            waited = true;
            let _ = refresh.wait().await;
        }
        if waited
            && !matches!(before.as_deref(), Some("available" | "checking"))
            && state_of(self).as_deref() == Some("available")
        {
            return Ok(self.status());
        }
        let phase = self.state().status.get("phase").and_then(Value::as_str).unwrap_or_default().to_string();
        if start.is_none() && (phase == "starting" || phase == "restarting") {
            return Ok(self.status());
        }
        let runtime = self.arc();
        let target = provider.to_string();
        let region = region.to_string();
        self.run_provider_connection_command(provider, true, move || {
            Box::pin(async move { runtime.sign_in(&target, open, on_host, &region).await })
        })
        .await
    }

    /// `#signIn(provider, signIn, openExternal, onHost, region)`.
    async fn sign_in(&self, provider: &str, open: OpenPage, on_host: bool, region: &str) -> Result<Value, ProviderError> {
        match sign_in_kind(provider) {
            SignInKind::Browser => {
                self.cancel_codex_login(None, None).await;
                self.start_codex_browser(open).await?;
                Ok(self.status())
            }
            SignInKind::CliCommand => {
                self.cancel_cli_login(provider, None).await;
                let capture = on_host || provider == "claude";
                let region = region.to_string();
                let io = self.io.clone();
                let owner = provider.to_string();
                self.start_cli_login(provider, move |cli| {
                    Box::pin(async move { spawn_cli_sign_in(&io, &owner, &cli, &region, capture.then_some(open), &[]).await })
                })
                .await?;
                Ok(self.status())
            }
            SignInKind::AcpAuthenticate => {
                let fresh = provider == "antigravity"
                    && self.state().row(provider).as_ref().and_then(st::row_state) == Some("available")
                    && !self.has_provider_key("antigravity");
                if fresh && self.hooks().is_provider_busy(provider) {
                    return Err(ProviderError::Other(with_provider("error.provider.cliBusyReconnect", provider)));
                }
                self.cancel_cli_login(provider, None).await;
                let io = self.io.clone();
                let owner = provider.to_string();
                let page = (provider == "antigravity" && google_sign_in_by_codebot(cfg!(windows), on_host)).then_some(open);
                self.start_cli_login(provider, move |cli| {
                    Box::pin(async move { start_acp_authentication(&io, &owner, &cli, fresh, page, false, &[]).await })
                })
                .await?;
                Ok(self.status())
            }
            SignInKind::Terminal => {
                self.cancel_cli_login(provider, None).await;
                let io = self.io.clone();
                self.start_cli_login(provider, move |cli| Box::pin(async move { start_terminal_login(&io, &cli).await })).await?;
                Ok(self.status())
            }
            SignInKind::MuseDevice => {
                let started = self.start_provider_code(provider, CodeSignIn::MuseDevice).await?;
                if started.get("kind").and_then(Value::as_str) != Some("code") {
                    return Ok(self.status());
                }
                let url = started
                    .get("verificationUrlComplete")
                    .and_then(Value::as_str)
                    .or_else(|| started.get("verificationUrl").and_then(Value::as_str))
                    .unwrap_or_default()
                    .to_string();
                if let Err(message) = open(url).await {
                    self.cancel_cli_login(provider, None).await;
                    return Err(ProviderError::Other(message));
                }
                Ok(self.status())
            }
            SignInKind::External => self.reprobe_provider(provider, false).await,
        }
    }

    /// `signInProviderOnHost(provider, openPage, atHost)`: the sign-in for a peer, until it ends.
    pub async fn sign_in_provider_on_host(&self, provider: &str, open: OpenPage) -> Result<(), ProviderError> {
        self.connect_provider_on(provider, open, true, "global").await?;
        let pending = if sign_in_kind(provider) == SignInKind::Browser {
            self.codex_login_settled().await
        } else {
            self.cli_login_settled(provider).await
        };
        let signed_in = pending.unwrap_or_else(|| {
            let state = self.state();
            state.has_client(provider) && state.accounts.contains_key(provider)
        });
        if signed_in {
            return Ok(());
        }
        let message = self
            .state()
            .row(provider)
            .and_then(|row| row.get("message").and_then(Value::as_str).map(str::to_string))
            .unwrap_or_else(|| with_provider("error.provider.hostSignInEnded", provider));
        Err(ProviderError::Other(message))
    }

    /// `cancelProviderSignIn(provider)`.
    pub async fn cancel_provider_sign_in(&self, provider: &str) -> Result<Value, ProviderError> {
        let runtime = self.arc();
        let target = provider.to_string();
        self.run_provider_connection_command(provider, true, move || {
            Box::pin(async move {
                if sign_in_kind(&target) == SignInKind::Browser {
                    runtime.cancel_codex_login(None, None).await;
                } else {
                    runtime.cancel_cli_login(&target, None).await;
                }
                Ok(runtime.status())
            })
        })
        .await
    }

    /// `startProviderCodeLogin(provider, onThisComputer)`.
    pub async fn start_provider_code_login(&self, provider: &str, on_this_computer: bool) -> Result<Value, ProviderError> {
        let Some(code) = code_sign_in(provider) else {
            return Err(ProviderError::Other(with_provider("error.provider.noCodeSignIn", provider)));
        };
        let start = self.state().provider_starts.get(provider).cloned();
        if let Some(start) = start {
            let _ = start.wait().await;
        }
        let runtime = self.arc();
        let target = provider.to_string();
        self.run_provider_connection_command(provider, true, move || {
            Box::pin(async move {
                if on_this_computer && cfg!(windows) && target == "claude" {
                    return runtime.start_captured_link_sign_in(&target).await;
                }
                runtime.start_provider_code(&target, code).await
            })
        })
        .await
    }

    async fn start_captured_link_sign_in(&self, provider: &str) -> Result<Value, ProviderError> {
        self.cancel_cli_login(provider, None).await;
        let io = self.io.clone();
        let owner = provider.to_string();
        self.start_cli_login(provider, move |cli| {
            Box::pin(async move {
                let (sender, prompt) = watch::channel(None);
                let sender = Arc::new(sender);
                let link = Arc::clone(&sender);
                let open: OpenPage = Arc::new(move |url| {
                    first_prompt(&link, Ok(Some(CodePrompt::Link { verification_url: url })));
                    Box::pin(async { Ok(()) })
                });
                let mut process = spawn_cli_sign_in(&io, &owner, &cli, "global", Some(open), &[]).await?;
                let late = Arc::clone(&sender);
                let child = process.child.clone();
                let timer = io.spawn(async move {
                    tokio::time::sleep(PROMPT_TIMEOUT).await;
                    if first_prompt(&late, Err(text("error.provider.codeLoginNoLink")))
                        && let Some(child) = child
                    {
                        child.stop().await;
                    }
                });
                let done = process.done;
                process.done = Box::pin(async move {
                    let result = done.await;
                    timer.abort();
                    first_prompt(&sender, result.as_ref().map(|()| None).map_err(ProviderError::message));
                    result
                });
                process.prompt = Some(prompt);
                Ok(process)
            })
        })
        .await?;
        self.code_prompt(provider).await
    }

    /// `#startProviderCode(provider, codeSignIn)`.
    async fn start_provider_code(&self, provider: &str, code: CodeSignIn) -> Result<Value, ProviderError> {
        match code {
            CodeSignIn::CodexDevice => {
                self.cancel_codex_login(None, None).await;
                self.start_codex_device().await
            }
            CodeSignIn::MuseDevice => {
                self.cancel_cli_login(provider, None).await;
                self.start_cli_login(provider, move |cli| Box::pin(async move { start_muse_device_login(&cli).await })).await?;
                self.code_prompt(provider).await
            }
            CodeSignIn::Cli { flow, piped, close_input } => {
                self.cancel_cli_login(provider, None).await;
                if flow == CodeFlow::Paste && !piped && !cfg!(target_os = "linux") {
                    return Err(ProviderError::Other(text("error.provider.codeLoginUnsupported")));
                }
                let io = self.io.clone();
                let owner = provider.to_string();
                self.start_cli_login(provider, move |cli| {
                    Box::pin(async move { start_cli_code_login(&io, &owner, &cli, flow, piped, close_input, &[]).await })
                })
                .await?;
                self.code_prompt(provider).await
            }
            CodeSignIn::AcpDelegated => {
                self.cancel_cli_login(provider, None).await;
                let io = self.io.clone();
                let owner = provider.to_string();
                self.start_cli_login(provider, move |cli| {
                    Box::pin(async move { start_acp_authentication(&io, &owner, &cli, false, None, true, &[]).await })
                })
                .await?;
                self.code_prompt(provider).await
            }
        }
    }

    /// `startCode`'s answer: the prompt that the CLI showed, or `connected` when it ended at once.
    async fn code_prompt(&self, provider: &str) -> Result<Value, ProviderError> {
        let Some(login) = self.cli_login(provider) else {
            return Err(ProviderError::Other(text("error.provider.codeLoginNoLink")));
        };
        let expires_at = now_ms() + CLI_LOGIN_TIMEOUT.as_millis() as f64;
        let mut prompt = login.prompt.clone();
        let found = loop {
            if let Some(found) = prompt.borrow_and_update().clone() {
                break found;
            }
            if prompt.changed().await.is_err() {
                break Err(text("error.provider.codeLoginNoLink"));
            }
        };
        match found {
            Ok(None) => Ok(json!({ "kind": "connected" })),
            Ok(Some(prompt)) => Ok(prompt_json(&prompt, expires_at)),
            Err(message) => Err(ProviderError::Other(message)),
        }
    }

    /// `submitProviderCodeLogin(provider, code)`.
    pub fn submit_provider_code_login(&self, provider: &str, code: &str) -> Result<Value, ProviderError> {
        let not_waiting = || ProviderError::Other(text("error.provider.codeLoginNotWaiting"));
        let login = self.cli_login(provider).ok_or_else(not_waiting)?;
        let paste = login.paste.as_ref().ok_or_else(not_waiting)?;
        let value = normalize_pasted_code(code).map_err(ProviderError::Other)?;
        codebot_runtime::redaction::register_secret_value(&value, false);
        if paste.child.exited() {
            return Err(not_waiting());
        }
        paste.submitted.store(true, Ordering::SeqCst);
        let line = format!("{value}{}", if paste.piped { "\n" } else { "\r" });
        if !paste.child.write(line.into_bytes()) {
            return Err(not_waiting());
        }
        Ok(self.status())
    }

    /// `cancelProviderCodeLogin(provider)`.
    pub async fn cancel_provider_code_login(&self, provider: &str) -> Result<Value, ProviderError> {
        let Some(code) = code_sign_in(provider) else { return Ok(self.status()) };
        let runtime = self.arc();
        let target = provider.to_string();
        self.run_provider_connection_command(provider, true, move || {
            Box::pin(async move {
                match code {
                    CodeSignIn::CodexDevice => runtime.cancel_codex_login(None, None).await,
                    CodeSignIn::Cli { .. } | CodeSignIn::MuseDevice | CodeSignIn::AcpDelegated => {
                        runtime.cancel_cli_login(&target, None).await
                    }
                }
                Ok(runtime.status())
            })
        })
        .await
    }

    // ----- Codex (`CodexLoginFlow`)

    /// A started and initialized Codex client for a sign-in.
    async fn codex_sign_in_client(&self, cli: &CliInfo) -> Result<Arc<ClientHandle>, ProviderError> {
        let created = read(&self.factory)
            .create("codex", cli, self.request_timeout, &*self.context())
            .map_err(ProviderError::Other)?;
        let client = ClientHandle::new(created, Some(self.io.clone()));
        self.describe(&client, cli);
        self.bind_client(&client);
        if let Err(message) = client.start() {
            client.client.stop().await;
            return Err(ProviderError::Other(message));
        }
        self.pump(&client);
        if let Err(error) = self.initialize_client(&client, None).await {
            client.client.stop().await;
            return Err(error);
        }
        Ok(client)
    }

    /// The first part of `#withLoginClientEffect(run)`: a started Codex client, or `None` when Codex was already
    /// signed in (it is now active). The caller then runs its step and calls [`Self::codex_login_client_done`].
    async fn prepare_codex_login(&self, version: &mut Option<String>) -> Result<Option<(Arc<ClientHandle>, CliInfo)>, ProviderError> {
        let cli = self.resolve_provider_cli("codex", true).await?;
        *version = Some(cli.version.clone());
        let client = self.codex_sign_in_client(&cli).await?;
        let checked: Result<bool, ProviderError> = async {
            if self.state().has_client("codex") {
                return Ok(false);
            }
            let read = client.client.request("account/read", json!({ "refreshToken": false }), None).await;
            let account = match read {
                Ok(answer) => drivers::decode_account_for("codex", &answer).map_err(ProviderError::Other)?.account,
                Err(failure) if diag::is_auth_user_error(&failure.message()) => None,
                Err(failure) => return Err(failure.into()),
            };
            let Some(account) = account.filter(|account| {
                let kind = account.get("type").and_then(Value::as_str);
                matches!(kind, Some("chatgpt" | "apiKey")) || kind == Some(drivers::CODEX_MODEL_PROVIDER_ACCOUNT_TYPE)
            }) else {
                return Ok(false);
            };
            let disposals = self.state().disposals;
            self.activate_provider_client("codex", Arc::clone(&client), cli.clone(), account, true, disposals).await?;
            Ok(true)
        }
        .await;
        match checked {
            Ok(true) => {
                self.clear_provider_connection_state("codex");
                Ok(None)
            }
            Ok(false) => Ok(Some((client, cli))),
            Err(error) => {
                self.codex_login_client_done(&client).await;
                Err(error)
            }
        }
    }

    /// The release of `#withLoginClientEffect`: the client stops unless a sign-in waits on it or it is active.
    async fn codex_login_client_done(&self, client: &Arc<ClientHandle>) {
        let tracked = self.codex_login().is_some_and(|pending| pending.client.id == client.id);
        let active = self.state().is_current("codex", client);
        if !tracked && !active {
            client.client.stop().await;
        }
    }

    /// The failure of `#withLoginClientEffect`: shown when no sign-in waits and Codex still shows "connecting".
    fn codex_login_failed(&self, error: &ProviderError, version: Option<&str>) {
        let connecting = self
            .state()
            .row("codex")
            .is_some_and(|row| row.get("connectionState").and_then(Value::as_str) == Some("connecting"));
        if self.codex_login().is_none() && connecting {
            self.set_provider_connection_failure("codex", error, version, None, false);
        }
    }

    /// `#track(client, cli, loginId)`.
    fn track_codex_login(&self, client: Arc<ClientHandle>, cli: CliInfo, login_id: String) -> Arc<CodexLogin> {
        let pending = Arc::new(CodexLogin {
            client,
            cli,
            login_id,
            completing: AtomicBool::new(false),
            ended: watch::channel(None).0,
            timer: Mutex::new(None),
        });
        let me = self.me.clone();
        let expected = Arc::downgrade(&pending);
        let timer = tokio::spawn(async move {
            tokio::time::sleep(CODEX_LOGIN_TIMEOUT).await;
            let (Some(runtime), Some(expected)) = (me.upgrade(), expected.upgrade()) else { return };
            let spawner = Arc::clone(&runtime.spawner);
            let job = async move {
                runtime.cancel_codex_login(Some("ChatGPT connection timed out. Try again."), Some(&expected)).await;
            };
            spawner(Box::pin(job));
        });
        *lock(&pending.timer) = Some(timer.abort_handle());
        *lock(&self.sign_ins.codex) = Some(Arc::clone(&pending));
        pending
    }

    /// `startBrowser(openExternal)`.
    async fn start_codex_browser(&self, open: OpenPage) -> Result<(), ProviderError> {
        self.set_provider_connection_state("codex", true);
        let mut version = None;
        let prepared = match self.prepare_codex_login(&mut version).await {
            Ok(prepared) => prepared,
            Err(error) => {
                self.codex_login_failed(&error, version.as_deref());
                return Err(error);
            }
        };
        let Some((client, cli)) = prepared else { return Ok(()) };
        let outcome: Result<(), ProviderError> = async {
            let answer = client
                .client
                .request(
                    "account/login/start",
                    json!({
                        "type": "chatgpt",
                        "appBrand": "chatgpt",
                        "codexStreamlinedLogin": true,
                        "useHostedLoginSuccessPage": true,
                    }),
                    None,
                )
                .await?;
            let (Some(login_id), Some(auth_url)) =
                (answer.get("loginId").and_then(Value::as_str), answer.get("authUrl").and_then(Value::as_str))
            else {
                return Err(ProviderError::Other("Invalid response.".into()));
            };
            codebot_runtime::redaction::register_secret_value(auth_url, false);
            self.track_codex_login(Arc::clone(&client), cli.clone(), login_id.to_string());
            if open(auth_url.to_string()).await.is_err() {
                self.cancel_codex_login(Some("CodeBot could not open the ChatGPT connection page."), None).await;
                return Err(ProviderError::Other(text("error.provider.chatgptPageFailed")));
            }
            Ok(())
        }
        .await;
        self.codex_login_client_done(&client).await;
        if let Err(error) = &outcome {
            self.codex_login_failed(error, version.as_deref());
        }
        outcome
    }

    /// `startDevice()`.
    async fn start_codex_device(&self) -> Result<Value, ProviderError> {
        self.set_provider_connection_state("codex", true);
        let mut version = None;
        let prepared = match self.prepare_codex_login(&mut version).await {
            Ok(prepared) => prepared,
            Err(error) => {
                self.codex_login_failed(&error, version.as_deref());
                return Err(error);
            }
        };
        let Some((client, cli)) = prepared else { return Ok(json!({ "kind": "connected" })) };
        let outcome: Result<Value, ProviderError> = async {
            let answer = client
                .client
                .request("account/login/start", json!({ "type": "chatgptDeviceCode" }), None)
                .await?;
            let field = |key: &str| answer.get(key).and_then(Value::as_str).map(str::to_string);
            let (Some(login_id), Some(user_code), Some(verification_url)) =
                (field("loginId"), field("userCode"), field("verificationUrl"))
            else {
                return Err(ProviderError::Other("Invalid response.".into()));
            };
            codebot_runtime::redaction::register_secret_value(&user_code, true);
            self.track_codex_login(Arc::clone(&client), cli.clone(), login_id);
            Ok(json!({
                "kind": "code",
                "userCode": user_code,
                "verificationUrl": verification_url,
                "expiresAt": now_ms() + CODEX_LOGIN_TIMEOUT.as_millis() as f64,
            }))
        }
        .await;
        self.codex_login_client_done(&client).await;
        if let Err(error) = &outcome {
            self.codex_login_failed(error, version.as_deref());
        }
        outcome
    }

    /// `completeCodexLogin(params, source)`: the `account/login/completed` notification of a client.
    pub(super) fn complete_codex_login(&self, client: &Arc<ClientHandle>, params: &Value) {
        let Some(pending) = self.codex_login() else { return };
        if pending.client.id != client.id || pending.completing.load(Ordering::SeqCst) {
            return;
        }
        let login_id = params.get("loginId").and_then(Value::as_str);
        if login_id.is_some_and(|login_id| login_id != pending.login_id) {
            return;
        }
        pending.completing.store(true, Ordering::SeqCst);
        if let Some(timer) = lock(&pending.timer).take() {
            timer.abort();
        }
        let success = params.get("success").and_then(Value::as_bool) == Some(true);
        let error = params.get("error").and_then(Value::as_str).map(str::to_string);
        let runtime = self.arc();
        self.fork(async move {
            let _ = runtime
                .run_provider_connection_command("codex", true, {
                    let runtime = Arc::clone(&runtime);
                    move || Box::pin(async move {
                        runtime.finish_codex_login(pending, success, error).await;
                        Ok(())
                    })
                })
                .await;
        });
    }

    /// `complete(completion, source)` after the checks.
    async fn finish_codex_login(&self, pending: Arc<CodexLogin>, success: bool, error: Option<String>) {
        if !success {
            let reason = acp_sign_in::sign_in_reason(error.as_deref(), &|text: &str| redact_text(text));
            let failure = match reason {
                Some(reason) => ProviderError::SignIn(text_with("error.provider.acpSignInFailedReason", &[("reason", Param::Text(&reason))])),
                None => ProviderError::Other("ChatGPT connection was not completed. Try again.".into()),
            };
            self.fail_codex_login(&pending, failure).await;
            return;
        }
        let result: Result<(), ProviderError> = async {
            let answer = pending.client.client.request("account/read", json!({ "refreshToken": false }), None).await?;
            let account = drivers::decode_account_for("codex", &answer).map_err(ProviderError::Other)?.account;
            let kind = account.as_ref().and_then(|account| account.get("type")).and_then(Value::as_str).map(str::to_string);
            let kind = kind.as_deref();
            if kind == Some(drivers::CODEX_MODEL_PROVIDER_ACCOUNT_TYPE) {
                self.fail_codex_login(&pending, ProviderError::SignIn(text("error.provider.codexModelProvider"))).await;
                return Ok(());
            }
            let Some(account) = account.filter(|_| kind == Some("chatgpt")) else {
                return Err(ProviderError::Other(with_provider("error.provider.noAuthenticatedAccount", "codex")));
            };
            if !self.codex_login().is_some_and(|current| Arc::ptr_eq(&current, &pending)) {
                return Ok(());
            }
            let disposals = self.state().disposals;
            self.activate_provider_client("codex", Arc::clone(&pending.client), pending.cli.clone(), account, true, disposals)
                .await?;
            let mut current = lock(&self.sign_ins.codex);
            if current.as_ref().is_some_and(|current| Arc::ptr_eq(current, &pending)) {
                *current = None;
            }
            drop(current);
            pending.end(true);
            self.clear_provider_connection_state("codex");
            Ok(())
        }
        .await;
        if result.is_err() {
            self.fail_codex_login(&pending, ProviderError::Other(UNVERIFIED.into())).await;
        }
    }

    /// `#fail(pending, failure)`.
    async fn fail_codex_login(&self, pending: &Arc<CodexLogin>, failure: ProviderError) {
        {
            let mut current = lock(&self.sign_ins.codex);
            if !current.as_ref().is_some_and(|current| Arc::ptr_eq(current, pending)) {
                return;
            }
            *current = None;
        }
        pending.end(false);
        pending.client.client.stop().await;
        self.set_provider_connection_failure("codex", &failure, Some(&pending.cli.version), None, false);
    }

    /// The login client ended before the sign-in did.
    pub(super) fn codex_login_client_exited(&self, client: &Arc<ClientHandle>) {
        let Some(pending) = self.codex_login().filter(|pending| pending.client.id == client.id) else { return };
        let runtime = self.arc();
        self.fork(async move {
            runtime.fail_codex_login(&pending, ProviderError::Other("ChatGPT connection stopped. Try again.".into())).await;
        });
    }

    /// `cancel(message, expected)`.
    /// `#codexLogin.cancel(null)`.
    pub(super) async fn cancel_running_codex_login(&self) {
        self.cancel_codex_login(None, None).await;
    }

    async fn cancel_codex_login(&self, message: Option<&str>, expected: Option<&Arc<CodexLogin>>) {
        let pending = {
            let mut current = lock(&self.sign_ins.codex);
            let Some(pending) = current.clone() else { return };
            if expected.is_some_and(|expected| !Arc::ptr_eq(expected, &pending)) {
                return;
            }
            *current = None;
            pending
        };
        pending.end(false);
        let _ = pending
            .client
            .client
            .request("account/login/cancel", json!({ "loginId": pending.login_id }), Some(Duration::from_secs(5)))
            .await;
        pending.client.client.stop().await;
        match message {
            Some(message) => self.set_provider_connection_failure(
                "codex",
                &ProviderError::Other(message.to_string()),
                Some(&pending.cli.version),
                None,
                false,
            ),
            None => self.clear_provider_connection_state("codex"),
        }
    }

    /// `settled()`: `None` when no sign-in runs, else whether it signed in.
    async fn codex_login_settled(&self) -> Option<bool> {
        let pending = self.codex_login()?;
        let mut ended = pending.ended.subscribe();
        let value = ended.wait_for(Option::is_some).await.ok().and_then(|value| *value);
        Some(value.unwrap_or(false))
    }

    /// `saveCodexApiKey(apiKey)`: Codex signs in with the key (the caller checks the provider again).
    pub async fn save_codex_api_key(&self, api_key: &str) -> Result<(), ProviderError> {
        self.cancel_codex_login(None, None).await;
        let cli = self.resolve_provider_cli("codex", true).await?;
        let client = self.codex_sign_in_client(&cli).await?;
        let result: Result<(), ProviderError> = async {
            client
                .client
                .request("account/login/start", json!({ "type": "apiKey", "apiKey": api_key }), None)
                .await?;
            let answer = client.client.request("account/read", json!({ "refreshToken": false }), None).await?;
            let account = drivers::decode_account_for("codex", &answer).map_err(ProviderError::Other)?.account;
            match account.as_ref().and_then(|account| account.get("type")).and_then(Value::as_str) {
                Some("apiKey") => Ok(()),
                Some(drivers::CODEX_MODEL_PROVIDER_ACCOUNT_TYPE) => Err(ProviderError::Other(text("error.provider.codexModelProvider"))),
                _ => Err(ProviderError::Other(with_provider("error.provider.noAuthenticatedAccount", "codex"))),
            }
        }
        .await;
        client.client.stop().await;
        result
    }

    // ----- the CLI sign-ins (`CliLoginFlow`)

    /// `CliLogin.start(provider, start)`.
    async fn start_cli_login(
        &self,
        provider: &str,
        start: impl FnOnce(CliInfo) -> BoxFuture<Result<CliProcess, ProviderError>>,
    ) -> Result<(), ProviderError> {
        self.set_provider_connection_state(provider, true);
        let mut version: Option<String> = None;
        let started: Result<(), ProviderError> = async {
            let cli = self.resolve_provider_cli(provider, true).await?;
            version = Some(cli.version.clone());
            let process = start(cli.clone()).await?;
            let prompt = process.prompt.unwrap_or_else(|| watch::channel(None).1);
            let login = Arc::new(CliLogin {
                cli,
                child: process.child,
                folders: process.folders,
                paste: process.paste,
                prompt,
                settled: watch::channel(None).0,
                task: Mutex::new(None),
                cancelled: AtomicBool::new(false),
            });
            lock(&self.sign_ins.cli).insert(provider.to_string(), Arc::clone(&login));
            let runtime = self.arc();
            let owner = provider.to_string();
            let watched = Arc::clone(&login);
            let done = process.done;
            let task = self.io.spawn(async move {
                let result = done.await;
                let spawner = Arc::clone(&runtime.spawner);
                let job = async move {
                    match result {
                        Ok(()) => runtime.complete_cli_login(&owner, &watched).await,
                        Err(error) => runtime.fail_cli_login(&owner, &watched, error).await,
                    }
                };
                spawner(Box::pin(job));
            });
            *lock(&login.task) = Some(task.abort_handle());
            Ok(())
        }
        .await;
        if let Err(error) = &started {
            self.set_provider_connection_failure(provider, error, version.as_deref(), None, false);
        }
        started
    }

    fn is_current_cli_login(&self, provider: &str, login: &Arc<CliLogin>) -> bool {
        self.cli_login(provider).is_some_and(|current| Arc::ptr_eq(&current, login))
    }

    /// `#complete(provider, pending)`: the CLI signed in; the provider starts again with the new sign-in.
    async fn complete_cli_login(&self, provider: &str, login: &Arc<CliLogin>) {
        if !self.is_current_cli_login(provider, login) {
            login.settle(false);
            login.release().await;
            return;
        }
        let result: Result<bool, ProviderError> = async {
            let wait = self.long_start_wait(provider);
            let (client, account) = self.authenticate_client(provider, &login.cli, Some(wait)).await?;
            if !self.is_current_cli_login(provider, login) {
                client.client.stop().await;
                return Ok(false);
            }
            let disposals = self.state().disposals;
            self.activate_provider_client(provider, client, login.cli.clone(), account, true, disposals).await?;
            if !self.is_current_cli_login(provider, login) {
                return Ok(false);
            }
            lock(&self.sign_ins.cli).remove(provider);
            Ok(true)
        }
        .await;
        match result {
            Ok(signed_in) => {
                login.settle(signed_in);
                login.release().await;
                if signed_in {
                    self.clear_provider_connection_state(provider);
                }
            }
            Err(error) => self.fail_cli_login(provider, login, error).await,
        }
    }

    /// `#fail(provider, pending, error)`.
    async fn fail_cli_login(&self, provider: &str, login: &Arc<CliLogin>, error: ProviderError) {
        login.settle(false);
        if login.cancelled.load(Ordering::SeqCst) || !self.is_current_cli_login(provider, login) {
            login.release().await;
            return;
        }
        lock(&self.sign_ins.cli).remove(provider);
        login.release().await;
        let error = match error {
            ProviderError::Other(message) if login.paste.as_ref().is_some_and(|paste| paste.submitted.load(Ordering::SeqCst)) => {
                let _ = message;
                ProviderError::Other(text("error.provider.codeLoginRefused"))
            }
            other => other,
        };
        self.set_provider_connection_failure(provider, &error, Some(&login.cli.version), None, false);
    }

    /// `#cancelCliLogin(provider)` / `CliLogin.cancel(provider, message)`.
    pub(super) async fn cancel_cli_login(&self, provider: &str, message: Option<&str>) {
        let Some(login) = lock(&self.sign_ins.cli).remove(provider) else { return };
        login.cancelled.store(true, Ordering::SeqCst);
        if let Some(task) = lock(&login.task).take() {
            task.abort();
        }
        login.settle(false);
        login.release().await;
        match message {
            Some(message) => self.set_provider_connection_failure(
                provider,
                &ProviderError::Other(message.to_string()),
                Some(&login.cli.version),
                None,
                false,
            ),
            None => self.clear_provider_connection_state(provider),
        }
    }

    /// `CliLogin.settled(provider)`: `None` when no sign-in runs, else whether it signed in.
    async fn cli_login_settled(&self, provider: &str) -> Option<bool> {
        let login = self.cli_login(provider)?;
        let mut settled = login.settled.subscribe();
        let value = settled.wait_for(Option::is_some).await.ok().and_then(|value| *value);
        Some(value.unwrap_or(false))
    }

    /// The sign-ins end with the runtime (`dispose`).
    pub(super) fn dispose_sign_ins(&self) {
        let logins: Vec<Arc<CliLogin>> = lock(&self.sign_ins.cli).drain().map(|(_, login)| login).collect();
        let codex = lock(&self.sign_ins.codex).take();
        if let Some(codex) = &codex {
            codex.end(false);
        }
        let io = self.io.clone();
        io.spawn(async move {
            for login in logins {
                login.cancelled.store(true, Ordering::SeqCst);
                if let Some(task) = lock(&login.task).take() {
                    task.abort();
                }
                login.settle(false);
                login.release().await;
            }
            if let Some(codex) = codex {
                codex.client.client.stop().await;
            }
        });
    }
}

// ---------------------------------------------------------------- the sign-in commands

const OPEN_TERMINAL: &str = r#"on run argv
  tell application "Terminal"
    activate
    set loginTab to do script (item 1 of argv)
    return tty of loginTab
  end tell
end run"#;
const WAIT_TERMINAL: &str = r#"on run argv
  tell application "Terminal"
    repeat
      set foundBusy to false
      repeat with candidateWindow in windows
        repeat with candidateTab in tabs of candidateWindow
          if tty of candidateTab is item 1 of argv then
            if busy of candidateTab then set foundBusy to true
          end if
        end repeat
      end repeat
      if not foundBusy then return
      delay 0.2
    end repeat
  end tell
end run"#;
const CLOSE_TERMINAL: &str = r#"on run argv
  tell application "Terminal"
    repeat with candidateWindow in windows
      repeat with candidateTab in tabs of candidateWindow
        if tty of candidateTab is item 1 of argv then
          close candidateTab
          return
        end if
      end repeat
    end repeat
  end tell
end run"#;

fn successful_exit(child: Arc<LoginChild>, timeout: Duration) -> BoxFuture<Result<(), ProviderError>> {
    Box::pin(async move {
        match tokio::time::timeout(timeout, child.wait()).await {
            Ok(Some(0)) => Ok(()),
            Ok(Some(code)) => Err(ProviderError::Other(format!("Provider login stopped with code {code}."))),
            Ok(None) => Err(ProviderError::Other("Provider login stopped with a signal.".into())),
            Err(_) => {
                child.stop().await;
                Err(ProviderError::Other("Provider login timed out.".into()))
            }
        }
    })
}

async fn start_terminal_login(io: &tokio::runtime::Handle, cli: &CliInfo) -> Result<CliProcess, ProviderError> {
    let failed = || ProviderError::Other(text("error.provider.terminalLoginFailed"));
    if !cfg!(target_os = "macos") {
        let env = login_env(cli, &[]);
        let spawned = spawn_login(io, "xterm", &["-e".to_string(), cli.executable.clone()], &env).map_err(|_| failed())?;
        let child = spawned.child;
        return Ok(CliProcess { child: Some(Arc::clone(&child)), folders: Vec::new(), done: successful_exit(child, CLI_LOGIN_TIMEOUT), paste: None, prompt: None });
    }
    let command = format!("'{}'", cli.executable.replace('\'', "'\\''"));
    let opened = tokio::time::timeout(
        Duration::from_secs(30),
        tokio::process::Command::new("/usr/bin/osascript").args(["-e", OPEN_TERMINAL, &command]).output(),
    )
    .await
    .map_err(|_| failed())?
    .map_err(|_| failed())?;
    let tty = String::from_utf8_lossy(&opened.stdout).trim().to_string();
    if !regex(r"^/dev/ttys\d+$").is_match(&tty) {
        return Err(failed());
    }
    let spawned = spawn_login(io, "/usr/bin/osascript", &["-e".to_string(), WAIT_TERMINAL.to_string(), tty.clone()], &[]).map_err(|_| failed())?;
    let child = spawned.child;
    let watched = Arc::clone(&child);
    io.spawn(async move {
        watched.wait().await;
        let close = tokio::process::Command::new("/usr/bin/osascript").args(["-e", CLOSE_TERMINAL, &tty]).output();
        let _ = tokio::time::timeout(Duration::from_secs(10), close).await;
    });
    Ok(CliProcess { child: Some(Arc::clone(&child)), folders: Vec::new(), done: successful_exit(child, CLI_LOGIN_TIMEOUT), paste: None, prompt: None })
}

async fn start_muse_device_login(cli: &CliInfo) -> Result<CliProcess, ProviderError> {
    let login = super::super::muse_client::start_device_login(cli, CLI_LOGIN_TIMEOUT).await.map_err(ProviderError::Other)?;
    let prompt = CodePrompt::Device { user_code: login.user_code, verification_url: login.verification_url, verification_url_complete: None };
    let (_sender, receiver) = watch::channel(Some(Ok(Some(prompt))));
    let cancel = Arc::clone(&login.cancel);
    let finished = login.done;
    let done: BoxFuture<Result<(), ProviderError>> = Box::pin(async move {
        struct CancelOnDrop(Arc<dyn Fn() + Send + Sync>);
        impl Drop for CancelOnDrop {
            fn drop(&mut self) {
                (self.0)();
            }
        }
        let _guard = CancelOnDrop(cancel);
        finished.await.map_err(ProviderError::Other)
    });
    Ok(CliProcess { child: None, folders: Vec::new(), done, paste: None, prompt: Some(receiver) })
}

/// `spawnCliSignIn(cli, command, region, browser)`: the provider's own sign-in command (`claude auth login`,
/// `grok login`, `kimi login`). With `capture`, the page that the CLI opens goes to `open`.
pub(super) async fn spawn_cli_sign_in(
    io: &tokio::runtime::Handle,
    provider: &str,
    cli: &CliInfo,
    region: &str,
    capture: Option<OpenPage>,
    account: &[(String, String)],
) -> Result<CliProcess, ProviderError> {
    let (argv, mut env, failure_text, saved): (Vec<String>, Vec<(String, String)>, Option<fn(&str) -> Option<String>>, bool) =
        match provider {
            "claude" => {
                let env = if cli.source == CliSource::Managed { pairs(&[("DISABLE_AUTOUPDATER", "1")]) } else { Vec::new() };
                (vec!["auth".into(), "login".into(), "--claudeai".into()], env, Some(claude_sign_in_failure), false)
            }
            "grok" => (
                vec!["--no-auto-update".into(), "login".into()],
                pairs(&[("GROK_OAUTH2_REFERRER", "codebot")]),
                None,
                false,
            ),
            "codex" if !account.is_empty() => (vec!["login".into()], Vec::new(), None, false),
            "copilot" => (vec!["login".into()], pairs(&[("COPILOT_AUTO_UPDATE", "false")]), None, false),
            "hermes" => (HERMES_NOUS_SIGN_IN.iter().map(|argument| argument.to_string()).collect(), Vec::new(), None, false),
            "kimi" => {
                let env = kimi_login_env(false, cli, region);
                (kimi_login_args(cli, &env, false, region).await?, env, None, true)
            }
            other => return Err(ProviderError::Other(with_provider("error.provider.noCodeSignIn", other))),
        };
    env.extend(account.iter().cloned());
    let mut folders = Vec::new();
    let mut capture_task = None;
    if let Some(open) = capture {
        let (folder, browser, task) = capture_browser(io, open).map_err(ProviderError::Other)?;
        folders.push(folder);
        env.extend(browser);
        capture_task = Some(task);
    }
    let saved = saved.then(|| (cli.clone(), env.clone()));
    let spawned = match spawn_login(io, &cli.executable, &argv, &login_env(cli, &env)) {
        Ok(spawned) => spawned,
        Err(message) => {
            if let Some(task) = capture_task {
                task.abort();
            }
            for folder in &folders {
                let _ = std::fs::remove_dir_all(folder);
            }
            return Err(ProviderError::Other(message));
        }
    };
    let SpawnedLogin { child, stdout, stderr } = spawned;
    child.close_input();
    let waiting = Arc::clone(&child);
    let owner = provider.to_string();
    let output = merge_output(io, stdout, stderr);
    let done: BoxFuture<Result<(), ProviderError>> = Box::pin(async move {
        let result = wait_for_sign_in(waiting, Some(output), CLI_LOGIN_TIMEOUT, failure_text, &owner).await;
        if let Some(task) = capture_task {
            task.abort();
        }
        result
    });
    Ok(CliProcess { child: Some(child), folders, done: or_new_saved_sign_in(done, saved), paste: None, prompt: None })
}

/// The two output streams of a CLI as one.
fn merge_output(
    io: &tokio::runtime::Handle,
    mut stdout: mpsc::UnboundedReceiver<String>,
    mut stderr: mpsc::UnboundedReceiver<String>,
) -> mpsc::UnboundedReceiver<String> {
    let (sender, merged) = mpsc::unbounded_channel();
    let other = sender.clone();
    io.spawn(async move {
        while let Some(chunk) = stdout.recv().await {
            let _ = sender.send(chunk);
        }
    });
    io.spawn(async move {
        while let Some(chunk) = stderr.recv().await {
            let _ = other.send(chunk);
        }
    });
    merged
}

pub(super) fn google_sign_in_by_codebot(windows: bool, on_host: bool) -> bool {
    on_host || !windows
}

fn first_on_path(windows: bool, folder: &str, path: &str) -> String {
    let separator = if windows { ';' } else { ':' };
    if path.is_empty() { folder.to_owned() } else { format!("{folder}{separator}{path}") }
}

/// `startAcpAuthentication(...)`: the ACP `authenticate` dialogue (Antigravity `oauth-personal`, Cursor
/// `cursor_login`). With `page`, the Google page that the agent opens goes to it (`googleSignInByCodeBot`).
pub(super) async fn start_acp_authentication(
    io: &tokio::runtime::Handle,
    provider: &str,
    cli: &CliInfo,
    logout: bool,
    page: Option<OpenPage>,
    delegated: bool,
    account: &[(String, String)],
) -> Result<CliProcess, ProviderError> {
    start_acp_dialogue(io, provider, cli, logout, false, page, delegated, account).await
}

/// `startAcpAuthentication({ logoutOnly: true })`: the ACP sign-out of the agent (`signOut.acpLogout`).
pub(super) async fn start_acp_logout(io: &tokio::runtime::Handle, provider: &str, cli: &CliInfo) -> Result<CliProcess, ProviderError> {
    start_acp_dialogue(io, provider, cli, true, true, None, false, &[]).await
}

#[allow(clippy::too_many_arguments)]
async fn start_acp_dialogue(
    io: &tokio::runtime::Handle,
    provider: &str,
    cli: &CliInfo,
    logout: bool,
    logout_only: bool,
    page: Option<OpenPage>,
    delegated: bool,
    account: &[(String, String)],
) -> Result<CliProcess, ProviderError> {
    let acp_driver = |method: &'static str| {
        let (argv, env) = super::super::acp_drivers::launch(provider).unwrap_or_default();
        (argv, env, method)
    };
    let (argv, mut env, method) = match provider {
        "antigravity" => (
            super::super::antigravity::argv(&gemini_home_in(account)),
            pairs(&super::super::antigravity::PROCESS_ENV),
            "oauth-personal",
        ),
        "cursor" => (vec!["acp".to_string()], Vec::new(), "cursor_login"),
        "cline" => acp_driver("cline"),
        "devin" => acp_driver("devin-browser"),
        "copilot" => acp_driver(""),
        "mistral" if delegated => acp_driver("browser-auth-delegated"),
        "mistral" => acp_driver("browser-auth"),
        other => return Err(ProviderError::Other(with_provider("error.provider.noCodeSignIn", other))),
    };
    env.extend(account.iter().cloned());
    let (link_tx, link) = watch::channel::<Option<Result<Option<CodePrompt>, String>>>(None);
    let link = delegated.then_some(link);
    let mut folders = Vec::new();
    let mut opener: Option<PathBuf> = None;
    if page.is_some() {
        let folder = private_folder().map_err(ProviderError::Other)?;
        let page_file = folder.join("page");
        for name in ["open", "xdg-open"] {
            if let Err(message) = write_script(&folder.join(name), &browser_script(false, &page_file).1) {
                let _ = std::fs::remove_dir_all(&folder);
                return Err(ProviderError::Other(message));
            }
        }
        let path = login_env(cli, &[])
            .into_iter()
            .find(|(key, _)| key == "PATH")
            .map(|(_, path)| path)
            .or_else(|| std::env::var("PATH").ok())
            .unwrap_or_default();
        let joined = first_on_path(cfg!(windows), &folder.display().to_string(), &path);
        env.push(("PATH".into(), joined));
        opener = Some(folder.clone());
        folders.push(folder);
    }
    let platform = if cfg!(target_os = "macos") {
        acp_sign_in::Platform::Mac
    } else if cfg!(windows) {
        acp_sign_in::Platform::Windows
    } else {
        acp_sign_in::Platform::Linux
    };
    let options = SignInOptions {
        method_id: if logout_only { String::new() } else { method.to_string() },
        logout,
        logout_only,
        sign_out_method: (provider == "mistral").then(|| "_auth/signOut".to_string()),
        delegated,
        open_sign_in_page: page.as_ref().map(|_| SignInPageSite::Google),
        platform,
    };
    let spawned = match spawn_login(io, &cli.executable, &argv, &login_env(cli, &env)) {
        Ok(spawned) => spawned,
        Err(message) => {
            for folder in &folders {
                let _ = std::fs::remove_dir_all(folder);
            }
            return Err(ProviderError::Other(message));
        }
    };
    let SpawnedLogin { child, mut stdout, mut stderr } = spawned;
    io.spawn(async move { while stderr.recv().await.is_some() {} });
    let (mut flow, first) = SignInFlow::new(options, Box::new(|text: &str| redact_text(text)));
    let dialogue = Arc::clone(&child);
    let done: BoxFuture<Result<(), ProviderError>> = Box::pin(async move {
        let send = |message: &Value| {
            let mut message = message.clone();
            if let Some(object) = message.as_object_mut() {
                object.insert("jsonrpc".into(), json!("2.0"));
            }
            dialogue.write(format!("{message}\n").into_bytes());
        };
        let mut outcome: Option<Result<(), String>> = None;
        let handle = |actions: Vec<AcpAction>, outcome: &mut Option<Result<(), String>>, pages: &mut Vec<String>| {
            for action in actions {
                match action {
                    AcpAction::Send(message) => send(&message),
                    AcpAction::Settle(result) => {
                        if outcome.is_none() {
                            *outcome = Some(result);
                        }
                    }
                    AcpAction::OpenPage(url) => pages.push(url),
                    AcpAction::SignInUrl(url) => {
                        link_tx.send_replace(Some(Ok(Some(CodePrompt::Link { verification_url: url }))));
                    }
                    AcpAction::LoggedOut => {}
                }
            }
        };
        let mut pages: Vec<String> = Vec::new();
        handle(first, &mut outcome, &mut pages);
        let deadline = tokio::time::sleep(CLI_LOGIN_TIMEOUT);
        tokio::pin!(deadline);
        let mut buffer = String::new();
        let mut poll = tokio::time::interval(PAGE_POLL);
        let mut stdout_open = true;
        while outcome.is_none() {
            tokio::select! {
                chunk = stdout.recv(), if stdout_open => match chunk {
                    Some(chunk) => {
                        buffer.push_str(&chunk);
                        while let Some(end) = buffer.find('\n') {
                            let line: String = buffer.drain(..=end).collect();
                            let actions = flow.on_line(line.trim_end_matches(['\n', '\r']));
                            handle(actions, &mut outcome, &mut pages);
                        }
                    }
                    None => stdout_open = false,
                },
                _ = dialogue.wait(), if !stdout_open => {
                    let actions = flow.on_exit();
                    handle(actions, &mut outcome, &mut pages);
                }
                _ = poll.tick(), if opener.is_some() => {
                    if let Some(folder) = &opener
                        && let Ok(text) = tokio::fs::read_to_string(folder.join("page")).await
                    {
                        let actions = flow.on_page_text(&text);
                        handle(actions, &mut outcome, &mut pages);
                    }
                }
                () = &mut deadline => {
                    let actions = flow.on_timeout();
                    handle(actions, &mut outcome, &mut pages);
                }
            }
            for url in pages.drain(..) {
                if let Some(open) = &page
                    && open(url).await.is_err()
                {
                    let message = if cfg!(target_os = "linux") {
                        text("error.provider.geminiBrowserUnavailable")
                    } else {
                        text("error.provider.geminiBrowserOpenFailed")
                    };
                    outcome.get_or_insert(Err(message));
                }
            }
        }
        dialogue.stop().await;
        match outcome.unwrap_or(Ok(())) {
            Ok(()) => Ok(()),
            Err(message) => Err(ProviderError::SignIn(message)),
        }
    });
    Ok(CliProcess { child: Some(child), folders, done, paste: None, prompt: link })
}

/// `startCliCodeLogin(...)` (and the ACP-free code sign-ins of the drivers): the CLI shows a device code, a link, or
/// a page whose code the person pastes.
pub(super) async fn start_cli_code_login(
    io: &tokio::runtime::Handle,
    provider: &str,
    cli: &CliInfo,
    flow: CodeFlow,
    piped: bool,
    close_input: bool,
    account: &[(String, String)],
) -> Result<CliProcess, ProviderError> {
    let (argv, env, saved): (Vec<String>, Vec<(String, String)>, bool) = match provider {
        "claude" => {
            let env = if cli.source == CliSource::Managed { pairs(&[("DISABLE_AUTOUPDATER", "1")]) } else { Vec::new() };
            (vec!["auth".into(), "login".into(), "--claudeai".into()], env, false)
        }
        "grok" => (
            vec!["--no-auto-update".into(), "login".into(), "--device-auth".into()],
            pairs(&[("GROK_OAUTH2_REFERRER", "codebot")]),
            false,
        ),
        "kimi" => {
            let env = kimi_login_env(true, cli, "global");
            (kimi_login_args(cli, &env, true, "global").await?, env, true)
        }
        "antigravity" => {
            let mut argv = super::super::antigravity::argv(&gemini_home_in(account));
            argv.push("--login".into());
            (argv, pairs(&super::super::antigravity::PROCESS_ENV), false)
        }
        "cursor" => (vec!["login".into()], pairs(&[("NO_OPEN_BROWSER", "1")]), false),
        "cline" => (
            vec!["auth".into(), "-p".into(), "cline".into()],
            pairs(&[("CLINE_SESSION_BACKEND_MODE", "local"), ("CLINE_NO_AUTO_UPDATE", "1")]),
            false,
        ),
        "copilot" => (vec!["login".into(), "--device-code".into()], pairs(&[("COPILOT_AUTO_UPDATE", "false")]), false),
        "hermes" => {
            let mut argv: Vec<String> = HERMES_NOUS_SIGN_IN.iter().map(|argument| argument.to_string()).collect();
            argv.push("--no-browser".into());
            (argv, Vec::new(), false)
        }
        "codex" if !account.is_empty() => (vec!["login".into(), "--device-auth".into()], Vec::new(), false),
        other => return Err(ProviderError::Other(with_provider("error.provider.noCodeSignIn", other))),
    };
    if flow == CodeFlow::Paste && !piped && !cfg!(target_os = "linux") {
        return Err(ProviderError::Other(text("error.provider.codeLoginUnsupported")));
    }
    let saved = saved.then(|| (cli.clone(), env.clone()));
    let (executable, argv, extra) = if flow == CodeFlow::Paste && !piped {
        let line = std::iter::once("exec \"$CODEBOT_LOGIN_EXECUTABLE\"".to_string())
            .chain(argv.iter().map(|argument| format!("'{}'", argument.replace('\'', "'\\''"))))
            .collect::<Vec<_>>()
            .join(" ");
        (
            "script".to_string(),
            vec!["-q".into(), "-e".into(), "-f".into(), "-c".into(), line, "/dev/null".into()],
            vec![("CODEBOT_LOGIN_EXECUTABLE".to_string(), cli.executable.clone())],
        )
    } else {
        (cli.executable.clone(), argv, Vec::new())
    };
    let mut all = login_env(cli, &env);
    all.extend(account.iter().cloned());
    all.extend(extra);
    let SpawnedLogin { child, stdout, stderr } = spawn_login(io, &executable, &argv, &all).map_err(ProviderError::Other)?;
    if close_input && flow != CodeFlow::Paste {
        child.close_input();
    }
    let (prompt_tx, prompt) = watch::channel::<Option<Result<Option<CodePrompt>, String>>>(None);
    let prompt_tx = Arc::new(prompt_tx);
    let mut output = merge_output(io, stdout, stderr);
    let reader_tx = Arc::clone(&prompt_tx);
    let reader_child = Arc::clone(&child);
    io.spawn(async move {
        let mut seen = String::new();
        let read = async {
            while let Some(chunk) = output.recv().await {
                if seen.len() >= MAX_OUTPUT_CHARS {
                    continue;
                }
                seen.push_str(&chunk);
                if let Some(found) = parse_code_prompt(flow, &seen) {
                    return Some(found);
                }
            }
            None
        };
        match tokio::time::timeout(PROMPT_TIMEOUT, read).await {
            Ok(Some(found)) => {
                if let CodePrompt::Device { user_code, .. } = &found {
                    codebot_runtime::redaction::register_secret_value(user_code, true);
                }
                reader_tx.send_if_modified(|value| {
                    if value.is_some() {
                        return false;
                    }
                    *value = Some(Ok(Some(found)));
                    true
                });
                // Keep reading so the CLI does not block on a full pipe.
                while output.recv().await.is_some() {}
            }
            Ok(None) => {
                if reader_child.wait().await == Some(0) {
                    reader_tx.send_if_modified(|value| {
                        if value.is_some() {
                            return false;
                        }
                        *value = Some(Ok(None));
                        true
                    });
                }
            }
            Err(_) => {
                let set = reader_tx.send_if_modified(|value| {
                    if value.is_some() {
                        return false;
                    }
                    *value = Some(Err(text("error.provider.codeLoginNoLink")));
                    true
                });
                if set {
                    reader_child.stop().await;
                }
            }
        }
    });
    let submitted = Arc::new(AtomicBool::new(false));
    let waiting = Arc::clone(&child);
    let done_tx = Arc::clone(&prompt_tx);
    let done: BoxFuture<Result<(), ProviderError>> = Box::pin(async move {
        let result = match tokio::time::timeout(CLI_LOGIN_TIMEOUT, waiting.wait()).await {
            Ok(Some(0)) => Ok(()),
            Ok(_) => Err(ProviderError::Other(text("error.provider.codeLoginNoLink"))),
            Err(_) => {
                waiting.stop().await;
                Err(ProviderError::Other(text("error.provider.acpSignInTimedOut")))
            }
        };
        let answer = match &result {
            Ok(()) => Ok(None),
            Err(error) => Err(error.message()),
        };
        done_tx.send_if_modified(|value| {
            if value.is_some() {
                return false;
            }
            *value = Some(answer);
            true
        });
        result
    });
    let paste = (flow == CodeFlow::Paste).then(|| PasteInput { child: Arc::clone(&child), piped, submitted: Arc::clone(&submitted) });
    Ok(CliProcess {
        child: Some(child),
        folders: Vec::new(),
        done: or_new_saved_sign_in(done, saved),
        paste,
        prompt: Some(prompt),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn device_codes_come_from_the_cli_text() {
        let text = "Open: https://accounts.x.ai/device?code=ABCD-1234 \nEnter code: ABCD-1234\n";
        assert_eq!(
            parse_code_prompt(CodeFlow::Device, text),
            Some(CodePrompt::Device {
                user_code: "ABCD-1234".into(),
                verification_url: "https://accounts.x.ai/device".into(),
                verification_url_complete: Some("https://accounts.x.ai/device?code=ABCD-1234".into()),
            })
        );
    }

    #[test]
    fn a_json_event_gives_the_device_code() {
        let text = "{\"type\":\"verification_url\",\"data\":{\"verification_url\":\"https://kimi.com/d?x=1\",\"user_code\":\"WXYZ\"}}\n";
        assert!(matches!(parse_code_prompt(CodeFlow::Device, text), Some(CodePrompt::Device { user_code, .. }) if user_code == "WXYZ"));
    }

    #[test]
    fn links_and_paste_prompts() {
        assert_eq!(
            parse_code_prompt(CodeFlow::Link, "\u{1b}[1mVisit https://cursor.com/login?x=1 now\n"),
            Some(CodePrompt::Link { verification_url: "https://cursor.com/login?x=1".into() })
        );
        assert_eq!(parse_code_prompt(CodeFlow::Paste, "Go to https://a.b/c \n"), None);
        assert!(parse_code_prompt(CodeFlow::Paste, "Go to https://a.b/c \nPaste code here:").is_some());
    }

    #[test]
    fn pasted_codes_are_checked() {
        assert_eq!(normalize_pasted_code("  abc  ").unwrap(), "abc");
        assert!(normalize_pasted_code("").is_err());
        assert!(normalize_pasted_code("a\u{7}b").is_err());
    }

    #[test]
    fn the_browser_program_fits_the_system() {
        let (name, script) = browser_script(true, Path::new("page"));
        assert_eq!(name, "browser.cmd");
        assert!(script.starts_with("@echo off\r\n") && script.contains(r#">>"%~dp0page" echo(!address!"#), "{script}");
        let (name, script) = browser_script(false, Path::new("/tmp/it's/page"));
        assert_eq!((name, script.as_str()), ("browser.sh", "#!/bin/sh\nprintf '%s\\n' \"$1\" >> '/tmp/it'\\''s/page'\n"));
    }

    #[test]
    fn the_folder_with_the_opener_stands_first_on_the_path() {
        assert_eq!(first_on_path(false, "/tmp/a", "/usr/bin:/bin"), "/tmp/a:/usr/bin:/bin");
        assert_eq!(first_on_path(true, r"C:\Temp\a", r"C:\Windows;D:\bin"), r"C:\Temp\a;C:\Windows;D:\bin");
        assert_eq!(first_on_path(true, r"C:\Temp\a", ""), r"C:\Temp\a");
    }

    #[test]
    fn on_windows_the_agent_opens_the_google_page_itself() {
        assert!(!google_sign_in_by_codebot(true, false));
        assert!(google_sign_in_by_codebot(true, true));
        assert!(google_sign_in_by_codebot(false, false));
    }

    #[tokio::test]
    async fn the_page_that_a_cli_opens_is_captured() {
        let (sender, mut opened) = mpsc::unbounded_channel();
        let open: OpenPage = Arc::new(move |url| {
            let _ = sender.send(url);
            Box::pin(async { Ok(()) })
        });
        let (folder, env, task) = capture_browser(&tokio::runtime::Handle::current(), open).unwrap();
        let page = "https://claude.com/cai/oauth/authorize?code=true&client_id=a-b&scope=user%3Aprofile+x&state=1";
        let status = if cfg!(windows) {
            tokio::process::Command::new("powershell")
                .args(["-NoProfile", "-Command", &format!("cmd /d /s /c '\"\"{}\" \"{page}\"\"'", env[0].1)])
                .status()
                .await
        } else {
            tokio::process::Command::new(&env[0].1).arg(page).status().await
        };
        assert!(status.unwrap().success());
        let seen = tokio::time::timeout(Duration::from_secs(10), opened.recv()).await;
        task.abort();
        let _ = std::fs::remove_dir_all(folder);
        assert_eq!(seen.unwrap().as_deref(), Some(page));
    }

    #[test]
    fn only_https_pages_are_captured() {
        assert_eq!(first_page("http://a.b\nhttps://x.y/z\n").as_deref(), Some("https://x.y/z"));
        assert_eq!(first_page("https://u:p@x.y/\n"), None);
    }
}
