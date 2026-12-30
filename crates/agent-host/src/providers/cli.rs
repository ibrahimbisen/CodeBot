//! The provider CLI lookup of `src/backend/cli.ts`: the candidates (`CODEBOT_<ID>_PATH`, the copy in the app, the login
//! shell's `PATH`, the usual install folders), the `--version` read, the minimum versions, the installed-first choice
//! (`chooseInstalledFirst`) and the error texts and codes of `CodexCliError`.
use crate::texts::{Param, text, text_with};
use regex::Regex;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock, PoisonError};
use std::time::{Duration, Instant};

mod hermes;

/// `ResolvedCli` / `AgentCliInfo`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CliInfo {
    pub executable: String,
    pub version: String,
    pub source: CliSource,
    pub launch_path: Option<String>,
    pub incomplete: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CliSource {
    System,
    Managed,
}

impl CliSource {
    pub fn as_str(self) -> &'static str {
        match self {
            CliSource::System => "system",
            CliSource::Managed => "managed",
        }
    }
}

/// `CodexCliError`: the message and its code (`missing`, `invalid`, `outdated`, `timeout`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CliError {
    pub message: String,
    pub code: &'static str,
}

impl CliError {
    fn new(message: String, code: &'static str) -> Self {
        Self { message, code }
    }
}

/// `{ cli, passedOver }` of `chooseInstalledFirst`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InstalledFirstChoice {
    pub cli: CliInfo,
    pub passed_over: Option<PassedOver>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PassedOver {
    pub source: CliSource,
    pub version: String,
    pub incomplete: bool,
}

const MINIMUM_CODEX_VERSION: [u64; 3] = [0, 156, 0];
const MINIMUM_CLAUDE_VERSION: [u64; 3] = [2, 1, 232];
const MINIMUM_GROK_VERSION: [u64; 3] = [1, 0, 5];
const MINIMUM_CLINE_VERSION: [u64; 3] = [3, 0, 68];
const MINIMUM_KIMI_VERSION: [u64; 3] = [1, 52, 0];
const MINIMUM_PI_VERSION: [u64; 3] = [1, 1, 0];
const CLI_VERSION_TIMEOUT: Duration = Duration::from_millis(10_000);
const SLOW_CLI_VERSION_TIMEOUT: Duration = Duration::from_millis(120_000);
const LOGIN_SHELL_TIMEOUT: Duration = Duration::from_millis(5_000);
const LOGIN_SHELL_LAST_OUTPUT: Duration = Duration::from_millis(200);
const LOGIN_SHELL_MAX_OUTPUT_BYTES: usize = 64 * 1024;
const LOGIN_PATH_TTL: Duration = Duration::from_millis(60_000);
const VERSION_OUTPUT_LIMIT: usize = 64 * 1024;

/// `cliCommandName(provider)`.
pub fn cli_command_name(provider: &str) -> &str {
    match provider {
        "cursor" => "cursor-agent",
        "mistral" => "vibe-acp",
        other => other,
    }
}

/// `configuredCliPath(provider)`: `CODEBOT_<ID>_PATH`, trimmed, when it is not empty.
pub fn configured_cli_path(provider: &str) -> Option<String> {
    let value = std::env::var(format!("CODEBOT_{}_PATH", provider.to_uppercase())).ok()?;
    let value = value.trim();
    (!value.is_empty()).then(|| value.to_string())
}

/// `isMinimumVersion(version, minimum)`.
pub fn is_minimum_version(version: &str, minimum: &[u64]) -> bool {
    let parts: Vec<Option<f64>> = version.split('.').map(|part| part.parse::<f64>().ok()).collect();
    for (index, required) in minimum.iter().enumerate() {
        let Some(Some(part)) = parts.get(index).copied() else { return false };
        let required = *required as f64;
        if part > required {
            return true;
        }
        if part < required {
            return false;
        }
    }
    true
}

fn regex(pattern: &'static str) -> Regex {
    Regex::new(pattern).expect("valid version pattern")
}

fn semver_from(captures: &regex::Captures<'_>) -> String {
    let number = |index: usize| captures.get(index).map_or(0, |found| found.as_str().parse::<u64>().unwrap_or(0));
    format!("{}.{}.{}", number(1), number(2), number(3))
}

fn unreadable(key: &str) -> CliError {
    CliError::new(text(key), "invalid")
}

fn native_unreadable(name: &str) -> CliError {
    CliError::new(text_with("error.provider.nativeVersionUnreadable", &[("provider", Param::Text(name))]), "invalid")
}

