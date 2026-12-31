//! Password managers: port of the CLI wrappers and pure rules of `onepassword-connector-service.ts`,
//! `proton-pass-driver.ts`, `password-managers-service.ts` and `password-vault.ts`.
//!
//! The TS code has drivers for 1Password (`op`) and Proton Pass (`pass-cli`). Bitwarden is only a brand
//! name in `PASSWORD_MANAGER_BRANDS`: there is no `bw` or `pass` wrapper in the TS code, so none is ported.
//! Nothing here reads a vault. Tests use fake CLI scripts only.
use crate::CatalogError;
pub use codebot_bridge::process::start_installed;
use regex::Regex;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::LazyLock;
use std::time::Duration;
use tokio::io::AsyncReadExt;
use tokio::process::Command;
use tokio_util::sync::CancellationToken;

// ---- vault website rules (password-vault.ts) ----------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum VaultAutofill {
    Anywhere,
    Exact,
    Never,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
pub struct VaultWebsite {
    pub url: String,
    pub autofill: VaultAutofill,
}

/// 1Password website behavior names to `VaultAutofill`.
pub fn autofill_from_op(value: &str) -> VaultAutofill {
    match value {
        "ExactDomain" => VaultAutofill::Exact,
        "Never" => VaultAutofill::Never,
        _ => VaultAutofill::Anywhere,
    }
}

/// `websiteUrl(value)`: a URL, with `https://` added when there is no scheme.
pub fn website_url(value: &str) -> Option<url::Url> {
    static SCHEME: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)^[a-z][a-z0-9+.-]*://").expect("regex"));
    let trimmed = crate::skills::js_trim(value);
    if trimmed.is_empty() {
        return None;
    }
    let text = if SCHEME.is_match(trimmed) { trimmed.to_owned() } else { format!("https://{trimmed}") };
    url::Url::parse(&text).ok()
}

fn is_web(url: &url::Url) -> bool {
    matches!(url.scheme(), "http" | "https")
}

/// JavaScript `URL.host`: hostname plus `:port` when the port is not the scheme default.
fn host_with_port(url: &url::Url) -> String {
    let host = url.host_str().unwrap_or_default();
    match url.port() {
        Some(port) => format!("{host}:{port}"),
        None => host.to_owned(),
    }
}

/// `getDomain(hostname, { allowPrivateDomains: true })` of tldts: the registrable domain.
fn registrable_domain(hostname: &str) -> Option<String> {
    let host = hostname.trim_end_matches('.').to_lowercase();
    psl::domain_str(&host).map(str::to_owned)
}

pub fn www_twin(origin: &str) -> Option<String> {
    let page = website_url(origin)?;
    let host = page.host_str()?;
    let bare = host.strip_prefix("www.").unwrap_or(host);
    registrable_domain(bare)?;
    let twin = if bare == host { format!("www.{host}") } else { bare.to_owned() };
    let port = page.port().map(|port| format!(":{port}")).unwrap_or_default();
    Some(format!("{}://{twin}{port}", page.scheme()))
}

/// `websiteMatchesOrigin(website, origin)`.
pub fn website_matches_origin(website: &VaultWebsite, origin: &str) -> bool {
    if website.autofill == VaultAutofill::Never {
        return false;
    }
    let (Some(page), Some(saved)) = (website_url(origin), website_url(&website.url)) else { return false };
    if !is_web(&saved) {
        return false;
    }
    if page.scheme() == "http" {
        return saved.scheme() == "http" && host_with_port(&page) == host_with_port(&saved);
    }
    if page.scheme() != "https" {
        return false;
    }
    let (page_host, saved_host) = (page.host_str().unwrap_or_default(), saved.host_str().unwrap_or_default());
    if saved.scheme() == "http" {
        return page_host == saved_host;
    }
    if website.autofill == VaultAutofill::Exact {
        return host_with_port(&page) == host_with_port(&saved);
    }
    if page_host == saved_host {
        return true;
    }
    match registrable_domain(page_host) {
        Some(domain) => Some(domain) == registrable_domain(saved_host),
        None => false,
    }
}

