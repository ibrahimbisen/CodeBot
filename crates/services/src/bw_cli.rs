//! The Bitwarden `bw` CLI for the connector host (`bw_host`): running it (`runBitwardenCli`), finding it (`findCli`
//! with the login shell PATH and the Windows registry PATH) and installing the managed copy (`managedBitwardenCli`
//! with `downloadArchive` and `extractZipFiles`). Each part is a trait, so that tests use a script CLI, folders of
//! their own and a local HTTP server.
use crate::ServiceError;
use crate::bitwarden::{BwCli, CLI_TIMEOUT, MAX_OUTPUT, PARENT_ENV, RunError, text};
use codebot_catalog::skills::js_trim;
use regex::Regex;
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, HashSet};
use std::fs::File;
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::{Duration, Instant};

/// A stop request: set by `abort`, also set when a parent is (`AbortSignal.any` and the abort listeners).
#[derive(Clone, Default)]
pub struct Abort(Arc<AbortInner>);

#[derive(Default)]
struct AbortInner {
    flag: AtomicBool,
    parents: Vec<Abort>,
}

impl Abort {
    pub fn new() -> Self {
        Self::default()
    }
    /// Stops when this one or `parent` stops.
    pub fn child_of(parent: &Abort) -> Self {
        Self(Arc::new(AbortInner { flag: AtomicBool::new(false), parents: vec![parent.clone()] }))
    }
    pub fn abort(&self) {
        self.0.flag.store(true, Ordering::SeqCst);
    }
    pub fn aborted(&self) -> bool {
        self.0.flag.load(Ordering::SeqCst) || self.0.parents.iter().any(Abort::aborted)
    }
    /// The same stop request (`===` of the TypeScript controllers).
    pub fn same(&self, other: &Abort) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}

impl std::fmt::Debug for Abort {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_tuple("Abort").field(&self.aborted()).finish()
    }
}

/// A warning for the app log: the message and its fields.
pub type Warn<'a> = &'a (dyn Fn(&str, Value) + Sync);