/// The `parse<Provider>Version` functions of cli.ts.
pub fn parse_version(provider: &str, output: &str) -> Result<String, CliError> {
    static PATTERNS: OnceLock<HashMap<&'static str, Regex>> = OnceLock::new();
    let patterns = PATTERNS.get_or_init(|| {
        HashMap::from([
            ("codex", regex(r"(?i)(?:codex-cli\s+)?(\d+)\.(\d+)\.(\d+)")),
            ("claude", regex(r"(?i)(\d+)\.(\d+)\.(\d+)(?:\s+\(Claude Code\))?")),
            ("grok", regex(r"(?i)(?:grok(?:-cli)?\s+)?v?(\d+)\.(\d+)\.(\d+)")),
            ("opencode", regex(r"(?i)^(?:opencode\s+)?v?(\d+)\.(\d+)\.(\d+)(?:[-+][\w.-]+)?$")),
            ("cline", regex(r"(?i)^(?:cline\s+)?v?(\d+)\.(\d+)\.(\d+)(?:[-+][\w.-]+)?$")),
            ("kimi", regex(r"(?i)^(?:kimi,?\s+version\s+)?v?(\d+)\.(\d+)\.(\d+)(?:[-+.][\w.-]+)?$")),
            ("cursor", regex(r"^\d{4}\.\d{2}\.\d{2}(?:-\d{2}-\d{2}-\d{2})?-[0-9a-f]{7,40}$")),
            ("pi", regex(r"(?:^|\s)v?(\d+\.\d+\.\d+)(?:[-+][\w.-]+)?(?:\s|$)")),
            ("muse-r", regex(r"\b\d+\.\d+\.\d+-R\d+(?:\.\d+)?\b")),
            ("plain", regex(r"\b\d+\.\d+\.\d+\b")),
            ("devin", regex(r"(?i)\bdevin[ \t]+v?(\d+\.\d+\.\d+)\b")),
            ("copilot", regex(r"(?i)\bCopilot CLI[ \t]+v?(\d+\.\d+\.\d+)\b")),
            ("mistral", regex(r"(?i)\bvibe-acp[ \t]+v?(\d+\.\d+\.\d+)\b")),
            ("antigravity", regex(r"^\s*(\d+)\.(\d+)\.(\d+)\s*$")),
        ])
    });
    let semver = |key: &str, input: &str, unreadable_key: &str| {
        patterns[key].captures(input).map(|found| semver_from(&found)).ok_or_else(|| unreadable(unreadable_key))
    };
    let named = |key: &str, name: &str| {
        patterns[key]
            .captures(output)
            .and_then(|found| found.get(1).map(|version| version.as_str().to_string()))
            .or_else(|| patterns["plain"].find(output).map(|found| found.as_str().to_string()))
            .ok_or_else(|| native_unreadable(name))
    };
    match provider {
        "codex" => semver("codex", output, "error.provider.codexVersionUnreadable"),
        "claude" => semver("claude", output, "error.provider.claudeVersionUnreadable"),
        "grok" => semver("grok", output, "error.provider.grokVersionUnreadable"),
        "opencode" => semver("opencode", output.trim(), "error.provider.opencodeVersionUnreadable"),
        "cline" => semver("cline", output.trim(), "error.provider.clineVersionUnreadable"),
        "kimi" => semver("kimi", output.trim(), "error.provider.kimiVersionUnreadable"),
        "cursor" => {
            let version = output.trim();
            if patterns["cursor"].is_match(version) { Ok(version.to_string()) } else { Err(unreadable("error.provider.cursorVersionUnreadable")) }
        }
        "pi" => patterns["pi"]
            .captures(output.trim())
            .and_then(|found| found.get(1).map(|version| version.as_str().to_string()))
            .ok_or_else(|| native_unreadable("Pi")),
        "muse" => patterns["muse-r"]
            .find(output)
            .or_else(|| patterns["plain"].find(output))
            .map(|found| found.as_str().to_string())
            .ok_or_else(|| native_unreadable("Muse")),
        "devin" => named("devin", "Devin"),
        "copilot" => named("copilot", "GitHub Copilot"),
        "mistral" => named("mistral", "Mistral Vibe"),
        "antigravity" => semver("antigravity", output, "error.provider.antigravityVersionUnreadable"),
        _ => Err(native_unreadable(super::drivers::provider_name(provider))),
    }
}

/// `bundledProviderExecutable(provider, platform, arch, resourcesPath)`; `resources` is `process.resourcesPath` (none
/// in development: the repository's `build` folder).
pub fn bundled_provider_executable(provider: &str, resources: Option<&Path>) -> Option<String> {
    let architecture = node_architecture();
    let platform = match (std::env::consts::OS, architecture) {
        ("macos", "arm64" | "x64") => "mac",
        ("linux", "x64" | "arm64") => "linux",
        ("windows", "x64") => "win",
        _ => return None,
    };
    let executable = if cfg!(windows) { format!("{provider}.exe") } else { provider.to_string() };
    let path = match resources {
        Some(resources) => resources.join(provider).join(platform).join(architecture).join("bin").join(executable),
        None => std::env::current_dir()
            .unwrap_or_default()
            .join("build")
            .join(provider)
            .join(platform)
            .join(architecture)
            .join("bin")
            .join(executable),
    };
    Some(path.display().to_string())
}

fn node_architecture() -> &'static str {
    match std::env::consts::ARCH {
        "aarch64" => "arm64",
        "x86_64" => "x64",
        "x86" => "ia32",
        other => other,
    }
}

pub(super) fn home() -> PathBuf {
    let variable = if cfg!(windows) { "USERPROFILE" } else { "HOME" };
    std::env::var_os(variable).map(PathBuf::from).unwrap_or_default()
}

fn windows_path_extensions(pathext: Option<&str>) -> Vec<String> {
    let set = pathext.map(str::trim).filter(|value| !value.is_empty()).unwrap_or(".COM;.EXE;.BAT;.CMD");
    set.split(';').map(|entry| entry.trim().to_lowercase()).filter(|entry| !entry.is_empty()).collect()
}

fn windows_join(folder: &str, parts: &[&str]) -> String {
    let mut path = folder.trim_end_matches(['\\', '/']).to_string();
    for part in parts {
        path.push('\\');
        path.push_str(part);
    }
    path
}