/// `allowedSignInPage(url, hosts)`: only https pages on the driver's own hosts, no credentials, no port.
pub fn allowed_sign_in_page(url: Option<&str>, hosts: &[&str]) -> Option<String> {
    let page = url::Url::parse(url?).ok()?;
    if page.scheme() != "https" || !page.username().is_empty() || page.password().is_some() || page.port().is_some() {
        return None;
    }
    hosts.contains(&page.host_str()?).then(|| page.to_string())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum StreamKind {
    Stdout,
    Stderr,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OutputCap {
    PerStreamBytes(usize),
    CombinedUnits(usize),
}

#[derive(Debug, Default)]
pub struct CliOutput {
    pub code: Option<i32>,
    pub stdout: String,
    pub stderr: String,
    pub killed: bool,
    pub overflow: Option<StreamKind>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum CliRunError {
    Cancelled,
    Spawn(String),
}

#[derive(Default)]
struct Utf8Stream {
    carry: Vec<u8>,
}

impl Utf8Stream {
    fn push(&mut self, bytes: &[u8]) -> String {
        self.carry.extend_from_slice(bytes);
        let mut cut = self.carry.len();
        let mut pos = 0;
        while pos < self.carry.len() {
            match std::str::from_utf8(&self.carry[pos..]) {
                Ok(_) => break,
                Err(e) => match e.error_len() {
                    None => {
                        cut = pos + e.valid_up_to();
                        break;
                    }
                    Some(len) => pos += e.valid_up_to() + len,
                },
            }
        }
        let text = String::from_utf8_lossy(&self.carry[..cut]).into_owned();
        self.carry.drain(..cut);
        text
    }

    fn finish(&mut self) -> String {
        let text = String::from_utf8_lossy(&self.carry).into_owned();
        self.carry.clear();
        text
    }
}

fn utf16_prefix(text: &str, units: usize) -> &str {
    let mut count = 0;
    for (index, c) in text.char_indices() {
        count += c.len_utf16();
        if count > units {
            return &text[..index];
        }
    }
    text
}

struct Collector {
    cap: OutputCap,
    output: CliOutput,
    bytes: [usize; 2],
    units: usize,
    closed: bool,
    forward: Option<tokio::sync::mpsc::UnboundedSender<(StreamKind, String)>>,
}

impl Collector {
    fn take(&mut self, kind: StreamKind, text: String) -> bool {
        if text.is_empty() || self.closed {
            return false;
        }
        let slot = usize::from(kind == StreamKind::Stderr);
        let (accepted, over) = match self.cap {
            OutputCap::PerStreamBytes(max) => {
                let before = self.bytes[slot];
                self.bytes[slot] += text.len();
                if self.bytes[slot] > max {
                    self.output.overflow = Some(kind);
                    self.closed = true;
                    (utf16_prefix(&text, max - before).to_owned(), true)
                } else {
                    (text, false)
                }
            }
            OutputCap::CombinedUnits(max) => {
                self.units += text.encode_utf16().count();
                if self.units > max {
                    self.output.overflow.get_or_insert(kind);
                    (String::new(), true)
                } else {
                    (text, false)
                }
            }
        };
        if !accepted.is_empty() {
            if let Some(forward) = &self.forward {
                let _ = forward.send((kind, accepted.clone()));
            }
            match kind {
                StreamKind::Stdout => self.output.stdout.push_str(&accepted),
                StreamKind::Stderr => self.output.stderr.push_str(&accepted),
            }
        }
        over
    }

    fn killed(&mut self) {
        if matches!(self.cap, OutputCap::PerStreamBytes(_)) {
            self.closed = true;
        }
    }
}

async fn pump<R: tokio::io::AsyncRead + Unpin>(mut stream: R, kind: StreamKind, sink: tokio::sync::mpsc::UnboundedSender<(StreamKind, Vec<u8>)>) {
    let mut chunk = vec![0u8; 65536];
    loop {
        match stream.read(&mut chunk).await {
            Ok(0) | Err(_) => break,
            Ok(n) => {
                if sink.send((kind, chunk[..n].to_vec())).is_err() {
                    break;
                }
            }
        }
    }
}

pub async fn run_cli_streaming(
    executable: &Path,
    args: &[String],
    env: &BTreeMap<String, String>,
    timeout: Duration,
    cap: OutputCap,
    cancel: &CancellationToken,
    forward: Option<tokio::sync::mpsc::UnboundedSender<(StreamKind, String)>>,
) -> Result<CliOutput, CliRunError> {
    let mut command = Command::new(executable);
    command.args(args).env_clear().envs(env).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped()).kill_on_drop(true);
    #[cfg(windows)]
    command.creation_flags(0x0800_0000);
    let mut child = start_installed(|| command.spawn()).map_err(|e| CliRunError::Spawn(spawn_error_text(executable, &e)))?;
    let (sink, mut chunks) = tokio::sync::mpsc::unbounded_channel();
    let mut readers = Vec::new();
    if let Some(stdout) = child.stdout.take() {
        readers.push(tokio::spawn(pump(stdout, StreamKind::Stdout, sink.clone())));
    }
    if let Some(stderr) = child.stderr.take() {
        readers.push(tokio::spawn(pump(stderr, StreamKind::Stderr, sink)));
    } else {
        drop(sink);
    }
    let mut collector = Collector { cap, output: CliOutput::default(), bytes: [0, 0], units: 0, closed: false, forward };
    let mut decoders = [Utf8Stream::default(), Utf8Stream::default()];
    let deadline = tokio::time::sleep(timeout);
    tokio::pin!(deadline);
    let mut status = None;
    let mut streams_open = true;
    let mut killed = false;
    let mut drain_until: Option<tokio::time::Instant> = None;
    loop {
        if status.is_some() && !streams_open {
            break;
        }
        tokio::select! {
            () = cancel.cancelled() => {
                let _ = child.kill().await;
                for reader in &readers {
                    reader.abort();
                }
                return Err(CliRunError::Cancelled);
            }
            () = &mut deadline, if !killed && status.is_none() => {
                killed = true;
                collector.killed();
                let _ = child.kill().await;
            }
            exit = child.wait(), if status.is_none() => {
                status = Some(exit.ok().and_then(|s| s.code()));
                drain_until = Some(tokio::time::Instant::now() + if killed { Duration::from_millis(300) } else { Duration::from_secs(5) });
            }
            chunk = chunks.recv(), if streams_open => match chunk {
                Some((kind, bytes)) => {
                    let text = decoders[usize::from(kind == StreamKind::Stderr)].push(&bytes);
                    if collector.take(kind, text) && !killed {
                        killed = true;
                        let _ = child.kill().await;
                    }
                }
                None => streams_open = false,
            },
            () = tokio::time::sleep_until(drain_until.unwrap_or_else(tokio::time::Instant::now)), if drain_until.is_some() && streams_open => {
                for reader in &readers {
                    reader.abort();
                }
                streams_open = false;
            }
        }
    }
    for (slot, kind) in [(0, StreamKind::Stdout), (1, StreamKind::Stderr)] {
        let rest = decoders[slot].finish();
        collector.take(kind, rest);
    }
    let mut output = collector.output;
    output.code = if killed { None } else { status.flatten() };
    output.killed = killed;
    Ok(output)
}

pub async fn run_cli(executable: &Path, args: &[String], env: &BTreeMap<String, String>, timeout: Duration, max_bytes: usize, cancel: &CancellationToken) -> Result<CliOutput, CliRunError> {
    run_cli_streaming(executable, args, env, timeout, OutputCap::PerStreamBytes(max_bytes), cancel, None).await
}

fn spawn_error_text(executable: &Path, error: &std::io::Error) -> String {
    let code = match error.kind() {
        std::io::ErrorKind::NotFound => "ENOENT",
        std::io::ErrorKind::PermissionDenied => "EACCES",
        _ => unix_error_name(error).unwrap_or("UNKNOWN"),
    };
    format!("spawn {} {code}", executable.display())
}

#[cfg(unix)]
fn unix_error_name(error: &std::io::Error) -> Option<&'static str> {
    match error.raw_os_error()? {
        7 => Some("E2BIG"),
        8 => Some("ENOEXEC"),
        20 => Some("ENOTDIR"),
        26 => Some("ETXTBSY"),
        _ => None,
    }
}

#[cfg(not(unix))]
fn unix_error_name(_error: &std::io::Error) -> Option<&'static str> {
    None
}