/// Runs the CLI. `extra` holds the session and the secrets; `abort` stops the run.
pub trait CliRunner: Send + Sync {
    fn run(&self, executable: &str, args: &[String], extra: &BTreeMap<String, String>, abort: &Abort, warn: Warn<'_>) -> Result<String, RunError>;
}

/// Finds the CLI (`findCli`); `search_login_shell` also reads the login shell's PATH (not on Windows).
pub trait CliFinder: Send + Sync {
    fn find(&self, search_login_shell: bool) -> Result<BwCli, ServiceError>;
}

/// Installs the managed CLI and gives its path (`installCli`).
pub trait CliInstaller: Send + Sync {
    fn install(&self, abort: &Abort) -> Result<String, ServiceError>;
}

// ---- running the CLI --------------------------------------------------------------------------------------------

/// The environment of one run: `BITWARDENCLI_INTERACTIVE=false`, the listed variables of this process that are set
/// and not empty (Windows reads the names in any case, like `process.env`), then `extra`.
pub fn cli_environment(extra: &BTreeMap<String, String>) -> BTreeMap<String, String> {
    let mut env = BTreeMap::from([("BITWARDENCLI_INTERACTIVE".to_owned(), "false".to_owned())]);
    for name in PARENT_ENV.iter().copied().chain(["BITWARDENCLI_APPDATA_DIR"]) {
        if let Some(value) = std::env::var_os(name).map(|v| v.to_string_lossy().into_owned()).filter(|v| !v.is_empty()) {
            env.insert(name.to_owned(), value);
        }
    }
    env.extend(extra.iter().map(|(k, v)| (k.clone(), v.clone())));
    env
}

/// `batchArgument(argument)`: one argument of a `.cmd` or `.bat` command line.
pub fn batch_argument(argument: &str) -> String {
    let plain = !argument.is_empty()
        && argument.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.' | ',' | '/' | ':' | '=' | '@' | '+' | '\\'));
    if plain {
        return argument.to_owned();
    }
    let mut quoted = String::from("\"");
    let mut backslashes = 0;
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

/// `cliSpawnTarget(executable, args, platform)`: on Windows a `.cmd` or `.bat` file runs through `cmd.exe /d /s /c`
/// with a verbatim command line. Gives the program, its arguments and whether they are verbatim.
pub fn spawn_target(executable: &str, args: &[String], windows: bool, comspec: Option<&str>) -> (String, Vec<String>, bool) {
    let extension = Path::new(executable).extension().map(|e| e.to_string_lossy().to_ascii_lowercase());
    if !windows || !matches!(extension.as_deref(), Some("bat" | "cmd")) {
        return (executable.to_owned(), args.to_vec(), false);
    }
    let mut line = vec![format!("\"{}\"", executable.replace('%', "%%cd:~,%"))];
    line.extend(args.iter().map(|a| batch_argument(a)));
    let program = comspec.map(js_trim).filter(|c| !c.is_empty()).unwrap_or("cmd.exe").to_owned();
    (program, vec!["/d".into(), "/s".into(), "/c".into(), format!("\"{}\"", line.join(" "))], true)
}

/// A stream that a thread of its own reads to its end. Past `limit` bytes it keeps the first `limit` bytes, sets
/// `over` and stops reading (`maxBuffer`).
struct Collected {
    bytes: Arc<Mutex<Vec<u8>>>,
    reader: std::thread::JoinHandle<()>,
}

impl Collected {
    fn start(mut stream: impl Read + Send + 'static, limit: usize, over: Arc<AtomicBool>) -> Self {
        let bytes = Arc::new(Mutex::new(Vec::new()));
        let kept = bytes.clone();
        let reader = std::thread::spawn(move || {
            let mut chunk = [0u8; 64 * 1024];
            loop {
                match stream.read(&mut chunk) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => {
                        let mut kept = kept.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
                        if kept.len() + n > limit {
                            over.store(true, Ordering::SeqCst);
                            let room = limit - kept.len();
                            kept.extend_from_slice(&chunk[..room]);
                            break;
                        }
                        kept.extend_from_slice(&chunk[..n]);
                    }
                }
            }
        });
        Self { bytes, reader }
    }

    fn finished(&self) -> bool {
        self.reader.is_finished()
    }

    /// What was read so far. After a stop the thread is not waited for: a process that the child started can keep
    /// the pipe open (Node destroys the stream then).
    fn text(&self) -> String {
        String::from_utf8_lossy(&self.bytes.lock().unwrap_or_else(std::sync::PoisonError::into_inner)).into_owned()
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum Stop {
    Abort,
    Over,
    Timeout,
}

#[cfg(unix)]
fn signal(pid: u32, signal: nix::sys::signal::Signal) {
    if let Ok(pid) = i32::try_from(pid) {
        let _ = nix::sys::signal::kill(nix::unistd::Pid::from_raw(pid), signal);
    }
}

/// Stops a run like Node does: SIGTERM to the child (`child.kill()`), then SIGKILL when it is still running after
/// 5 seconds (Node would wait for ever).
#[cfg(unix)]
fn stop_child(child: &mut Child, _wrapper: bool, _warn: Warn<'_>) {
    signal(child.id(), nix::sys::signal::Signal::SIGTERM);
    let started = Instant::now();
    while matches!(child.try_wait(), Ok(None)) {
        if started.elapsed() > Duration::from_secs(5) {
            let _ = child.kill();
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// `stopWindowsProcessTree(child)` for a `.cmd` wrapper (`taskkill /T /F`, once more when it failed for a process
/// that still runs), then the child itself (`TerminateProcess`, which is also all Node does without a wrapper).
#[cfg(windows)]
fn stop_child(child: &mut Child, wrapper: bool, warn: Warn<'_>) {
    if wrapper {
        let pid = child.id();
        let taskkill = PathBuf::from(std::env::var("SystemRoot").unwrap_or_else(|_| "C:\\Windows".into())).join("System32").join("taskkill.exe");
        let run = || {
            let mut command = Command::new(&taskkill);
            command.args(["/pid", &pid.to_string(), "/T", "/F"]).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
            hide_window(&mut command);
            command.status().ok()
        };
        // Exit code 128: there is no such process (it ended already).
        let first = run();
        if first.is_none_or(|s| !s.success() && s.code() != Some(128)) && matches!(child.try_wait(), Ok(None)) {
            let again = run();
            if again.is_none_or(|s| !s.success()) && matches!(child.try_wait(), Ok(None)) {
                warn("taskkill did not stop a process tree.", serde_json::json!({ "pid": pid, "code": again.and_then(|s| s.code()) }));
            }
        }
    }
    if matches!(child.try_wait(), Ok(None)) {
        let _ = child.kill();
    }
}

#[cfg(windows)]
fn hide_window(command: &mut Command) {
    use std::os::windows::process::CommandExt;
    // CREATE_NO_WINDOW (`windowsHide: true`).
    command.creation_flags(0x0800_0000);
}

#[cfg(not(windows))]
fn hide_window(_command: &mut Command) {}

fn add_args(command: &mut Command, args: &[String], verbatim: bool) {
    #[cfg(windows)]
    if verbatim {
        use std::os::windows::process::CommandExt;
        for arg in args {
            command.raw_arg(arg);
        }
        return;
    }
    let _ = verbatim;
    command.args(args);
}

/// The real CLI (`runBitwardenCli`): no stdin, 30 s, 8 MiB per stream. A `KeyIdBackfillError` on stderr is kept apart
/// because the same command can succeed when it runs again.
#[derive(Debug, Default, Clone, Copy)]
pub struct SystemRunner;

impl CliRunner for SystemRunner {
    fn run(&self, executable: &str, args: &[String], extra: &BTreeMap<String, String>, abort: &Abort, warn: Warn<'_>) -> Result<String, RunError> {
        let comspec = std::env::var("ComSpec").ok();
        let (program, argv, wrapper) = spawn_target(executable, args, cfg!(windows), comspec.as_deref());
        let mut command = Command::new(&program);
        add_args(&mut command, &argv, wrapper);
        hide_window(&mut command);
        command.env_clear().envs(cli_environment(extra)).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
        if abort.aborted() {
            return Err(RunError::Failed);
        }
        let mut child = command.spawn().map_err(|_| RunError::Failed)?;
        let over = Arc::new(AtomicBool::new(false));
        let stdout = Collected::start(child.stdout.take().expect("piped"), MAX_OUTPUT, over.clone());
        let stderr = Collected::start(child.stderr.take().expect("piped"), MAX_OUTPUT, over.clone());
        let started = Instant::now();
        let mut status = None;
        let stopped = loop {
            if status.is_none() {
                match child.try_wait() {
                    Ok(found) => status = found,
                    Err(_) => break Some(Stop::Abort),
                }
            }
            // Node's `close`: the process ended and both streams are at their end.
            if status.is_some() && stdout.finished() && stderr.finished() {
                break None;
            }
            let stop = if abort.aborted() {
                Some(Stop::Abort)
            } else if over.load(Ordering::SeqCst) {
                Some(Stop::Over)
            } else if started.elapsed() > CLI_TIMEOUT {
                Some(Stop::Timeout)
            } else {
                None
            };
            if stop.is_some() {
                if status.is_none() {
                    stop_child(&mut child, wrapper, warn);
                    status = child.try_wait().ok().flatten();
                }
                break stop;
            }
            std::thread::sleep(Duration::from_millis(5));
        };
        let exited_well = status.is_some_and(|s| s.success()) && !over.load(Ordering::SeqCst);
        // A time-out after the process ended with 0 (a process it started kept the pipes) is still a success in Node.
        if exited_well && matches!(stopped, None | Some(Stop::Timeout)) {
            return Ok(stdout.text());
        }
        if stderr.text().contains("KeyIdBackfillError") { Err(RunError::KeyIdBackfill) } else { Err(RunError::Failed) }
    }
}

// ---- finding the CLI ----------------------------------------------------------------------------------------------

/// `access(path, X_OK)`.
#[cfg(unix)]
fn runnable(path: &Path) -> bool {
    nix::unistd::access(path, nix::unistd::AccessFlags::X_OK).is_ok()
}

/// `access(path, X_OK)` of libuv on Windows: the path exists (its attributes can be read).
#[cfg(not(unix))]
fn runnable(path: &Path) -> bool {
    std::fs::symlink_metadata(path).is_ok()
}

/// `realpath`. On Windows without the `\\?\` prefix (`\\?\UNC\` becomes `\\`), as libuv gives it.
fn real_path(path: &Path) -> Option<PathBuf> {
    let real = std::fs::canonicalize(path).ok()?;
    if cfg!(windows)
        && let Some(text) = real.to_str()
    {
        if let Some(rest) = text.strip_prefix(r"\\?\UNC\") {
            return Some(PathBuf::from(format!(r"\\{rest}")));
        }
        if let Some(rest) = text.strip_prefix(r"\\?\") {
            return Some(PathBuf::from(rest));
        }
    }
    Some(real)
}

/// `path.isAbsolute` of this platform (on Windows `\dir` and `/dir` count too).
fn node_absolute(path: &str) -> bool {
    Path::new(path).is_absolute() || (cfg!(windows) && path.starts_with(['/', '\\']))
}

/// `firstCli(names, directories, resolve)`: the first `name` in the first absolute folder that has it.
pub fn first_cli(names: &[&str], directories: &[String], resolve: bool) -> Option<String> {
    let mut seen = HashSet::new();
    for directory in directories.iter().filter(|d| node_absolute(d)) {
        if !seen.insert(directory.clone()) {
            continue;
        }
        for name in names {
            let joined = crate::fsutil::normalize(&Path::new(directory).join(name));
            let path = if resolve { real_path(&joined) } else { Some(joined) };
            if let Some(path) = path.filter(|p| runnable(p)) {
                return Some(path.to_string_lossy().into_owned());
            }
        }
    }
    None
}

fn path_list(value: &str) -> Vec<String> {
    let delimiter = if cfg!(windows) { ';' } else { ':' };
    value.split(delimiter).map(str::to_owned).collect()
}

/// `findCli`: PATH, `/opt/homebrew/bin` and `/usr/local/bin`; on Windows then the registry PATH and the WinGet links;
/// elsewhere (with `search_login_shell`) the login shell's PATH, which then also becomes the PATH of the runs.
#[derive(Debug, Default, Clone, Copy)]
pub struct SystemFinder;

impl CliFinder for SystemFinder {
    fn find(&self, search_login_shell: bool) -> Result<BwCli, ServiceError> {
        let names: &[&str] = if cfg!(windows) { &["bw.exe", "bw.cmd"] } else { &["bw"] };
        let mut directories = path_list(&std::env::var("PATH").unwrap_or_default());
        directories.extend(["/opt/homebrew/bin".to_owned(), "/usr/local/bin".to_owned()]);
        if let Some(executable) = first_cli(names, &directories, true) {
            return Ok(BwCli { executable, launch_path: None });
        }
        if cfg!(windows) {
            let mut folders = windows_registry_path_folders();
            folders.extend(winget_link_folders());
            if let Some(executable) = first_cli(names, &folders, true) {
                return Ok(BwCli { executable, launch_path: None });
            }
        } else if search_login_shell {
            let folders: Vec<String> = login_search_path().into_iter().filter(|f| node_absolute(f)).collect();
            if let Some(executable) = first_cli(names, &folders, false) {
                return Ok(BwCli { executable, launch_path: Some(folders.join(":")) });
            }
        }
        Err(ServiceError::failed(text::CLI_MISSING))
    }
}

fn winget_link_folders() -> Vec<String> {
    let mut folders = Vec::new();
    if let Some(local) = std::env::var("LOCALAPPDATA").ok().filter(|v| !v.is_empty()) {
        folders.push(Path::new(&local).join("Microsoft").join("WinGet").join("Links").to_string_lossy().into_owned());
    }
    if let Some(program_files) = std::env::var("ProgramFiles").ok().filter(|v| !v.is_empty()) {
        folders.push(Path::new(&program_files).join("WinGet").join("Links").to_string_lossy().into_owned());
    }
    folders
}

const WINDOWS_PATH_KEYS: [&str; 2] = ["HKCU\\Environment", "HKLM\\SYSTEM\\CurrentControlSet\\Control\\Session Manager\\Environment"];
const REGISTRY_PATH_REUSE: Duration = Duration::from_secs(5 * 60);
static REGISTRY_PATH: Mutex<Option<(Vec<String>, Instant)>> = Mutex::new(None);
/// `/^\s*Path\s+REG_(?:EXPAND_)?SZ\s+(.*)$/imu`: `reg.exe` ends its lines with CRLF.
static REGISTRY_VALUE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?imR)^\s*Path\s+REG_(?:EXPAND_)?SZ\s+(.*)$").expect("regex"));
static PERCENT_NAME: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"%([^%]+)%").expect("regex"));

/// The folders of the `reg query <key> /v Path` answers, with `%NAME%` replaced by this process's variable.
pub fn registry_path_folders(answers: &[String], var: impl Fn(&str) -> Option<String>) -> Vec<String> {
    answers
        .iter()
        .map(|stdout| REGISTRY_VALUE.captures(stdout).map(|c| c[1].to_owned()).unwrap_or_default())
        .flat_map(|value| value.split(';').map(str::to_owned).collect::<Vec<_>>())
        .map(|folder| PERCENT_NAME.replace_all(js_trim(&folder), |c: &regex::Captures| var(&c[1]).unwrap_or_else(|| c[0].to_owned())).into_owned())
        .filter(|folder| !folder.is_empty())
        .collect()
}

/// `windowsRegistryPathFolders()`: read again after 5 minutes; callers wait for a read that runs.
pub fn windows_registry_path_folders() -> Vec<String> {
    let mut kept = REGISTRY_PATH.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    if let Some((folders, _)) = kept.as_ref().filter(|(_, at)| at.elapsed() < REGISTRY_PATH_REUSE) {
        return folders.clone();
    }
    let reg = PathBuf::from(std::env::var("SystemRoot").unwrap_or_else(|_| "C:\\Windows".into())).join("System32").join("reg.exe");
    let answers: Vec<String> = WINDOWS_PATH_KEYS
        .iter()
        .map(|key| {
            let mut command = Command::new(&reg);
            command.args(["query", key, "/v", "Path"]);
            hide_window(&mut command);
            // execFile: 5 s, 1 MiB (`maxBuffer`); a failure counts as no value.
            match output_within(command, Duration::from_secs(5), 1024 * 1024, false) {
                Some((true, out)) => out,
                _ => String::new(),
            }
        })
        .collect();
    let folders = registry_path_folders(&answers, |name| std::env::var(name).ok());
    *kept = Some((folders.clone(), Instant::now()));
    folders
}

/// Runs `command` without stdin and gives (exit code 0, stdout) when it ends within `timeout` and prints at most
/// `limit` bytes; otherwise it is killed (with its process group when `group`) and the result is None.
fn output_within(mut command: Command, timeout: Duration, limit: usize, group: bool) -> Option<(bool, String)> {
    let mut child = command.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null()).spawn().ok()?;
    let over = Arc::new(AtomicBool::new(false));
    let stdout = Collected::start(child.stdout.take()?, limit, over.clone());
    let started = Instant::now();
    let mut status = None;
    loop {
        if status.is_none() {
            status = child.try_wait().ok()?;
        }
        if status.is_some() && stdout.finished() && !over.load(Ordering::SeqCst) {
            break;
        }
        if over.load(Ordering::SeqCst) || started.elapsed() > timeout {
            kill_now(&mut child, group);
            let _ = child.wait();
            return None;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    Some((status?.success(), stdout.text()))
}

/// SIGKILL to the process group (`process.kill(-pid, "SIGKILL")`), or the child alone.
fn kill_now(child: &mut Child, group: bool) {
    #[cfg(unix)]
    if group && let Ok(pid) = i32::try_from(child.id()) {
        let _ = nix::sys::signal::killpg(nix::unistd::Pid::from_raw(pid), nix::sys::signal::Signal::SIGKILL);
    }
    let _ = group;
    let _ = child.kill();
}

/// `detached: true` of Node: the login shell runs in a session of its own, without the app's terminal, so that an
/// interactive shell cannot stop on (or take) that terminal, and a time-out can end all that it started.
#[cfg(unix)]
#[allow(unsafe_code)] // one async-signal-safe call between fork and exec, see the SAFETY note
fn detach(command: &mut Command) {
    use std::os::unix::process::CommandExt;
    // SAFETY: the closure runs in the child between fork and exec. It calls only setsid(2), which is
    // async-signal-safe; it does not allocate, take a lock or touch memory that the parent shares.
    unsafe {
        command.pre_exec(|| nix::unistd::setsid().map(drop).map_err(std::io::Error::from));
    }
}

const MAC_LOGIN_SHELLS: [&str; 5] = ["bash", "fish", "ksh", "sh", "zsh"];
const LOGIN_SHELL_TIMEOUT: Duration = Duration::from_secs(5);
const LOGIN_SHELL_MAX_OUTPUT: usize = 64 * 1024;
const LOGIN_PATH_TTL: Duration = Duration::from_secs(60);
static LOGIN_PATH: Mutex<Option<(Vec<String>, Instant)>> = Mutex::new(None);

/// `path.posix.basename` (trailing slashes do not count).
fn posix_basename(path: &str) -> &str {
    path.trim_end_matches('/').rsplit('/').next().unwrap_or_default()
}

/// `loginShellCommand()`: macOS uses `$SHELL` only when it is an absolute path to one of the usual shells, else
/// `/bin/zsh -lic`; Linux uses `$SHELL` when it is set, else `/bin/sh -lc`. `sh` gets `-lc`, the others `-lic`.
pub fn login_shell_command(linux: bool, shell: Option<&str>) -> (String, &'static str) {
    let preferred = shell.map(js_trim).filter(|s| !s.is_empty());
    let usual = |p: &str| p.starts_with('/') && MAC_LOGIN_SHELLS.contains(&posix_basename(p));
    match preferred {
        _ if !linux && !preferred.is_some_and(usual) => ("/bin/zsh".to_owned(), "-lic"),
        None => ("/bin/sh".to_owned(), "-lc"),
        Some(p) => (p.to_owned(), if p.ends_with("/sh") { "-lc" } else { "-lic" }),
    }
}

/// The last line of the shell's output, trimmed (`stdout.split(/\r?\n/u).pop()?.trim()`).
fn last_line(stdout: &str) -> &str {
    js_trim(stdout.rsplit('\n').next().unwrap_or_default())
}

/// `loginSearchPath()`: the login shell's PATH, then this process's PATH, without repeats or empty parts. A failed
/// read counts as an empty PATH. Kept for 60 seconds; callers wait for a read that runs.
pub fn login_search_path() -> Vec<String> {
    let mut kept = LOGIN_PATH.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    if let Some((folders, _)) = kept.as_ref().filter(|(_, at)| at.elapsed() < LOGIN_PATH_TTL) {
        return folders.clone();
    }
    let read_at = Instant::now();
    let (shell, flags) = login_shell_command(cfg!(target_os = "linux"), std::env::var("SHELL").ok().as_deref());
    let mut command = Command::new(shell);
    command.args([flags, "printf %s \"$PATH\""]);
    hide_window(&mut command);
    #[cfg(unix)]
    detach(&mut command);
    let shell_path = match output_within(command, LOGIN_SHELL_TIMEOUT, LOGIN_SHELL_MAX_OUTPUT, true) {
        Some((true, out)) => last_line(&out).to_owned(),
        _ => String::new(),
    };
    let folders = merged_search_path(&shell_path, &std::env::var("PATH").unwrap_or_default());
    *kept = Some((folders.clone(), read_at));
    folders
}

/// `[...new Set([...shellPath.split(":"), ...PATH.split(":")].filter(Boolean))]`.
pub fn merged_search_path(shell_path: &str, process_path: &str) -> Vec<String> {
    let mut seen = HashSet::new();
    shell_path.split(':').chain(process_path.split(':')).filter(|f| !f.is_empty() && seen.insert(*f)).map(str::to_owned).collect()
}

// ---- the managed CLI ----------------------------------------------------------------------------------------------

pub const BITWARDEN_CLI_VERSION: &str = "2026.9.1";
const MAX_ARCHIVE_BYTES: u64 = 64 * 1024 * 1024;
const DOWNLOAD_TIMEOUT: Duration = Duration::from_secs(5 * 60);
/// `error.provider.archiveUnreadable` and `error.provider.archiveSpecialFile`.
pub const ARCHIVE_UNREADABLE: &str = "The runtime archive cannot be read or uses an unsupported format.";
pub const ARCHIVE_SPECIAL_FILE: &str = "The runtime archive contains a link or special file.";

/// The release archive of each runtime target (`ARCHIVES` of bitwarden-cli-installer.ts).
pub fn archive_of(target: &str) -> Option<(&'static str, &'static str)> {
    Some(match target {
        "darwin-arm64" => ("bw-macos-arm64", "9f52edf5fb855e277315c1106f1bae326a87c41b425a4c0e00fd1440e77fa0a6"),
        "darwin-x64" => ("bw-macos", "7996558e562a7e5d1ef167f625e4dfde0230fe87246e01caf647aff5501ca658"),
        "linux-x64" => ("bw-linux", "84289eaf59d691f04242605112f21b00e8dba65acdedbc60dde001a2860f2097"),
        "linux-arm64" => ("bw-linux-arm64", "c451c773378a6f1f041ea26568a897b285a8656bee16a16e4914ce9e40fb7c79"),
        "win32-x64" => ("bw-windows", "51712d5e21903cdd719847bd082041e0fafadd665e9bbf5d8cbfbbdcc8e36900"),
        _ => return None,
    })
}

/// `managedBitwardenCli({ directory, target })`: the pinned release, checked by its SHA-256.
#[derive(Debug, Clone, PartialEq)]
pub struct ManagedCli {
    pub directory: PathBuf,
    pub executable: &'static str,
    pub url: String,
    pub sha256: String,
}

impl ManagedCli {
    pub fn for_target(directory: impl Into<PathBuf>, target: &str) -> Option<Self> {
        let (name, sha256) = archive_of(target)?;
        Some(Self {
            directory: directory.into(),
            executable: if target == "win32-x64" { "bw.exe" } else { "bw" },
            url: format!("https://github.com/bitwarden/clients/releases/download/cli-v{BITWARDEN_CLI_VERSION}/{name}-{BITWARDEN_CLI_VERSION}.zip"),
            sha256: sha256.to_owned(),
        })
    }

    pub fn path(&self) -> PathBuf {
        self.directory.join(BITWARDEN_CLI_VERSION).join(self.executable)
    }

    /// `downloadArchive`: the body into `archive` (mode 0600) and its SHA-256 in hex. A status that is not 2xx and a
    /// size over 64 MiB fail with the install text; other failures keep their own text.
    fn download(&self, archive: &Path, abort: &Abort) -> Result<String, ServiceError> {
        let failed = || ServiceError::failed(text::CLI_INSTALL_FAILED);
        // Like Node's fetch: redirects are followed (GitHub sends one) and no proxy is read from the environment.
        let agent: ureq::Agent = ureq::Agent::config_builder().http_status_as_error(false).tls_config(codebot_tls::for_ureq()).proxy(None).timeout_global(Some(DOWNLOAD_TIMEOUT)).build().into();
        let response = agent.get(&self.url).call().map_err(|e| ServiceError::failed(format!("fetch failed: {e}")))?;
        if !response.status().is_success() {
            return Err(failed());
        }
        let declared = response.headers().get("content-length").and_then(|v| v.to_str().ok()).map(str::to_owned);
        if crate::model_server_http::declared_length(declared.as_deref()).is_some_and(|d| d > MAX_ARCHIVE_BYTES as f64) {
            return Err(failed());
        }
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create(true).truncate(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut file = options.open(archive)?;
        let mut hash = Sha256::new();
        let mut body = response.into_body().into_with_config().limit(MAX_ARCHIVE_BYTES + 1).reader();
        let mut size: u64 = 0;
        let mut chunk = vec![0u8; 64 * 1024];
        loop {
            if abort.aborted() {
                return Err(ServiceError::failed("This operation was aborted"));
            }
            let n = body.read(&mut chunk).map_err(|e| ServiceError::failed(e.to_string()))?;
            if n == 0 {
                break;
            }
            size += n as u64;
            if size > MAX_ARCHIVE_BYTES {
                return Err(failed());
            }
            hash.update(&chunk[..n]);
            file.write_all(&chunk[..n])?;
        }
        Ok(hash.finalize().iter().map(|b| format!("{b:02x}")).collect())
    }
}

impl CliInstaller for ManagedCli {
    fn install(&self, abort: &Abort) -> Result<String, ServiceError> {
        let path = self.path();
        if std::fs::metadata(&path).is_ok_and(|m| m.is_file()) {
            return Ok(path.to_string_lossy().into_owned());
        }
        let destination = self.directory.join(BITWARDEN_CLI_VERSION);
        let id: String = uuid::Uuid::new_v4().simple().to_string().chars().take(12).collect();
        let staging = self.directory.join(format!(".staging-{id}"));
        let archive = self.directory.join(format!(".staging-{id}.zip"));
        std::fs::create_dir_all(&self.directory)?;
        let result = (|| {
            let digest = self.download(&archive, abort)?;
            if digest != self.sha256 {
                return Err(ServiceError::failed(text::CLI_INSTALL_FAILED));
            }
            std::fs::create_dir(&staging)?;
            extract_zip_files(&archive, &staging, &[self.executable], text::CLI_INSTALL_FAILED)?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                std::fs::set_permissions(staging.join(self.executable), std::fs::Permissions::from_mode(0o755))?;
            }
            remove_path(&destination)?;
            std::fs::rename(&staging, &destination)?;
            Ok(path.to_string_lossy().into_owned())
        })();
        let _ = std::fs::remove_file(&archive);
        let _ = remove_path(&staging);
        result
    }
}

/// `rm(path, { recursive: true, force: true })`.
pub(crate) fn remove_path(path: &Path) -> std::io::Result<()> {
    let result = match std::fs::symlink_metadata(path) {
        Ok(meta) if meta.is_dir() => std::fs::remove_dir_all(path),
        Ok(_) => std::fs::remove_file(path),
        Err(e) => Err(e),
    };
    match result {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        other => other,
    }
}

// ---- extractZipFiles ----------------------------------------------------------------------------------------------

struct ZipEntry {
    name: String,
    method: u16,
    crc: u32,
    compressed_bytes: u32,
    bytes: u32,
    local_header_offset: u32,
}

fn le16(b: &[u8], at: usize) -> u16 {
    u16::from_le_bytes([b[at], b[at + 1]])
}

fn le32(b: &[u8], at: usize) -> u32 {
    u32::from_le_bytes([b[at], b[at + 1], b[at + 2], b[at + 3]])
}

fn unreadable() -> ServiceError {
    ServiceError::failed(ARCHIVE_UNREADABLE)
}

/// `readAt(handle, position, length)`: exactly `length` bytes.
fn read_at(mut file: &File, position: u64, length: usize) -> Result<Vec<u8>, ServiceError> {
    let mut buffer = vec![0u8; length];
    file.seek(SeekFrom::Start(position))?;
    file.read_exact(&mut buffer).map_err(|_| unreadable())?;
    Ok(buffer)
}

/// `readZipDirectory`: the central directory. Each entry must be a plain file or folder, stored or deflated, not
/// encrypted and not ZIP64; an entry that `accepts` refuses, or a repeated name, fails with `message`.
fn read_zip_directory(file: &File, accepts: impl Fn(&str) -> bool, message: &str) -> Result<Vec<ZipEntry>, ServiceError> {
    let size = file.metadata()?.len();
    let tail_bytes = size.min(22 + 0xffff);
    let tail = read_at(file, size - tail_bytes, tail_bytes as usize)?;
    if tail.len() < 22 {
        return Err(unreadable());
    }
    let end = (0..=tail.len() - 22).rev().find(|&i| le32(&tail, i) == 0x0605_4b50).ok_or_else(unreadable)?;
    let count = le16(&tail, end + 10);
    let directory_bytes = le32(&tail, end + 12);
    let directory_offset = le32(&tail, end + 16);
    if count == 0xffff || directory_bytes == 0xffff_ffff || directory_offset == 0xffff_ffff {
        return Err(unreadable());
    }
    let directory = read_at(file, u64::from(directory_offset), directory_bytes as usize)?;
    let mut entries: Vec<ZipEntry> = Vec::new();
    let mut offset = 0usize;
    for _ in 0..count {
        if offset + 46 > directory.len() || le32(&directory, offset) != 0x0201_4b50 {
            return Err(unreadable());
        }
        let made_by = le16(&directory, offset + 4) >> 8;
        let flags = le16(&directory, offset + 8);
        let name_bytes = usize::from(le16(&directory, offset + 28));
        let extra_bytes = usize::from(le16(&directory, offset + 30));
        let comment_bytes = usize::from(le16(&directory, offset + 32));
        let unix_mode = le32(&directory, offset + 38) >> 16;
        let name_end = (offset + 46 + name_bytes).min(directory.len());
        let entry = ZipEntry {
            name: String::from_utf8_lossy(&directory[offset + 46..name_end]).into_owned(),
            method: le16(&directory, offset + 10),
            crc: le32(&directory, offset + 16),
            compressed_bytes: le32(&directory, offset + 20),
            bytes: le32(&directory, offset + 24),
            local_header_offset: le32(&directory, offset + 42),
        };
        offset += 46 + name_bytes + extra_bytes + comment_bytes;
        let folder = entry.name.ends_with('/');
        let kind = if folder { 0o040000 } else { 0o100000 };
        let unix_type = unix_mode & 0o170000;
        if made_by == 3 && unix_type != 0 && unix_type != kind {
            return Err(ServiceError::failed(ARCHIVE_SPECIAL_FILE));
        }
        if folder && entry.bytes != 0 {
            return Err(unreadable());
        }
        if flags & 1 != 0 || ![0, 8].contains(&entry.method) || entry.compressed_bytes == 0xffff_ffff {
            return Err(unreadable());
        }
        if !accepts(&entry.name) || entries.iter().any(|other| other.name == entry.name) {
            return Err(ServiceError::failed(message));
        }
        entries.push(entry);
    }
    Ok(entries)
}

/// `zipDataOffset`: where the entry's data starts, after its local header.
fn zip_data_offset(file: &File, entry: &ZipEntry) -> Result<u64, ServiceError> {
    let header = read_at(file, u64::from(entry.local_header_offset), 30)?;
    if le32(&header, 0) != 0x0403_4b50 {
        return Err(unreadable());
    }
    Ok(u64::from(entry.local_header_offset) + 30 + u64::from(le16(&header, 26)) + u64::from(le16(&header, 28)))
}

/// `extractZipEntry`: a new file (`wx`) with the entry's bytes, checked by size and CRC-32.
fn extract_zip_entry(archive: &Path, data_start: u64, entry: &ZipEntry, path: &Path) -> Result<(), ServiceError> {
    let mut output = std::fs::OpenOptions::new().write(true).create_new(true).open(path)?;
    let mut crc = crc32fast::Hasher::new();
    let mut bytes: u64 = 0;
    if entry.compressed_bytes != 0 {
        let mut input = File::open(archive)?;
        input.seek(SeekFrom::Start(data_start))?;
        let limited = input.take(u64::from(entry.compressed_bytes));
        let mut reader: Box<dyn Read> = if entry.method == 8 { Box::new(flate2::read::DeflateDecoder::new(limited)) } else { Box::new(limited) };
        let mut chunk = vec![0u8; 64 * 1024];
        loop {
            let n = reader.read(&mut chunk).map_err(|_| unreadable())?;
            if n == 0 {
                break;
            }
            crc.update(&chunk[..n]);
            bytes += n as u64;
            if bytes > u64::from(entry.bytes) {
                return Err(unreadable());
            }
            output.write_all(&chunk[..n])?;
        }
    }
    if bytes != u64::from(entry.bytes) || crc.finalize() != entry.crc {
        return Err(unreadable());
    }
    Ok(())
}

/// `extractZipFiles(archive, destination, names, message)`: the archive must hold exactly `names`, nothing else.
pub fn extract_zip_files(archive: &Path, destination: &Path, names: &[&str], message: &str) -> Result<(), ServiceError> {
    let file = File::open(archive)?;
    let entries = read_zip_directory(&file, |name| names.contains(&name), message)?;
    if entries.len() != names.len() {
        return Err(ServiceError::failed(message));
    }
    for entry in &entries {
        let data_start = zip_data_offset(&file, entry)?;
        extract_zip_entry(archive, data_start, entry, &destination.join(&entry.name))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn batch_arguments_and_cmd_wrappers() {
        assert_eq!(batch_argument("list"), "list");
        assert_eq!(batch_argument("--folderid"), "--folderid");
        assert_eq!(batch_argument("https://vault.example.com/x"), "https://vault.example.com/x");
        assert_eq!(batch_argument(""), "\"\"");
        assert_eq!(batch_argument("a b"), "\"a b\"");
        assert_eq!(batch_argument("100%"), "\"100%%cd:~,%\"");
        // A quote is doubled for cmd.exe; the backslashes before it are doubled too.
        assert_eq!(batch_argument(r#"say "hi""#), r#""say ""hi""""#);
        assert_eq!(batch_argument(r#"a\"b"#), r#""a\\""b""#);
        assert_eq!(batch_argument(r"C:\dir with space\"), r#""C:\dir with space\\""#);
        assert_eq!(batch_argument("é"), "\"é\"");
        let args = vec!["get".to_owned(), "item".to_owned(), "a b".to_owned()];
        assert_eq!(spawn_target("/usr/bin/bw", &args, false, None), ("/usr/bin/bw".to_owned(), args.clone(), false));
        assert_eq!(spawn_target(r"C:\bw.exe", &args, true, None), (r"C:\bw.exe".to_owned(), args.clone(), false));
        let (program, argv, verbatim) = spawn_target(r"C:\npm\bw.CMD", &args, true, Some(" C:\\Windows\\system32\\cmd.exe "));
        assert_eq!(program, r"C:\Windows\system32\cmd.exe");
        assert!(verbatim);
        assert_eq!(argv, vec!["/d", "/s", "/c", r#"""C:\npm\bw.CMD" get item "a b"""#]);
        assert_eq!(spawn_target(r"C:\100%\bw.bat", &[], true, Some(" ")).0, "cmd.exe");
        // The whole command line is quoted once more: `"` + `"C:\100%%cd:~,%\bw.bat"` + `"`.
        assert_eq!(spawn_target(r"C:\100%\bw.bat", &[], true, None).1[3], r#"""C:\100%%cd:~,%\bw.bat"""#);
        assert_eq!(batch_argument("50%"), r#""50%%cd:~,%""#);
    }

    #[test]
    fn registry_path_answers() {
        let answers = vec![
            "\r\nHKEY_CURRENT_USER\\Environment\r\n    Path    REG_EXPAND_SZ    %LOCALAPPDATA%\\Microsoft\\WindowsApps; C:\\Tools ;%NOPE%\\x;;\r\n\r\n".to_owned(),
            "\r\nHKEY_LOCAL_MACHINE\\...\r\n    PATH    REG_SZ    C:\\Windows\\system32\r\n".to_owned(),
            "ERROR: The system was unable to find the specified registry key or value.".to_owned(),
            "    Path    REG_SZ    C:\\No CRLF".to_owned(),
        ];
        let folders = registry_path_folders(&answers, |name| (name == "LOCALAPPDATA").then(|| "C:\\Users\\u\\AppData\\Local".to_owned()));
        assert_eq!(folders, vec!["C:\\Users\\u\\AppData\\Local\\Microsoft\\WindowsApps", "C:\\Tools", "%NOPE%\\x", "C:\\Windows\\system32", "C:\\No CRLF"]);
    }

    #[test]
    fn login_shell_rules() {
        assert_eq!(login_shell_command(false, Some("/bin/bash")), ("/bin/bash".to_owned(), "-lic"));
        assert_eq!(login_shell_command(false, Some(" /opt/homebrew/bin/fish ")), ("/opt/homebrew/bin/fish".to_owned(), "-lic"));
        assert_eq!(login_shell_command(false, Some("/usr/local/bin/nu")), ("/bin/zsh".to_owned(), "-lic"));
        assert_eq!(login_shell_command(false, Some("bash")), ("/bin/zsh".to_owned(), "-lic"));
        assert_eq!(login_shell_command(false, None), ("/bin/zsh".to_owned(), "-lic"));
        assert_eq!(login_shell_command(false, Some("/bin/sh")), ("/bin/sh".to_owned(), "-lc"));
        assert_eq!(login_shell_command(true, None), ("/bin/sh".to_owned(), "-lc"));
        assert_eq!(login_shell_command(true, Some(" ")), ("/bin/sh".to_owned(), "-lc"));
        assert_eq!(login_shell_command(true, Some("nu")), ("nu".to_owned(), "-lic"));
        assert_eq!(login_shell_command(true, Some("/usr/bin/sh")), ("/usr/bin/sh".to_owned(), "-lc"));
        assert_eq!(last_line("banner\r\n/a:/b\r\n"), "");
        assert_eq!(last_line("banner\n /a:/b "), "/a:/b");
        assert_eq!(merged_search_path("/a::/b:/a", "/b:/c:"), vec!["/a", "/b", "/c"]);
        assert_eq!(merged_search_path("", ""), Vec::<String>::new());
    }

    #[test]
    fn archives_and_paths() {
        let cli = ManagedCli::for_target("/data/bw", "darwin-arm64").unwrap();
        assert_eq!(cli.url, "https://github.com/bitwarden/clients/releases/download/cli-v2026.9.1/bw-macos-arm64-2026.9.1.zip");
        assert_eq!(cli.path(), PathBuf::from("/data/bw").join("2026.9.1").join("bw"));
        assert_eq!(ManagedCli::for_target("/d", "win32-x64").unwrap().executable, "bw.exe");
        assert!(ManagedCli::for_target("/d", "win32-arm64").is_none());
    }

    #[cfg(unix)]
    #[test]
    fn first_cli_takes_the_first_runnable_file() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(dir.path()).unwrap();
        let (a, b) = (root.join("a"), root.join("b"));
        std::fs::create_dir_all(&a).unwrap();
        std::fs::create_dir_all(&b).unwrap();
        std::fs::write(a.join("bw"), "").unwrap();
        std::fs::write(b.join("bw"), "#!/bin/sh\n").unwrap();
        std::fs::set_permissions(b.join("bw"), std::fs::Permissions::from_mode(0o755)).unwrap();
        std::os::unix::fs::symlink(b.join("bw"), a.join("link")).unwrap();
        let dirs = |list: &[&Path]| list.iter().map(|p| p.to_string_lossy().into_owned()).collect::<Vec<_>>();
        assert_eq!(first_cli(&["bw"], &dirs(&[Path::new("relative"), &a, &b]), true), Some(b.join("bw").to_string_lossy().into_owned()));
        // A link resolves to its target with `resolve`, and stays as it is without.
        assert_eq!(first_cli(&["link"], &dirs(&[&a]), true), Some(b.join("bw").to_string_lossy().into_owned()));
        assert_eq!(first_cli(&["link"], &dirs(&[&a]), false), Some(a.join("link").to_string_lossy().into_owned()));
        assert_eq!(first_cli(&["bw"], &dirs(&[&a]), true), None, "no execute bit");
        // `join` normalizes the folder text.
        let messy = format!("{}/../b/.", a.to_string_lossy());
        assert_eq!(first_cli(&["bw"], &[messy], false), Some(b.join("bw").to_string_lossy().into_owned()));
    }

    #[cfg(unix)]
    #[test]
    fn the_system_runner_keeps_the_rules_of_run_bitwarden_cli() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let script = dir.path().join("bw");
        std::fs::write(
            &script,
            "#!/bin/sh\ncase \"$1\" in\n  env) env | sort ;;\n  fail) echo 'KeyIdBackfillError: x' >&2; exit 1 ;;\n  plain-fail) echo nope >&2; exit 3 ;;\n  sleep) sleep 30 ;;\n  big) head -c 9000000 /dev/zero ;;\n  *) printf '%s|' \"$@\" ;;\nesac\n",
        )
        .unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
        let exe = script.to_string_lossy().into_owned();
        let runner = SystemRunner;
        let warn = |_: &str, _: Value| {};
        let run = |args: &[&str], abort: &Abort| runner.run(&exe, &args.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>(), &BTreeMap::from([("BW_SESSION".to_owned(), "key".to_owned())]), abort, &warn);
        assert_eq!(run(&["get", "item", "a b"], &Abort::new()).unwrap(), "get|item|a b|");
        let env = run(&["env"], &Abort::new()).unwrap();
        assert!(env.contains("BITWARDENCLI_INTERACTIVE=false\n"));
        assert!(env.contains("BW_SESSION=key\n"));
        assert!(!env.lines().any(|l| l.starts_with("CARGO=")), "only the listed variables pass");
        assert_eq!(run(&["fail"], &Abort::new()), Err(RunError::KeyIdBackfill));
        assert_eq!(run(&["plain-fail"], &Abort::new()), Err(RunError::Failed));
        assert_eq!(run(&["big"], &Abort::new()), Err(RunError::Failed), "more than 8 MiB");
        let abort = Abort::new();
        let stopper = abort.clone();
        let started = Instant::now();
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(200));
            stopper.abort();
        });
        assert_eq!(run(&["sleep"], &abort), Err(RunError::Failed));
        assert!(started.elapsed() < Duration::from_secs(10), "SIGTERM ends the run");
        let parent = Abort::new();
        parent.abort();
        assert_eq!(run(&["x"], &Abort::child_of(&parent)), Err(RunError::Failed), "a stopped parent stops the run");
    }

    /// A ZIP archive of `entries` (name, data, deflate, unix mode), like the release archives.
    fn zip_of(entries: &[(&str, &[u8], bool, u32)]) -> Vec<u8> {
        use flate2::write::DeflateEncoder;
        let (mut out, mut directory) = (Vec::new(), Vec::new());
        for (name, data, deflate, mode) in entries {
            let packed = if *deflate {
                let mut encoder = DeflateEncoder::new(Vec::new(), flate2::Compression::default());
                encoder.write_all(data).unwrap();
                encoder.finish().unwrap()
            } else {
                data.to_vec()
            };
            let crc = crc32fast::hash(data);
            let method: u16 = if *deflate { 8 } else { 0 };
            let offset = out.len() as u32;
            out.extend(0x0403_4b50u32.to_le_bytes());
            out.extend([20, 0, 0, 0]);
            out.extend(method.to_le_bytes());
            out.extend([0, 0, 0, 0]);
            out.extend(crc.to_le_bytes());
            out.extend((packed.len() as u32).to_le_bytes());
            out.extend((data.len() as u32).to_le_bytes());
            out.extend((name.len() as u16).to_le_bytes());
            out.extend(0u16.to_le_bytes());
            out.extend(name.as_bytes());
            out.extend(&packed);
            directory.extend(0x0201_4b50u32.to_le_bytes());
            directory.extend([20, 3, 20, 0, 0, 0]);
            directory.extend(method.to_le_bytes());
            directory.extend([0, 0, 0, 0]);
            directory.extend(crc.to_le_bytes());
            directory.extend((packed.len() as u32).to_le_bytes());
            directory.extend((data.len() as u32).to_le_bytes());
            directory.extend((name.len() as u16).to_le_bytes());
            directory.extend([0, 0, 0, 0, 0, 0, 0, 0]);
            directory.extend((mode << 16).to_le_bytes());
            directory.extend(offset.to_le_bytes());
            directory.extend(name.as_bytes());
        }
        let start = out.len() as u32;
        out.extend(&directory);
        out.extend(0x0605_4b50u32.to_le_bytes());
        out.extend([0, 0, 0, 0]);
        out.extend((entries.len() as u16).to_le_bytes());
        out.extend((entries.len() as u16).to_le_bytes());
        out.extend((directory.len() as u32).to_le_bytes());
        out.extend(start.to_le_bytes());
        out.extend([0, 0]);
        out
    }

    #[test]
    fn extract_zip_files_takes_exactly_the_named_files() {
        let dir = tempfile::tempdir().unwrap();
        let extract = |bytes: Vec<u8>| {
            let archive = dir.path().join("a.zip");
            std::fs::write(&archive, bytes).unwrap();
            let out = dir.path().join(format!("out-{}", uuid::Uuid::new_v4()));
            std::fs::create_dir(&out).unwrap();
            extract_zip_files(&archive, &out, &["bw"], "named").map(|()| std::fs::read(out.join("bw")).unwrap()).map_err(|e| e.message)
        };
        let data = b"#!/bin/sh\necho fake bw\n".repeat(50);
        assert_eq!(extract(zip_of(&[("bw", &data, true, 0o100755)])).unwrap(), data);
        assert_eq!(extract(zip_of(&[("bw", &data, false, 0)])).unwrap(), data);
        assert_eq!(extract(zip_of(&[("bw", b"", false, 0o100644)])).unwrap(), b"");
        assert_eq!(extract(zip_of(&[("bw", &data, true, 0), ("README", b"x", false, 0)])).unwrap_err(), "named");
        assert_eq!(extract(zip_of(&[("bw", &data, true, 0), ("bw", &data, true, 0)])).unwrap_err(), "named");
        assert_eq!(extract(zip_of(&[])).unwrap_err(), "named");
        assert_eq!(extract(zip_of(&[("bw", b"/etc/passwd", false, 0o120777)])).unwrap_err(), ARCHIVE_SPECIAL_FILE);
        let mut broken = zip_of(&[("bw", &data, false, 0)]);
        broken[40] ^= 1;
        assert_eq!(extract(broken).unwrap_err(), ARCHIVE_UNREADABLE, "the CRC does not match");
        let mut encrypted = zip_of(&[("bw", &data, false, 0)]);
        let central = encrypted.len() - 22 - 46 - 2;
        encrypted[central + 8] = 1;
        assert_eq!(extract(encrypted).unwrap_err(), ARCHIVE_UNREADABLE);
        assert_eq!(extract(b"not a zip".to_vec()).unwrap_err(), ARCHIVE_UNREADABLE);
    }

    /// Serves `body` with `status` to each of `count` requests; gives the URL and the request lines.
    fn serve(status: u16, body: Vec<u8>, count: usize) -> (String, std::thread::JoinHandle<Vec<String>>) {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/bw.zip", listener.local_addr().unwrap());
        let server = std::thread::spawn(move || {
            let mut lines = Vec::new();
            for _ in 0..count {
                let (mut stream, _) = listener.accept().unwrap();
                let mut request = Vec::new();
                let mut byte = [0u8; 1];
                while !request.ends_with(b"\r\n\r\n") && stream.read(&mut byte).unwrap() == 1 {
                    request.push(byte[0]);
                }
                lines.push(String::from_utf8_lossy(&request).lines().next().unwrap_or_default().to_owned());
                let head = format!("HTTP/1.1 {status} X\r\ncontent-length: {}\r\nconnection: close\r\n\r\n", body.len());
                stream.write_all(head.as_bytes()).unwrap();
                stream.write_all(&body).unwrap();
            }
            lines
        });
        (url, server)
    }

    #[test]
    fn the_managed_cli_is_downloaded_checked_and_kept() {
        let dir = tempfile::tempdir().unwrap();
        let data = b"#!/bin/sh\necho managed\n".to_vec();
        let archive = zip_of(&[("bw", &data, true, 0o100755)]);
        let sha: String = Sha256::digest(&archive).iter().map(|b| format!("{b:02x}")).collect();
        let (url, server) = serve(200, archive.clone(), 1);
        let cli = ManagedCli { directory: dir.path().join("cli"), executable: "bw", url, sha256: sha.clone() };
        let path = cli.install(&Abort::new()).unwrap();
        assert_eq!(PathBuf::from(&path), cli.path());
        assert_eq!(std::fs::read(&path).unwrap(), data);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(std::fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o755);
        }
        assert_eq!(server.join().unwrap(), vec!["GET /bw.zip HTTP/1.1"]);
        // Installed: no download at all (the URL does not answer).
        let kept = ManagedCli { url: "http://127.0.0.1:9/none.zip".to_owned(), ..cli.clone() };
        assert_eq!(kept.install(&Abort::new()).unwrap(), path);
        let names = |p: &Path| std::fs::read_dir(p).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect::<Vec<_>>();
        assert_eq!(names(&cli.directory), vec![BITWARDEN_CLI_VERSION], "no staging files are left");
        // Another archive than the pinned one, and an HTTP failure: the install text.
        let other = ManagedCli { directory: dir.path().join("other"), ..cli.clone() };
        let (url, server) = serve(200, zip_of(&[("bw", b"changed", false, 0)]), 1);
        assert_eq!(ManagedCli { url, ..other.clone() }.install(&Abort::new()).unwrap_err().message, text::CLI_INSTALL_FAILED);
        server.join().unwrap();
        let (url, server) = serve(404, b"missing".to_vec(), 1);
        assert_eq!(ManagedCli { url, ..other.clone() }.install(&Abort::new()).unwrap_err().message, text::CLI_INSTALL_FAILED);
        server.join().unwrap();
        assert!(names(&other.directory).is_empty(), "no staging files are left");
        // No server at all: fetch's own failure.
        let error = ManagedCli { url: "http://127.0.0.1:9/none.zip".to_owned(), ..other }.install(&Abort::new()).unwrap_err();
        assert!(error.message.starts_with("fetch failed"), "{}", error.message);
    }
}