pub fn windows_candidates(
    provider: &str,
    folders: &[String],
    user_home: &str,
    var: impl Fn(&str) -> Option<String>,
) -> Vec<String> {
    let command = cli_command_name(provider);
    let set = |name: &str| var(name).map(|value| value.trim().to_string()).filter(|value| !value.is_empty());
    let extensions = windows_path_extensions(var("PATHEXT").as_deref());
    let exe = format!("{command}.exe");
    let cmd = format!("{command}.cmd");
    let mut paths: Vec<String> = folders
        .iter()
        .flat_map(|folder| extensions.iter().map(move |extension| windows_join(folder, &[&format!("{command}{extension}")])))
        .collect();
    let local = set("LOCALAPPDATA");
    if let Some(local) = &local {
        match command {
            "codex" => paths.push(windows_join(local, &["Programs", "OpenAI", "Codex", "bin", "codex.exe"])),
            "cursor-agent" => paths.push(windows_join(local, &["cursor-agent", "cursor-agent.cmd"])),
            "claude" | "grok" | "opencode" => paths.push(windows_join(local, &["Microsoft", "WinGet", "Links", &exe])),
            _ => {}
        }
    }
    match command {
        "grok" => paths.push(windows_join(user_home, &[".grok", "bin", "grok.exe"])),
        "opencode" => paths.push(windows_join(user_home, &[".opencode", "bin", "opencode.exe"])),
        "kimi" => paths.push(windows_join(user_home, &[".kimi-code", "bin", "kimi.exe"])),
        "hermes" => {
            for root in set("HERMES_HOME").into_iter().chain(local.iter().map(|local| windows_join(local, &["hermes"]))) {
                paths.push(windows_join(&root, &["bin", "hermes.exe"]));
                paths.push(windows_join(&root, &["bin", "hermes.cmd"]));
            }
        }
        _ => {}
    }
    if let Some(data) = set("APPDATA") {
        paths.push(windows_join(&data, &["npm", &cmd]));
    }
    paths.push(windows_join(user_home, &[".local", "bin", &exe]));
    paths.push(windows_join(user_home, &[".bun", "bin", &exe]));
    paths.push(windows_join(user_home, &[".bun", "bin", &cmd]));
    if let Some(local) = &local {
        paths.push(windows_join(local, &["pnpm", &exe]));
        paths.push(windows_join(local, &["pnpm", &cmd]));
    }
    paths
}

async fn windows_search_path() -> Vec<String> {
    let own = std::env::var_os("PATH").unwrap_or_default();
    let registry =
        tokio::task::spawn_blocking(codebot_services::bw_cli::windows_registry_path_folders).await.unwrap_or_default();
    let mut folders: Vec<String> = Vec::new();
    for folder in std::env::split_paths(&own).map(|folder| folder.display().to_string()).chain(registry) {
        if Path::new(&folder).is_absolute() && !folders.iter().any(|known| known.eq_ignore_ascii_case(&folder)) {
            folders.push(folder);
        }
    }
    folders
}

/// `posixFallbackPaths(provider)`.
pub fn posix_fallback_paths(provider: &str, user_home: &Path) -> Vec<String> {
    let command = cli_command_name(provider);
    let join = |parts: &[&str]| {
        let mut path = user_home.to_path_buf();
        for part in parts {
            path.push(part);
        }
        path.display().to_string()
    };
    let mut paths = vec![join(&[".local", "bin", command])];
    match command {
        "claude" => paths.push(join(&[".claude", "local", "claude"])),
        "opencode" => paths.push(join(&[".opencode", "bin", "opencode"])),
        "grok" => paths.push(join(&[".grok", "bin", "grok"])),
        "kimi" => paths.push(join(&[".kimi-code", "bin", "kimi"])),
        _ => {}
    }
    paths.push(join(&[".npm-global", "bin", command]));
    paths.push(join(&[".volta", "bin", command]));
    paths.push(join(&[".bun", "bin", command]));
    paths.push(if cfg!(target_os = "macos") {
        join(&["Library", "pnpm", command])
    } else {
        join(&[".local", "share", "pnpm", command])
    });
    paths.push(format!("/opt/homebrew/bin/{command}"));
    paths.push(format!("/usr/local/bin/{command}"));
    paths.push(format!("/usr/bin/{command}"));
    paths
}

fn login_shell_command() -> (String, Vec<&'static str>) {
    let preferred = std::env::var("SHELL").ok().map(|shell| shell.trim().to_string()).filter(|shell| !shell.is_empty());
    const MAC_LOGIN_SHELLS: [&str; 5] = ["bash", "fish", "ksh", "sh", "zsh"];
    match preferred {
        None if cfg!(target_os = "linux") => ("/bin/sh".into(), vec!["-lc"]),
        Some(shell)
            if !cfg!(target_os = "linux")
                && (!Path::new(&shell).is_absolute()
                    || !MAC_LOGIN_SHELLS
                        .contains(&Path::new(&shell).file_name().and_then(|name| name.to_str()).unwrap_or(""))) =>
        {
            ("/bin/zsh".into(), vec!["-lic"])
        }
        None => ("/bin/zsh".into(), vec!["-lic"]),
        Some(shell) => {
            let args = if shell.ends_with("/sh") { vec!["-lc"] } else { vec!["-lic"] };
            (shell, args)
        }
    }
}

async fn run_in_login_shell(script: &str) -> Result<String, String> {
    let (command, args) = login_shell_command();
    run_in_shell(&command, &args, script).await
}