pub fn process_env() -> BTreeMap<String, String> {
    std::env::vars_os().map(|(name, value)| (name.to_string_lossy().into_owned(), value.to_string_lossy().into_owned())).collect()
}

fn env_value<'a>(env: &'a BTreeMap<String, String>, name: &str) -> Option<&'a String> {
    if cfg!(windows) { env.iter().find(|(key, _)| key.eq_ignore_ascii_case(name)).map(|(_, value)| value) } else { env.get(name) }
}

// ---- 1Password (op) -------------------------------------------------------------------------

pub const ONEPASSWORD_SHARED_VAULT: &str = "Shared with CodeBot";
pub const OP_MIN_CLI_VERSION: (u64, u64) = (2, 18);
pub const OP_CLI_TIMEOUT: Duration = Duration::from_secs(120);
pub const OP_SETUP_CHECK_TIMEOUT: Duration = Duration::from_secs(15);
pub const OP_MAX_BUFFER: usize = 4 * 1024 * 1024;
pub const OP_APP_UNREACHABLE_RETRIES: u32 = 3;
pub const OP_APP_UNREACHABLE_FIRST_WAIT: Duration = Duration::from_millis(250);
/// Variables removed from the environment of every `op` call, so a stray token cannot pick the account.
pub const OP_IDENTITY_VARIABLES: [&str; 3] = ["OP_SERVICE_ACCOUNT_TOKEN", "OP_CONNECT_TOKEN", "OP_CONNECT_HOST"];

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OpFailure {
    AppUnreachable { stderr: String },
    Cli { detail: String, forbidden: bool },
    Cancelled,
}