async fn run_in_shell(command: &str, args: &[&str], script: &str) -> Result<String, String> {
    use tokio::io::AsyncReadExt;
    let mut login = tokio::process::Command::new(command);
    login
        .args(args)
        .arg(script)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .kill_on_drop(true);
    // A process group exists only on Unix; Windows has no such call.
    #[cfg(unix)]
    login.process_group(0);
    codebot_bridge::process::hide_console(login.as_std_mut());
    let mut child = login.spawn().map_err(|error| error.to_string())?;
    let pid = child.id();
    let mut stdout = child.stdout.take().ok_or("no output")?;
    let mut held_open = true;
    let read = async {
        let mut output = Vec::new();
        let mut chunk = [0u8; 8192];
        let mut ended = None;
        loop {
            let count = tokio::select! {
                biased;
                count = stdout.read(&mut chunk) => count.map_err(|error| error.to_string())?,
                status = child.wait(), if ended.is_none() => {
                    ended = Some(status.map_err(|error| error.to_string())?);
                    continue;
                }
                () = tokio::time::sleep(LOGIN_SHELL_LAST_OUTPUT), if ended.is_some() => break,
            };
            if count == 0 {
                held_open = false;
                break;
            }
            output.extend_from_slice(&chunk[..count]);
            if output.len() > LOGIN_SHELL_MAX_OUTPUT_BYTES {
                return Err("The login shell printed too much output.".to_string());
            }
        }
        let status = match ended {
            Some(status) => status,
            None => child.wait().await.map_err(|error| error.to_string())?,
        };
        if status.success() {
            Ok(String::from_utf8_lossy(&output).into_owned())
        } else {
            Err(format!("The login shell exited with code {}.", status.code().unwrap_or(-1)))
        }
    };
    let result = tokio::time::timeout(LOGIN_SHELL_TIMEOUT, read)
        .await
        .unwrap_or_else(|_| Err(format!("The login shell did not finish in {} seconds.", LOGIN_SHELL_TIMEOUT.as_secs())));
    if cfg!(unix)
        && held_open
        && let Some(pid) = pid
    {
        super::runtime::sign_in::signal_group(pid, "TERM").await;
    }
    result
}

/// `loginSearchPath()`: the login shell's `PATH` and the app's own `PATH`, without repeats, kept for 60 seconds.
pub async fn login_search_path() -> Vec<String> {
    if cfg!(windows) {
        return windows_search_path().await;
    }
    type Kept = tokio::sync::Mutex<Option<(Instant, Vec<String>)>>;
    static KEPT: OnceLock<Kept> = OnceLock::new();
    let kept = KEPT.get_or_init(|| tokio::sync::Mutex::new(None));
    let mut kept = kept.lock().await;
    if let Some((read_at, path)) = kept.as_ref()
        && read_at.elapsed() < LOGIN_PATH_TTL
    {
        return path.clone();
    }
    let shell_path = run_in_login_shell("printf %s \"$PATH\"")
        .await
        .unwrap_or_default()
        .split('\n')
        .next_back()
        .map(|line| line.trim_end_matches('\r').trim().to_string())
        .unwrap_or_default();
    let own = std::env::var("PATH").unwrap_or_default();
    let mut folders: Vec<String> = Vec::new();
    for folder in shell_path.split(':').chain(own.split(':')) {
        if !folder.is_empty() && !folders.iter().any(|known| known == folder) {
            folders.push(folder.to_string());
        }
    }
    *kept = Some((Instant::now(), folders.clone()));
    folders
}

pub async fn agent_launch_path() -> Option<String> {
    if cfg!(windows) {
        return None;
    }
    let folders: Vec<String> =
        login_search_path().await.into_iter().filter(|folder| Path::new(folder).is_absolute()).collect();
    (!folders.is_empty()).then(|| folders.join(":"))
}

/// `cliLaunchPath(executable, source)`: the login shell folders, with the CLI's own folder for an installed CLI.
pub async fn cli_launch_path(executable: &str, source: CliSource) -> Option<String> {
    if cfg!(windows) {
        return None;
    }
    let mut folders: Vec<String> =
        login_search_path().await.into_iter().filter(|folder| Path::new(folder).is_absolute()).collect();
    let own = Path::new(executable).parent().map(|folder| folder.display().to_string()).unwrap_or_default();
    if source == CliSource::System && !folders.contains(&own) {
        folders.push(own);
    }
    (!folders.is_empty()).then(|| folders.join(":"))
}

/// `cliPathEnvironment(cli)`.
pub fn cli_path_environment(cli: &CliInfo) -> Vec<(String, String)> {
    cli.launch_path.iter().map(|path| ("PATH".to_string(), path.clone())).collect()
}

/// `isExecutable(path)`: `access(path, X_OK)` (`F_OK` on Windows) and a regular file.
pub fn is_executable(path: &str) -> bool {
    #[cfg(unix)]
    if nix::unistd::access(path, nix::unistd::AccessFlags::X_OK).is_err() {
        return false;
    }
    std::fs::metadata(path).is_ok_and(|metadata| metadata.is_file())
}

#[derive(Debug, Clone)]
struct Candidate {
    executable: String,
    source: CliSource,
}

async fn collect_candidates(provider: &str, configured: Option<&str>) -> Vec<String> {
    if let Some(configured) = configured.map(str::trim).filter(|path| !path.is_empty()) {
        return vec![configured.to_string()];
    }
    let command = cli_command_name(provider);
    let mut candidates: Vec<String> = Vec::new();
    let folders = login_search_path().await;
    if cfg!(windows) {
        let home = home().display().to_string();
        candidates.extend(windows_candidates(provider, &folders, &home, |name| std::env::var(name).ok()));
    } else {
        for folder in folders {
            if Path::new(&folder).is_absolute() {
                candidates.push(Path::new(&folder).join(command).display().to_string());
            }
        }
        candidates.extend(posix_fallback_paths(provider, &home()));
    }
    let mut unique = Vec::new();
    for candidate in candidates {
        if !unique.contains(&candidate) {
            unique.push(candidate);
        }
    }
    unique
}

async fn cli_candidates(
    provider: &str,
    system_candidates: Option<&[String]>,
    bundled: Option<&str>,
) -> Vec<Candidate> {
    let configured = if system_candidates.is_none() { configured_cli_path(provider) } else { None };
    let system: Vec<Candidate> = match system_candidates {
        Some(list) => list.to_vec(),
        None if provider == "antigravity" => configured.iter().cloned().collect(),
        None => collect_candidates(provider, configured.as_deref()).await,
    }
    .into_iter()
    .map(|executable| Candidate { executable, source: CliSource::System })
    .collect();
    let managed: Vec<Candidate> =
        bundled.map(|executable| Candidate { executable: executable.to_string(), source: CliSource::Managed }).into_iter().collect();
    let ordered: Vec<Candidate> =
        if configured.is_some() { system.into_iter().chain(managed).collect() } else { managed.into_iter().chain(system).collect() };
    let mut unique: Vec<Candidate> = Vec::new();
    for candidate in ordered {
        if !unique.iter().any(|known| known.executable == candidate.executable) {
            unique.push(candidate);
        }
    }
    unique
}

fn slow_version_reads() -> &'static Mutex<std::collections::HashSet<String>> {
    static SLOW: OnceLock<Mutex<std::collections::HashSet<String>>> = OnceLock::new();
    SLOW.get_or_init(Mutex::default)
}

enum VersionReadFailure {
    Timeout(CliError),
    /// The CLI did not run or did not answer (`Command failed`, a spawn error, too much output).
    Start,
}

fn version_read_env(provider: &str) -> &'static [(&'static str, &'static str)] {
    match provider {
        "copilot" => &[("COPILOT_AUTO_UPDATE", "false")],
        "antigravity" => &[("AGY_CLI_DISABLE_AUTO_UPDATE", "true")],
        _ => &[],
    }
}

async fn read_cli_version(
    candidate: &Candidate,
    provider: &str,
    args: &[&str],
) -> Result<(String, Option<String>), VersionReadFailure> {
    let launch_path = cli_launch_path(&candidate.executable, candidate.source).await;
    let slow = slow_version_reads().lock().unwrap_or_else(PoisonError::into_inner).contains(&candidate.executable);
    let first = if provider == "antigravity" { Duration::from_millis(90_000) } else { CLI_VERSION_TIMEOUT };
    let timeout = if slow { SLOW_CLI_VERSION_TIMEOUT } else { first };
    let mut command = tokio::process::Command::new(&candidate.executable);
    command
        .args(args)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true);
    // `windowsHide` of `readCliVersion` (`cli.ts`): no console window on Windows.
    codebot_bridge::process::hide_console(command.as_std_mut());
    for (key, value) in version_read_env(provider) {
        command.env(key, value);
    }
    if let Some(path) = &launch_path {
        command.env("PATH", path);
    }
    let run = async {
        let output = command.output().await.map_err(|error| error.to_string())?;
        if output.stdout.len() > VERSION_OUTPUT_LIMIT || output.stderr.len() > VERSION_OUTPUT_LIMIT {
            return Err("stdout maxBuffer length exceeded".to_string());
        }
        if !output.status.success() {
            return Err(format!("Command failed: {} {}", candidate.executable, args.join(" ")));
        }
        Ok(String::from_utf8_lossy(&output.stdout).into_owned())
    };
    match tokio::time::timeout(timeout, run).await {
        Ok(Ok(stdout)) => Ok((stdout, launch_path)),
        Ok(Err(_)) => Err(VersionReadFailure::Start),
        Err(_) => {
            let mut reads = slow_version_reads().lock().unwrap_or_else(PoisonError::into_inner);
            if slow {
                reads.remove(&candidate.executable);
            } else {
                reads.insert(candidate.executable.clone());
            }
            Err(VersionReadFailure::Timeout(CliError::new(
                text_with(
                    "error.provider.cliTimedOutRefresh",
                    &[("provider", Param::Text(super::drivers::provider_name(provider)))],
                ),
                "timeout",
            )))
        }
    }
}

fn has_code_mode_host(executable: &str) -> bool {
    let Ok(program) = std::fs::canonicalize(executable) else { return true };
    static LAUNCHER: OnceLock<Regex> = OnceLock::new();
    let launcher = LAUNCHER.get_or_init(|| regex(r"(?i)^(?:volta-shim|mise|aqua-proxy)(?:\.exe)?$"));
    if program.file_name().and_then(|name| name.to_str()).is_some_and(|name| launcher.is_match(name)) {
        return true;
    }
    if cfg!(windows) {
        if program.extension().and_then(|ext| ext.to_str()).map(str::to_lowercase).as_deref() != Some("exe") {
            return true;
        }
        let stem = program.with_extension("");
        if stem.with_extension("bunx").is_file() || stem.with_extension("shim").is_file() {
            return true;
        }
    } else {
        use std::io::Read;
        let Ok(mut file) = std::fs::File::open(&program) else { return true };
        let mut head = [0u8; 2];
        if file.read_exact(&mut head).is_ok() && &head == b"#!" {
            return true;
        }
    }
    let host = if cfg!(windows) { "codex-code-mode-host.exe" } else { "codex-code-mode-host" };
    let folder = program.parent().map(Path::to_path_buf).unwrap_or_default();
    folder.join(host).is_file() || folder.join("..").join("codex-resources").join(host).is_file()
}

/// What a `resolve<Provider>Cli` does once its candidates are tried, by provider.
#[derive(Clone, Copy)]
enum Rules {
    Codex,
    Claude,
    Grok,
    Opencode,
    /// `resolveCursorCli`: any failed candidate gives `cursorNotStarted`, none found gives `cursorMissing`.
    Cursor,
    /// The outdated check of `cline` and `kimi` is in `version_check`.
    ClineKimi { not_started: &'static str, missing: &'static str },
    Native,
    Antigravity,
}