/// `cliVersionSupported(output)`.
pub fn op_cli_version_supported(output: &str) -> bool {
    let numbers: Vec<f64> = crate::skills::js_trim(output).split('.').map(crate::js_number).collect();
    let (major, minor) = (numbers.first().copied().unwrap_or(0.0), numbers.get(1).copied().unwrap_or(0.0));
    let (want_major, want_minor) = (OP_MIN_CLI_VERSION.0 as f64, OP_MIN_CLI_VERSION.1 as f64);
    major > want_major || (major == want_major && minor >= want_minor)
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct OpAccount {
    pub account_uuid: String,
    pub email: Option<String>,
    pub url: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct OpVault {
    pub id: String,
    pub name: String,
}

fn parse_list<T: for<'a> Deserialize<'a>>(output: &str) -> Result<Vec<T>, CatalogError> {
    serde_json::from_str(output).map_err(|e| CatalogError::failed(format!("The 1Password CLI answered in an unexpected form: {e}")))
}

/// `accountListSchema`: non-empty `account_uuid`.
pub fn parse_op_accounts(output: &str) -> Result<Vec<OpAccount>, CatalogError> {
    let accounts: Vec<OpAccount> = parse_list(output)?;
    if accounts.iter().any(|a| a.account_uuid.is_empty()) {
        return Err(CatalogError::failed("The 1Password CLI answered in an unexpected form."));
    }
    Ok(accounts)
}

pub fn parse_op_vaults(output: &str) -> Result<Vec<OpVault>, CatalogError> {
    let vaults: Vec<OpVault> = parse_list(output)?;
    if vaults.iter().any(|v| v.id.is_empty()) {
        return Err(CatalogError::failed("The 1Password CLI answered in an unexpected form."));
    }
    Ok(vaults)
}

/// `accountLabel(account)`.
pub fn op_account_label(account: &OpAccount) -> String {
    match (account.email.as_deref(), account.url.as_deref()) {
        (Some(email), Some(url)) if !email.is_empty() && !url.is_empty() => format!("{email} ({url})"),
        (Some(email), _) => email.to_owned(),
        (None, Some(url)) => url.to_owned(),
        (None, None) => account.account_uuid.clone(),
    }
}

/// Masks service account tokens in text that may be logged or shown. The TS `redactText` (package
/// `@codebot/logging`) is broader and is not ported; callers should pass their own redactor to `OpCli`.
pub fn redact_basic(text: &str) -> String {
    static TOKEN: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"ops_[A-Za-z0-9+/=_-]{16,}").expect("regex"));
    TOKEN.replace_all(text, "[redacted]").into_owned()
}

pub const OP_EXTRA_DIRECTORIES: [&str; 2] = ["/opt/homebrew/bin", "/usr/local/bin"];

pub fn find_op_executables(path_env: &str, managed: Option<PathBuf>) -> Vec<PathBuf> {
    find_op_executables_in(path_env, &OP_EXTRA_DIRECTORIES, managed)
}

pub fn find_op_executables_in(path_env: &str, extra: &[&str], managed: Option<PathBuf>) -> Vec<PathBuf> {
    let name = if cfg!(windows) { "op.exe" } else { "op" };
    let delimiter = if cfg!(windows) { ';' } else { ':' };
    let mut directories: Vec<&str> = path_env.split(delimiter).collect();
    directories.extend(extra);
    let mut seen = std::collections::BTreeSet::new();
    let mut found = Vec::new();
    for directory in directories.into_iter().filter(|d| !d.is_empty()) {
        if !seen.insert(directory) {
            continue;
        }
        let candidate = PathBuf::from(crate::nodepath::join(&[directory, name]));
        if is_executable_file(&candidate) {
            found.push(candidate);
        }
    }
    found.extend(managed);
    found
}

fn is_executable_file(path: &Path) -> bool {
    #[cfg(unix)]
    {
        rustix::fs::access(path, rustix::fs::Access::EXEC_OK).is_ok()
    }
    #[cfg(not(unix))]
    {
        std::fs::symlink_metadata(path).is_ok()
    }
}

fn command_text(executable: &Path, args: &[String]) -> String {
    let mut text = executable.display().to_string();
    if !args.is_empty() {
        text.push(' ');
        text.push_str(&args.join(" "));
    }
    text
}

pub fn op_environment(parent: &BTreeMap<String, String>) -> BTreeMap<String, String> {
    parent
        .iter()
        .filter(|(name, _)| !OP_IDENTITY_VARIABLES.iter().any(|v| if cfg!(windows) { v.eq_ignore_ascii_case(name) } else { v == name }))
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect()
}

pub fn op_failure(executable: &Path, args: &[String], output: &CliOutput, redact: &(dyn Fn(&str) -> String + Sync)) -> OpFailure {
    static UNREACHABLE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)cannot connect to 1Password app").expect("regex"));
    static FORBIDDEN: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)\(403\)|\bforbidden\b").expect("regex"));
    if UNREACHABLE.is_match(&output.stderr) {
        return OpFailure::AppUnreachable { stderr: output.stderr.clone() };
    }
    let error_message = match output.overflow {
        Some(StreamKind::Stdout) => "stdout maxBuffer length exceeded".to_owned(),
        Some(StreamKind::Stderr) => "stderr maxBuffer length exceeded".to_owned(),
        None => format!("Command failed: {}\n{}", command_text(executable, args), output.stderr),
    };
    let last = crate::skills::js_trim(&output.stderr).split('\n').next_back().unwrap_or_default();
    let detail = if last.is_empty() { error_message } else { last.to_owned() };
    OpFailure::Cli { detail: redact(&detail), forbidden: FORBIDDEN.is_match(&output.stderr) }
}

pub async fn run_op_cli(
    executable: &Path,
    args: &[String],
    parent: &BTreeMap<String, String>,
    timeout: Duration,
    cancel: &CancellationToken,
    redact: &(dyn Fn(&str) -> String + Sync),
) -> Result<String, OpFailure> {
    let env = op_environment(parent);
    let output = match run_cli(executable, args, &env, timeout, OP_MAX_BUFFER, cancel).await {
        Ok(output) => output,
        Err(CliRunError::Cancelled) => return Err(OpFailure::Cancelled),
        Err(CliRunError::Spawn(message)) => return Err(OpFailure::Cli { detail: redact(&message), forbidden: false }),
    };
    if output.code == Some(0) && !output.killed {
        return Ok(output.stdout);
    }
    Err(op_failure(executable, args, &output, redact))
}