fn rules(provider: &str) -> Option<Rules> {
    Some(match provider {
        "codex" => Rules::Codex,
        "claude" => Rules::Claude,
        "grok" => Rules::Grok,
        "opencode" => Rules::Opencode,
        "cursor" => Rules::Cursor,
        "cline" => Rules::ClineKimi {
            not_started: "error.provider.clineNotStarted",
            missing: "error.provider.clineMissing",
        },
        "kimi" => Rules::ClineKimi {
            not_started: "error.provider.kimiNotStarted",
            missing: "error.provider.kimiMissing",
        },
        "pi" | "muse" | "devin" | "copilot" | "mistral" => Rules::Native,
        "antigravity" => Rules::Antigravity,
        _ => return None,
    })
}

fn version_check(provider: &str, stdout: &str) -> Result<String, CliError> {
    let version = parse_version(provider, stdout)?;
    let outdated = |key: &str, minimum: &[u64]| -> Result<(), CliError> {
        if is_minimum_version(&version, minimum) {
            Ok(())
        } else {
            Err(CliError::new(text_with(key, &[("version", Param::Text(&version))]), "outdated"))
        }
    };
    match provider {
        "codex" => outdated("error.provider.codexOutdated", &MINIMUM_CODEX_VERSION)?,
        "claude" => outdated("error.provider.claudeOutdated", &MINIMUM_CLAUDE_VERSION)?,
        "grok" => outdated("error.provider.grokOutdated", &MINIMUM_GROK_VERSION)?,
        "cline" => outdated("error.provider.clineOutdated", &MINIMUM_CLINE_VERSION)?,
        "kimi" => outdated("error.provider.kimiOutdated", &MINIMUM_KIMI_VERSION)?,
        "pi" => outdated("error.provider.piOutdated", &MINIMUM_PI_VERSION)?,
        _ => {}
    }
    Ok(version)
}

/// `resolve<Provider>Cli({ systemCandidates?, bundledExecutable })` for the providers with a CLI lookup in cli.ts.
/// `bundled` is the copy in the app (`None`: no copy).
pub async fn resolve_cli(
    provider: &str,
    system_candidates: Option<&[String]>,
    bundled: Option<&str>,
) -> Result<CliInfo, CliError> {
    if provider == "hermes" {
        return hermes::resolve_hermes_cli(system_candidates).await;
    }
    if provider == "acp" {
        return Ok(CliInfo {
            executable: String::new(),
            version: String::new(),
            source: CliSource::System,
            launch_path: None,
            incomplete: false,
        });
    }
    let Some(rules) = rules(provider) else {
        return Err(CliError::new(
            text_with("error.provider.nativeMissing", &[("provider", Param::Text(super::drivers::provider_name(provider)))]),
            "missing",
        ));
    };
    let candidates = cli_candidates(provider, system_candidates, bundled).await;
    let configured = if system_candidates.is_none() { configured_cli_path(provider) } else { None };
    let mut failures: Vec<CliError> = Vec::new();
    let mut first_failed: Option<CliSource> = None;
    let mut incomplete: Option<CliInfo> = None;
    let mut found = false;
    let not_started = match rules {
        Rules::Codex => "error.provider.codexNotStarted",
        Rules::Claude => "error.provider.claudeNotStarted",
        Rules::Grok => "error.provider.grokNotStarted",
        Rules::ClineKimi { not_started, .. } => not_started,
        Rules::Opencode | Rules::Cursor | Rules::Native | Rules::Antigravity => "",
    };
    for candidate in &candidates {
        if !is_executable(&candidate.executable) {
            continue;
        }
        found = true;
        let attempt = match read_cli_version(candidate, provider, &["--version"]).await {
            Ok((stdout, launch_path)) => version_check(provider, &stdout).map(|version| CliInfo {
                executable: candidate.executable.clone(),
                version,
                source: candidate.source,
                launch_path,
                incomplete: false,
            }),
            Err(VersionReadFailure::Timeout(error)) => {
                if let (Rules::Codex, Some(incomplete)) = (rules, incomplete.clone()) {
                    return Ok(incomplete);
                }
                return Err(error);
            }
            Err(VersionReadFailure::Start) => Err(CliError::new(String::new(), "start")),
        };
        match attempt {
            Ok(cli) => {
                if let Rules::Codex = rules
                    && !(cli.source == CliSource::Managed
                        || configured.as_deref() == Some(cli.executable.as_str())
                        || has_code_mode_host(&cli.executable))
                {
                    incomplete.get_or_insert(CliInfo { incomplete: true, ..cli });
                    continue;
                }
                return Ok(cli);
            }
            Err(error) => {
                if matches!(rules, Rules::Opencode | Rules::Cursor | Rules::Antigravity) {
                    continue;
                }
                if matches!(rules, Rules::Native) && error.code == "outdated" {
                    failures.push(error);
                    continue;
                }
                first_failed.get_or_insert(candidate.source);
                failures.push(if error.code == "start" { CliError::new(text(not_started), "invalid") } else { error });
            }
        }
    }
    if let Some(incomplete) = incomplete {
        return Ok(incomplete);
    }
    let outdated = failures.iter().find(|failure| failure.code == "outdated").cloned();
    match rules {
        Rules::Codex | Rules::Claude | Rules::Grok => {
            if let Some(outdated) = outdated {
                return Err(outdated);
            }
            let (managed, hint, missing) = match rules {
                Rules::Codex => (
                    "error.provider.codexManagedNotStarted",
                    "error.provider.codexNotStartedHint",
                    "error.provider.codexMissing",
                ),
                Rules::Claude => (
                    "error.provider.claudeManagedNotStarted",
                    "error.provider.claudeNotStartedHint",
                    "error.provider.claudeMissing",
                ),
                _ => ("error.provider.grokNotStartedHint", "error.provider.grokNotStartedHint", "error.provider.grokMissing"),
            };
            if !failures.is_empty() {
                let key = if first_failed == Some(CliSource::Managed) { managed } else { hint };
                return Err(CliError::new(text(key), "invalid"));
            }
            Err(CliError::new(text(missing), "missing"))
        }
        Rules::Antigravity => Err(if found {
            CliError::new(text("error.provider.antigravityNotStarted"), "invalid")
        } else if !candidates.is_empty() && candidates[0].source == CliSource::System {
            CliError::new(text("error.provider.antigravityOverrideInvalid"), "invalid")
        } else {
            CliError::new(text("error.provider.antigravityMissing"), "missing")
        }),
        Rules::Opencode => Err(if found {
            CliError::new(text("error.provider.opencodeNotStarted"), "invalid")
        } else {
            CliError::new(text("error.provider.opencodeMissing"), "missing")
        }),
        Rules::Cursor => Err(if found {
            CliError::new(text("error.provider.cursorNotStarted"), "invalid")
        } else {
            CliError::new(text("error.provider.cursorMissing"), "missing")
        }),
        Rules::ClineKimi { missing, .. } => {
            Err(outdated.or_else(|| failures.first().cloned()).unwrap_or_else(|| CliError::new(text(missing), "missing")))
        }
        Rules::Native => {
            if let Some(outdated) = outdated {
                return Err(outdated);
            }
            let name = super::drivers::provider_name(provider);
            let (key, code) = if !found {
                ("error.provider.nativeMissing", "missing")
            } else if first_failed == Some(CliSource::Managed) {
                ("error.provider.nativeManagedNotStarted", "invalid")
            } else {
                ("error.provider.nativeNotStarted", "invalid")
            };
            Err(CliError::new(text_with(key, &[("provider", Param::Text(name))]), code))
        }
    }
}