pub async fn run_op_cli_with_retry(
    executable: &Path,
    args: &[String],
    parent: &BTreeMap<String, String>,
    timeout: Duration,
    cancel: &CancellationToken,
    redact: &(dyn Fn(&str) -> String + Sync),
) -> Result<String, OpFailure> {
    let mut wait = OP_APP_UNREACHABLE_FIRST_WAIT;
    let mut attempt = 0;
    loop {
        match run_op_cli(executable, args, parent, timeout, cancel, redact).await {
            Err(OpFailure::AppUnreachable { .. }) if attempt < OP_APP_UNREACHABLE_RETRIES => {
                attempt += 1;
                tokio::select! { () = tokio::time::sleep(wait) => {}, () = cancel.cancelled() => return Err(OpFailure::Cancelled) }
                wait *= 2;
            }
            other => return other,
        }
    }
}

/// The CLI arguments the connector uses (one place, so tests can check them).
pub mod op_args {
    use super::ONEPASSWORD_SHARED_VAULT;
    pub fn version() -> Vec<String> {
        vec!["--version".into()]
    }
    pub fn account_list() -> Vec<String> {
        ["account", "list", "--format", "json"].map(String::from).to_vec()
    }
    pub fn vault_list(account_uuid: &str) -> Vec<String> {
        ["vault", "list", "--account", account_uuid, "--format", "json"].map(String::from).to_vec()
    }
    pub fn vault_create(account_uuid: &str) -> Vec<String> {
        [
            "vault",
            "create",
            ONEPASSWORD_SHARED_VAULT,
            "--description",
            "Logins that CodeBot agents may use to sign in to sites.",
            "--account",
            account_uuid,
            "--format",
            "json",
        ]
        .map(String::from)
        .to_vec()
    }
}

// ---- Proton Pass (pass-cli) -------------------------------------------------------------------

pub const PROTON_PASS_SHARED_VAULT: &str = "Shared with CodeBot";
pub const PROTON_PASS_SIGN_IN_HOSTS: [&str; 1] = ["account.proton.me"];
pub const PROTON_COMMAND_TIMEOUT: Duration = Duration::from_secs(60);
pub const PROTON_SIGN_OUT_TIMEOUT: Duration = Duration::from_secs(10);
pub const PROTON_SIGN_IN_TIMEOUT: Duration = Duration::from_secs(11 * 60);
pub const PROTON_MAX_OUTPUT_BYTES: usize = 8 * 1024 * 1024;
/// Parent variables passed to `pass-cli`; everything else is dropped.
pub const PROTON_PARENT_ENV: [&str; 7] = ["HOME", "USERPROFILE", "APPDATA", "LOCALAPPDATA", "SystemRoot", "TEMP", "TMP"];

pub fn proton_pass_env(parent: &BTreeMap<String, String>, extra: &BTreeMap<String, String>) -> BTreeMap<String, String> {
    let mut env = BTreeMap::from([("PROTON_PASS_NO_UPDATE_CHECK".to_owned(), "1".to_owned()), ("PROTON_PASS_DISABLE_TELEMETRY".to_owned(), "1".to_owned())]);
    for name in PROTON_PARENT_ENV.iter().chain(["TMPDIR", "PATH"].iter()) {
        if let Some(value) = env_value(parent, name).filter(|v| !v.is_empty()) {
            env.insert((*name).to_owned(), value.clone());
        }
    }
    env.extend(extra.iter().map(|(k, v)| (k.clone(), v.clone())));
    env
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum ProtonErrorCode {
    Plan,
    Expired,
    ExtraPassword,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProtonFailure {
    pub code: Option<ProtonErrorCode>,
    pub message: &'static str,
}

/// `cliFailure(result)`: classifies a failed `pass-cli` run from its output text.
pub fn proton_cli_failure(stdout: &str, stderr: &str) -> ProtonFailure {
    static EXPIRED: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)invalid or expired personal access token|invalid, expired or has been deleted").expect("regex"));
    static EXTRA: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)incorrect extra password").expect("regex"));
    let text = format!("{stdout}\n{stderr}");
    if text.contains("not yet allowed to use our CLI") {
        return ProtonFailure { code: Some(ProtonErrorCode::Plan), message: "Your Proton plan does not include the Proton Pass CLI. It needs a Proton plan that includes Pass Plus. Change the plan, then connect again." };
    }
    if EXPIRED.is_match(&text) {
        return ProtonFailure { code: Some(ProtonErrorCode::Expired), message: "The Proton Pass access ended. Connect again." };
    }
    if EXTRA.is_match(&text) {
        return ProtonFailure { code: Some(ProtonErrorCode::ExtraPassword), message: "The extra password is not correct. Enter it again." };
    }
    ProtonFailure { code: None, message: "Could not connect Proton Pass. Connect again." }
}

pub async fn run_proton_pass_cli(
    executable: &Path,
    args: &[String],
    parent: &BTreeMap<String, String>,
    extra_env: &BTreeMap<String, String>,
    timeout: Duration,
    cancel: &CancellationToken,
) -> Result<CliOutput, CliRunError> {
    run_proton_pass_cli_streaming(executable, args, parent, extra_env, timeout, cancel, None).await
}

pub async fn run_proton_pass_cli_streaming(
    executable: &Path,
    args: &[String],
    parent: &BTreeMap<String, String>,
    extra_env: &BTreeMap<String, String>,
    timeout: Duration,
    cancel: &CancellationToken,
    forward: Option<tokio::sync::mpsc::UnboundedSender<(StreamKind, String)>>,
) -> Result<CliOutput, CliRunError> {
    let env = proton_pass_env(parent, extra_env);
    run_cli_streaming(executable, args, &env, timeout, OutputCap::CombinedUnits(PROTON_MAX_OUTPUT_BYTES), cancel, forward).await
}

/// Arguments the driver uses.
pub mod proton_args {
    pub fn login() -> Vec<String> {
        vec!["login".into()]
    }
    pub fn vault_list() -> Vec<String> {
        ["vault", "list", "--output", "json"].map(String::from).to_vec()
    }
    pub fn vault_create(name: &str) -> Vec<String> {
        ["vault", "create", "--name", name].map(String::from).to_vec()
    }
    pub fn item_view(share_id: &str, item_id: &str) -> Vec<String> {
        vec!["item".into(), "view".into(), format!("pass://{share_id}/{item_id}"), "--output".into(), "json".into()]
    }
    pub fn item_totp(share_id: &str, item_id: &str) -> Vec<String> {
        vec!["item".into(), "view".into(), format!("pass://{share_id}/{item_id}/totp?totp=code")]
    }
}

/// `protonPassAccessKey(value)`: accepts `pst_...::...` with an optional `PROTON_PASS_PERSONAL_ACCESS_TOKEN=` prefix.
pub fn proton_pass_access_key(value: &str) -> Option<String> {
    static KEY: LazyLock<Regex> = LazyLock::new(|| Regex::new(&format!(r"^pst_[^{0}:]+::[^{0}]+$", crate::JS_SPACE_CLASS)).expect("regex"));
    const TOKEN_VARIABLE: &str = "PROTON_PASS_PERSONAL_ACCESS_TOKEN";
    let mut key = crate::skills::js_trim(value);
    if let Some(rest) = key.strip_prefix(&format!("{TOKEN_VARIABLE}=")) {
        key = crate::skills::js_trim(rest);
    }
    KEY.is_match(key).then(|| key.to_owned())
}

pub const PROTON_ID_PATTERN: &str = r"^[A-Za-z0-9_=-]{1,256}$";

fn proton_id(value: &str) -> bool {
    static ID: LazyLock<Regex> = LazyLock::new(|| Regex::new(PROTON_ID_PATTERN).expect("regex"));
    ID.is_match(value)
}

fn json_output(output: &str) -> Result<serde_json::Value, CatalogError> {
    serde_json::from_str(output).map_err(|e| CatalogError::failed(format!("The Proton Pass CLI answered in an unexpected form: {e}")))
}

fn proton_vaults(value: &serde_json::Value) -> Vec<&serde_json::Map<String, serde_json::Value>> {
    let list = match value {
        serde_json::Value::Array(items) => Some(items),
        serde_json::Value::Object(map) => crate::js_ordered(map).into_iter().find_map(|(_, child)| child.as_array()),
        _ => None,
    };
    list.map(|items| items.iter().filter_map(serde_json::Value::as_object).collect()).unwrap_or_default()
}