fn older_version(left: &str, right: &str) -> bool {
    let parse = |version: &str| -> Vec<u64> {
        version.split(['.', '-', '+']).take(3).map(|part| part.parse::<u64>().unwrap_or(0)).collect()
    };
    parse(left) < parse(right)
}

/// `chooseInstalledFirst(resolve, bundledExecutable, preferInstalled, installedChosen)`.
pub async fn choose_installed_first(
    provider: &str,
    bundled: Option<&str>,
    prefer_installed: bool,
    installed_chosen: bool,
) -> Result<InstalledFirstChoice, CliError> {
    choose_among(provider, None, bundled, prefer_installed, installed_chosen).await
}

async fn choose_among(
    provider: &str,
    system_candidates: Option<&[String]>,
    bundled: Option<&str>,
    prefer_installed: bool,
    installed_chosen: bool,
) -> Result<InstalledFirstChoice, CliError> {
    let choose = |resolved: CliInfo, installed: Option<CliInfo>| -> InstalledFirstChoice {
        let Some(installed) = installed.filter(|installed| installed.source == CliSource::System) else {
            return InstalledFirstChoice { cli: resolved, passed_over: None };
        };
        if resolved.source != CliSource::Managed {
            return InstalledFirstChoice { cli: resolved, passed_over: None };
        }
        let as_new = installed.version == resolved.version || older_version(&resolved.version, &installed.version);
        if prefer_installed && (installed_chosen || (as_new && !installed.incomplete)) {
            let copy_offered = installed.incomplete || older_version(&installed.version, &resolved.version);
            let passed_over = copy_offered
                .then(|| PassedOver { source: CliSource::Managed, version: resolved.version.clone(), incomplete: false });
            return InstalledFirstChoice { cli: installed, passed_over };
        }
        let passed_over =
            PassedOver { source: CliSource::System, version: installed.version.clone(), incomplete: installed.incomplete };
        InstalledFirstChoice { cli: resolved, passed_over: Some(passed_over) }
    };
    if let Some(bundled) = bundled {
        let (resolved, installed) =
            tokio::join!(resolve_cli(provider, system_candidates, Some(bundled)), resolve_cli(provider, system_candidates, None));
        // Not in TS: a copy that does not answer in time must not stop an installed program that works.
        return match (resolved, installed) {
            (Err(_), Ok(installed)) if prefer_installed => Ok(InstalledFirstChoice { cli: installed, passed_over: None }),
            (resolved, installed) => Ok(choose(resolved?, installed.ok())),
        };
    }
    let resolved = resolve_cli(provider, system_candidates, None).await?;
    if resolved.source == CliSource::Managed {
        let installed = resolve_cli(provider, system_candidates, None).await.ok();
        return Ok(choose(resolved, installed));
    }
    Ok(InstalledFirstChoice { cli: resolved, passed_over: None })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn versions_parse_as_in_cli_ts() {
        assert_eq!(parse_version("codex", "codex-cli 0.160.2\n").unwrap(), "0.160.2");
        assert_eq!(parse_version("claude", "2.1.240 (Claude Code)").unwrap(), "2.1.240");
        assert_eq!(parse_version("kimi", "kimi, version 1.52.3").unwrap(), "1.52.3");
        assert_eq!(parse_version("muse", "muse 1.2.3-R4.1").unwrap(), "1.2.3-R4.1");
        assert_eq!(parse_version("cursor", "2026.01.02-abcdef1\n").unwrap(), "2026.01.02-abcdef1");
        assert_eq!(parse_version("cursor", "2026.01.02-03-04-05-abcdef12").unwrap(), "2026.01.02-03-04-05-abcdef12");
        assert_eq!(parse_version("cursor", "cursor 1.0.0").unwrap_err().code, "invalid");
        assert_eq!(parse_version("devin", "Devin v2.0.1").unwrap(), "2.0.1");
        assert_eq!(parse_version("codex", "no version").unwrap_err().code, "invalid");
    }

    #[test]
    fn the_minimum_version_compares_numerically() {
        assert!(is_minimum_version("0.156.0", &MINIMUM_CODEX_VERSION));
        assert!(is_minimum_version("1.0.0", &MINIMUM_CODEX_VERSION));
        assert!(!is_minimum_version("0.155.9", &MINIMUM_CODEX_VERSION));
        assert!(!is_minimum_version("x", &MINIMUM_CODEX_VERSION));
    }

    #[test]
    fn windows_looks_for_programs_with_their_extension() {
        let var = |name: &str| match name {
            "LOCALAPPDATA" => Some(r"C:\Users\u\AppData\Local".to_string()),
            "APPDATA" => Some(r"C:\Users\u\AppData\Roaming".to_string()),
            "PATHEXT" => Some(".EXE;.CMD".to_string()),
            _ => None,
        };
        let paths = windows_candidates("claude", &[r"C:\Tools\".to_string()], r"C:\Users\u", var);
        assert_eq!(paths[..2], [r"C:\Tools\claude.exe", r"C:\Tools\claude.cmd"]);
        assert!(paths.iter().any(|path| path == r"C:\Users\u\.local\bin\claude.exe"));
        assert!(paths.iter().any(|path| path == r"C:\Users\u\AppData\Roaming\npm\claude.cmd"));
        assert!(paths.iter().any(|path| path == r"C:\Users\u\AppData\Local\Microsoft\WinGet\Links\claude.exe"));
        assert!(paths.iter().all(|path| path.ends_with(".exe") || path.ends_with(".cmd")), "{paths:?}");
    }

    #[tokio::test]
    async fn gemini_is_only_the_copy_of_the_app() {
        assert_eq!(parse_version("antigravity", "1.2.3\n").unwrap(), "1.2.3");
        let missing = resolve_cli("antigravity", Some(&[]), None).await.unwrap_err();
        assert_eq!((missing.message, missing.code), (text("error.provider.antigravityMissing"), "missing"));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_program_that_the_shell_starts_does_not_hold_the_search_path() {
        let folder = tempfile::tempdir().unwrap();
        let file = folder.path().join("pid");
        let started = Instant::now();
        let script = format!("sleep 60 & echo $! > '{}'; printf %s /tools/bin", file.display());
        assert_eq!(run_in_shell("/bin/sh", &["-c"], &script).await.unwrap(), "/tools/bin");
        assert!(started.elapsed() < Duration::from_secs(4));
        let pid = std::fs::read_to_string(&file).unwrap();
        let alive = || std::process::Command::new("kill").args(["-0", pid.trim()]).status().unwrap().success();
        for _ in 0..100 {
            if !alive() {
                return;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        panic!("the program of the shell still runs");
    }

    #[cfg(unix)]
    fn fake_claude(folder: &Path, name: &str, script: &str) -> String {
        use std::os::unix::fs::PermissionsExt;
        let path = folder.join(name);
        std::fs::write(&path, format!("#!/bin/sh\n{script}\n")).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        path.display().to_string()
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn an_installed_claude_that_works_stays_in_use() {
        let folder = tempfile::tempdir().unwrap();
        let says = |name: &str, version: &str| fake_claude(folder.path(), name, &format!("echo '{version} (Claude Code)'"));
        let installed = [says("installed", "2.1.300")];
        let no_copy = folder.path().join("no-copy").display().to_string();
        let choose = async |copy: &str, chosen: bool| choose_among("claude", Some(&installed), Some(copy), true, chosen).await.unwrap();

        for copy in [no_copy, says("same", "2.1.300"), says("older", "2.1.250"), says("too-old", "2.0.0"), fake_claude(folder.path(), "broken", "exit 1")] {
            let choice = choose(&copy, false).await;
            assert_eq!((choice.cli.executable.as_str(), choice.cli.source), (installed[0].as_str(), CliSource::System), "{copy}");
            assert_eq!(choice.passed_over, None, "{copy}");
        }
        // Only a newer copy replaces it, and the user's choice of the installed program wins over that.
        let newer = says("newer", "2.1.400");
        let choice = choose(&newer, false).await;
        assert_eq!((choice.cli.executable.as_str(), choice.cli.version.as_str()), (newer.as_str(), "2.1.400"));
        assert_eq!(choice.passed_over.unwrap().version, "2.1.300");
        assert_eq!(choose(&newer, true).await.cli.executable, installed[0]);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_copy_that_does_not_answer_leaves_the_installed_claude_in_use() {
        let folder = tempfile::tempdir().unwrap();
        let installed = [fake_claude(folder.path(), "installed", "echo '2.1.300 (Claude Code)'")];
        let slow = fake_claude(folder.path(), "slow", "exec sleep 60");
        assert_eq!(resolve_cli("claude", Some(&installed), Some(&slow)).await.unwrap_err().code, "timeout");
        slow_version_reads().lock().unwrap().remove(&slow);
        let choice = choose_among("claude", Some(&installed), Some(&slow), true, false).await.unwrap();
        assert_eq!(choice.cli.executable, installed[0]);
    }

    #[cfg(unix)]
    #[test]
    fn the_fallback_folders_follow_cli_ts() {
        let paths = posix_fallback_paths("claude", Path::new("/h"));
        assert_eq!(paths[0], "/h/.local/bin/claude");
        assert_eq!(paths[1], "/h/.claude/local/claude");
        assert_eq!(paths.last().map(String::as_str), Some("/usr/bin/claude"));
        assert_eq!(cli_command_name("cursor"), "cursor-agent");
    }
}