pub fn proton_vault_names(output: &str) -> Result<Vec<String>, CatalogError> {
    let value = json_output(output)?;
    Ok(proton_vaults(&value)
        .into_iter()
        .filter_map(|vault| match vault.get("name").filter(|name| !name.is_null()).or_else(|| vault.get("title")) {
            Some(serde_json::Value::String(name)) => Some(name.clone()),
            _ => None,
        })
        .collect())
}

pub fn proton_vault_share_ids(output: &str) -> Result<Vec<String>, CatalogError> {
    let value = json_output(output)?;
    Ok(proton_vaults(&value).into_iter().filter_map(|vault| vault.get("share_id")?.as_str().filter(|id| proton_id(id)).map(str::to_owned)).collect())
}

pub fn proton_created_access_key(output: &str) -> Option<String> {
    static KEY: LazyLock<Regex> = LazyLock::new(|| Regex::new(&format!(r#"pst_[^{0}:"]+::[^{0}"]+"#, crate::JS_SPACE_CLASS)).expect("regex"));
    if let Ok(value) = serde_json::from_str::<serde_json::Value>(output)
        && let Some(key) = value.as_object().and_then(|map| map.get("token")).and_then(serde_json::Value::as_str).and_then(proton_pass_access_key)
    {
        return Some(key);
    }
    KEY.find(output).and_then(|found| proton_pass_access_key(found.as_str()))
}

pub fn proton_item_active(state: Option<&serde_json::Value>) -> bool {
    static ACTIVE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)^active$").expect("regex"));
    match state {
        None | Some(serde_json::Value::Null) => true,
        Some(serde_json::Value::Number(number)) => number.as_f64() == Some(1.0),
        Some(serde_json::Value::String(text)) => ACTIVE.is_match(text),
        Some(_) => false,
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProtonLoginDetails {
    pub username: Option<String>,
    pub urls: Vec<String>,
    pub has_totp: bool,
}

pub fn proton_login_details(value: &serde_json::Value) -> ProtonLoginDetails {
    #[derive(Default)]
    struct Found {
        username: Option<String>,
        email: Option<String>,
        urls: Vec<String>,
        has_totp: bool,
    }
    fn visit(node: &serde_json::Value, depth: usize, found: &mut Found) {
        if depth > 8 {
            return;
        }
        match node {
            serde_json::Value::Array(children) => children.iter().for_each(|child| visit(child, depth + 1, found)),
            serde_json::Value::Object(map) => {
                for (key, child) in crate::js_ordered(map) {
                    let text = child.as_str().filter(|text| !text.is_empty());
                    match key {
                        "password" => {}
                        "urls" if child.is_array() => found.urls.extend(child.as_array().into_iter().flatten().filter_map(|url| url.as_str().map(str::to_owned))),
                        "username" if text.is_some() => {
                            found.username.get_or_insert_with(|| text.unwrap_or_default().to_owned());
                        }
                        "email" if text.is_some() => {
                            found.email.get_or_insert_with(|| text.unwrap_or_default().to_owned());
                        }
                        "totp_uri" | "totp" if text.is_some() => found.has_totp = true,
                        _ => visit(child, depth + 1, found),
                    }
                }
            }
            _ => {}
        }
    }
    let mut found = Found::default();
    visit(value, 0, &mut found);
    ProtonLoginDetails { username: found.username.or(found.email), urls: found.urls, has_totp: found.has_totp }
}

pub fn proton_login_password(node: &serde_json::Value) -> Option<String> {
    fn find(node: &serde_json::Value, depth: usize) -> Option<String> {
        if depth > 8 {
            return None;
        }
        match node {
            serde_json::Value::Array(children) => children.iter().find_map(|child| find(child, depth + 1)),
            serde_json::Value::Object(map) => {
                for (key, child) in crate::js_ordered(map) {
                    if key == "password" {
                        return child.as_str().filter(|text| !text.is_empty()).map(str::to_owned);
                    }
                    if let Some(found) = find(child, depth + 1) {
                        return Some(found);
                    }
                }
                None
            }
            _ => None,
        }
    }
    find(node, 0)
}
