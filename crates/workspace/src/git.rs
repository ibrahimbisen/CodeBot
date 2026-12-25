//! Port of src/main/explorer/explorer-git.ts. Shells out to `git` with the same arguments, environment, time
//! limits and output cap as the TypeScript code, and parses the same formats. Status looks for repositories in
//! the subfolders of a root that is not one; log reads refs in a second call and can read every branch.
use crate::error::{Error, Result, text};
use crate::limits;
use crate::paths::{Root, is_inside, normalize, resolve_inside, resolve_nearest, s, same_path};
use crate::text::decode_text;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, LazyLock, Mutex};
use std::time::{Duration, Instant};
use tokio::io::AsyncReadExt;
use tokio::process::{Child, Command};

mod actions;
pub use actions::{ActionInput, RunInput};

const GIT_TIMEOUT: Duration = Duration::from_secs(20);
const GIT_PROBE_TIMEOUT: Duration = Duration::from_secs(8);
const GIT_REFS_TIMEOUT: Duration = Duration::from_secs(4);
const SLOW_REFS_PAUSE: Duration = Duration::from_secs(10 * 60);
/// SIGTERM to SIGKILL of a stopped git. Unix only: Windows has no gentle stop, so `start_kill` ends it at once.
#[cfg(unix)]
const GIT_KILL_GRACE: Duration = Duration::from_secs(2);
const DISCOVERY_BUDGET: Duration = Duration::from_millis(1_500);
const DISCOVERY_DEPTH: usize = 2;
const DISCOVERY_FOLDERS: usize = 400;
const DISCOVERY_BATCH: usize = 16;
const DISCOVERY_SKIPPED: &[&str] = &["node_modules"];
const GIT_SETTINGS: [&str; 8] =
    ["-c", "core.fsmonitor=false", "-c", "core.quotepath=false", "-c", "core.trustctime=false", "-c", "core.checkStat=minimal"];
const ALL_BRANCHES: [&str; 4] = ["--branches", "--remotes", "--tags", "HEAD"];
const GIT_OUTPUT_BYTES: usize = 32 * 1_024 * 1_024;
const BINARY_SNIFF_BYTES: usize = 8_000;
const FIELD: char = '\u{1f}';

static CLOUD_FOLDER: LazyLock<regex::Regex> =
    LazyLock::new(|| regex::Regex::new(r"[\\/]Library[\\/](?:CloudStorage|Mobile Documents)[\\/]").expect("valid pattern"));
static EMPTY_HISTORY: LazyLock<regex::Regex> =
    LazyLock::new(|| regex::Regex::new(r"(?i)does not have any commits yet|bad default revision|unknown revision").expect("valid pattern"));

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub enum State {
    #[serde(rename = "ready")]
    Ready,
    #[serde(rename = "not-repository")]
    NotRepository,
    #[serde(rename = "git-missing")]
    GitMissing,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Change {
    Added,
    Modified,
    Deleted,
    Renamed,
    Untracked,
    Conflicted,
    Ignored,
}

#[derive(Debug, Clone, Deserialize)]
pub struct StatusInput {
    pub root: String,
    pub ignored: bool,
    #[serde(default)]
    pub repository: Option<String>,
}
#[derive(Debug, Clone, Deserialize)]
pub struct LogInput {
    pub root: String,
    pub skip: u64,
    pub limit: u64,
    #[serde(rename = "allBranches", default)]
    pub all_branches: Option<bool>,
    #[serde(default)]
    pub repository: Option<String>,
    /// Run `git fetch --all` before the log, so new remote commits show.
    #[serde(default)]
    pub fetch: Option<bool>,
    /// Show only the commits that touched the folder, when the folder is a part of the repository. The host sets it for a
    /// member who has a share of this folder only.
    #[serde(rename = "folderOnly", default)]
    pub folder_only: Option<bool>,
}
#[derive(Debug, Clone, Deserialize)]
pub struct CommitInput {
    pub root: String,
    pub hash: String,
    #[serde(default)]
    pub repository: Option<String>,
}
#[derive(Debug, Clone, Deserialize)]
pub struct DiffInput {
    pub root: String,
    pub path: String,
    #[serde(default)]
    pub hash: Option<String>,
    #[serde(rename = "originalPath", default)]
    pub original_path: Option<String>,
    #[serde(default)]
    pub repository: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct Branch {
    pub name: Option<String>,
    pub head: Option<String>,
    pub upstream: Option<String>,
    pub ahead: u64,
    pub behind: u64,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct GitFile {
    pub path: String,
    #[serde(rename = "relativePath")]
    pub relative_path: String,
    pub index: Option<Change>,
    pub worktree: Option<Change>,
    #[serde(rename = "originalPath")]
    pub original_path: Option<String>,
    pub directory: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct Status {
    pub state: State,
    pub root: String,
    pub repository: Option<String>,
    pub branch: Option<Branch>,
    pub files: Vec<GitFile>,
    pub truncated: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub repositories: Option<Vec<String>>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Commit {
    pub hash: String,
    #[serde(rename = "shortHash")]
    pub short_hash: String,
    pub subject: String,
    pub author: String,
    #[serde(rename = "authoredAt")]
    pub authored_at: u64,
    pub refs: Vec<String>,
    pub parents: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct Log {
    pub state: State,
    pub commits: Vec<Commit>,
    pub more: bool,
    #[serde(rename = "allBranches", skip_serializing_if = "Option::is_none")]
    pub all_branches: Option<bool>,
    /// Set when the asked-for fetch failed. The log is still the local log.
    #[serde(rename = "fetchError", skip_serializing_if = "Option::is_none")]
    pub fetch_error: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct CommitFile {
    pub path: String,
    #[serde(rename = "relativePath")]
    pub relative_path: String,
    pub change: Change,
    #[serde(rename = "originalPath")]
    pub original_path: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct CommitFiles {
    pub state: State,
    pub files: Vec<CommitFile>,
    pub truncated: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct Diff {
    pub state: State,
    pub path: String,
    pub original: Option<String>,
    pub modified: Option<String>,
    pub binary: bool,
    #[serde(rename = "tooLarge")]
    pub too_large: bool,
}

/// `Number.MAX_SAFE_INTEGER`, the largest `skip` the TS parser accepts.
const MAX_SAFE_INTEGER: u64 = (1 << 53) - 1;

/// `isPath` of packages/contracts/src/ipc-explorer.ts.
fn is_path(value: &str) -> bool {
    !value.is_empty() && !value.contains('\0') && value.encode_utf16().count() <= limits::INPUT_PATH
}

/// `isExplorerGitHash`: 4 to 64 lowercase hex digits, so a hash can never be read as a git option.
pub fn is_git_hash(value: &str) -> bool {
    (4..=64).contains(&value.len()) && value.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

fn invalid(message: &str) -> Error {
    Error::InvalidParams(message.to_owned())
}

/// `gitInputOf`: the repository first, then the root.
fn check_git_input(root: &str, repository: Option<&str>) -> Result<()> {
    if repository.is_some_and(|r| !is_path(r)) {
        return Err(invalid("Invalid explorer repository."));
    }
    if !is_path(root) {
        return Err(invalid("Invalid explorer root."));
    }
    Ok(())
}

impl StatusInput {
    /// `parseExplorerGitStatusInput`. The renderer can call the explorer channels directly, so Rust checks again.
    pub fn validate(&self) -> Result<()> {
        check_git_input(&self.root, self.repository.as_deref())
    }
}

impl LogInput {
    /// `parseExplorerGitLogInput`.
    pub fn validate(&self) -> Result<()> {
        if self.skip > MAX_SAFE_INTEGER || !(1..=limits::GIT_LOG_PAGE).contains(&self.limit) {
            return Err(invalid("Invalid explorer git log input."));
        }
        check_git_input(&self.root, self.repository.as_deref())
    }
}

impl CommitInput {
    /// `parseExplorerGitCommitInput`.
    pub fn validate(&self) -> Result<()> {
        if !is_git_hash(&self.hash) {
            return Err(invalid("Invalid explorer git commit input."));
        }
        check_git_input(&self.root, self.repository.as_deref())
    }
}

impl DiffInput {
    /// `parseExplorerGitDiffInput`.
    pub fn validate(&self) -> Result<()> {
        if self.hash.as_deref().is_some_and(|h| !is_git_hash(h)) || self.original_path.as_deref().is_some_and(|p| !is_path(p)) {
            return Err(invalid("Invalid explorer git diff input."));
        }
        check_git_input(&self.root, self.repository.as_deref())?;
        if !is_path(&self.path) {
            return Err(invalid("Invalid explorer path."));
        }
        Ok(())
    }
}

enum Failure {
    Unavailable(State, Vec<String>),
    TooLarge,
    TimedOut(String),
    Error(Error),
}

impl From<Error> for Failure {
    fn from(error: Error) -> Self {
        Failure::Error(error)
    }
}
impl From<std::io::Error> for Failure {
    fn from(error: std::io::Error) -> Self {
        Failure::Error(error.into())
    }
}

struct GitResult {
    stdout: Vec<u8>,
    stderr: String,
    code: i32,
}

struct Repository {
    root: PathBuf,
    folder: PathBuf,
    top: PathBuf,
    repositories: Vec<String>,
}

fn repository_list(repositories: Vec<String>) -> Option<Vec<String>> {
    (!repositories.is_empty()).then_some(repositories)
}

fn is_cloud_folder(path: &Path) -> bool {
    CLOUD_FOLDER.is_match(&s(path))
}

fn utf16_order(a: &str, b: &str) -> std::cmp::Ordering {
    a.encode_utf16().cmp(b.encode_utf16())
}

fn subfolders(folder: &Path) -> std::io::Result<Vec<PathBuf>> {
    let mut names: Vec<String> = Vec::new();
    for entry in std::fs::read_dir(folder)? {
        let entry = entry?;
        if !entry.file_type()?.is_dir() {
            continue;
        }
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.starts_with('.') || DISCOVERY_SKIPPED.contains(&name.as_str()) {
            continue;
        }
        names.push(name);
    }
    names.sort_by(|a, b| utf16_order(a, b));
    Ok(names.into_iter().map(|name| folder.join(name)).collect())
}

fn has_git_entry(folder: &Path) -> bool {
    std::fs::symlink_metadata(folder.join(".git")).is_ok()
}

async fn before_deadline<T: Send + 'static>(work: impl FnOnce() -> Option<T> + Send + 'static, deadline: Instant) -> Option<T> {
    let left = deadline.checked_duration_since(Instant::now()).filter(|d| !d.is_zero())?;
    match tokio::time::timeout(left, tokio::task::spawn_blocking(work)).await {
        Ok(Ok(value)) => value,
        _ => None,
    }
}

/// `findGitRepositories`: repositories in the subfolders of `root`, one level and then two levels deep, hidden
/// folders and `node_modules` skipped, within a time budget.
pub async fn find_git_repositories(root: &Path, budget: Duration) -> Vec<PathBuf> {
    let deadline = Instant::now() + budget;
    let mut found: Vec<PathBuf> = Vec::new();
    let mut level = vec![root.to_path_buf()];
    let mut depth = 1;
    while depth <= DISCOVERY_DEPTH && found.is_empty() && !level.is_empty() {
        let mut next: Vec<PathBuf> = Vec::new();
        for folder in &level {
            if next.len() >= DISCOVERY_FOLDERS {
                break;
            }
            let folder = folder.clone();
            let Some(children) = before_deadline(move || subfolders(&folder).ok(), deadline).await else { break };
            let room = DISCOVERY_FOLDERS - next.len();
            next.extend(children.into_iter().take(room));
        }
        let mut at = 0;
        while at < next.len() && found.len() < limits::GIT_REPOSITORIES {
            let batch: Vec<PathBuf> = next[at..next.len().min(at + DISCOVERY_BATCH)].to_vec();
            let checked = batch.clone();
            let Some(marked) = before_deadline(move || Some(checked.iter().map(|f| has_git_entry(f)).collect::<Vec<bool>>()), deadline).await else {
                break;
            };
            found.extend(batch.into_iter().zip(marked).filter(|(_, git)| *git).map(|(folder, _)| folder));
            at += DISCOVERY_BATCH;
        }
        level = next;
        depth += 1;
    }
    found.truncate(limits::GIT_REPOSITORIES);
    found
}

/// Repository tops whose refs did not load in time, and until when refs and all-branches logs stay off for them.
pub type SlowRefs = Arc<Mutex<HashMap<PathBuf, Instant>>>;

fn git_text(value: &str) -> String {
    if value.encode_utf16().count() > limits::GIT_TEXT {
        let mut kept: Vec<u16> = value.encode_utf16().take(limits::GIT_TEXT - 1).collect();
        kept.push(0x2026);
        String::from_utf16_lossy(&kept)
    } else {
        value.to_owned()
    }
}

fn change_from_code(code: char) -> Option<Change> {
    match code {
        'A' | 'C' => Some(Change::Added),
        'M' | 'T' => Some(Change::Modified),
        'D' => Some(Change::Deleted),
        'R' => Some(Change::Renamed),
        'U' => Some(Change::Conflicted),
        _ => None,
    }
}

fn join_slashed(top: &Path, relative: &str) -> String {
    let mut path = top.to_path_buf();
    for part in relative.split('/') {
        path.push(part);
    }
    s(&path)
}

/// `parts.slice(n).join(" ")`.
fn tail(parts: &[&str], from: usize) -> String {
    parts.get(from..).map(|p| p.join(" ")).unwrap_or_default()
}

pub fn parse_git_status(output: &str, top: &Path) -> (Branch, Vec<GitFile>) {
    let mut branch = Branch::default();
    let mut files = Vec::new();
    let records: Vec<&str> = output.split('\0').collect();
    let file_at = |relative: &str, index: Option<Change>, worktree: Option<Change>, original: Option<&str>| {
        let directory = relative.ends_with('/');
        let clean = if directory { &relative[..relative.len() - 1] } else { relative };
        GitFile {
            path: join_slashed(top, clean),
            relative_path: clean.to_owned(),
            index,
            worktree,
            original_path: original.map(|o| join_slashed(top, o)),
            directory,
        }
    };
    let mut at = 0;
    while at < records.len() {
        let record = records[at];
        if let Some(oid) = record.strip_prefix("# branch.oid ") {
            branch.head = if oid == "(initial)" { None } else { Some(oid.chars().take(12).collect()) };
        } else if let Some(name) = record.strip_prefix("# branch.head ") {
            branch.name = if name == "(detached)" { None } else { Some(git_text(name)) };
        } else if let Some(upstream) = record.strip_prefix("# branch.upstream ") {
            branch.upstream = Some(git_text(upstream));
        } else if let Some(ab) = record.strip_prefix("# branch.ab ") {
            let parsed = ab.strip_prefix('+').and_then(|rest| rest.split_once(" -")).and_then(|(a, b)| Some((a.parse::<u64>().ok()?, b.parse::<u64>().ok()?)));
            let (ahead, behind) = parsed.unwrap_or((0, 0));
            branch.ahead = ahead;
            branch.behind = behind;
        } else if record.starts_with("1 ") {
            let parts: Vec<&str> = record.split(' ').collect();
            let path = tail(&parts, 8);
            let state: Vec<char> = parts.get(1).copied().unwrap_or("..").chars().collect();
            files.push(file_at(&path, state.first().and_then(|c| change_from_code(*c)), state.get(1).and_then(|c| change_from_code(*c)), None));
        } else if record.starts_with("2 ") {
            let parts: Vec<&str> = record.split(' ').collect();
            let path = tail(&parts, 9);
            let state: Vec<char> = parts.get(1).copied().unwrap_or("..").chars().collect();
            let original = records.get(at + 1).copied().unwrap_or("");
            at += 1;
            files.push(file_at(&path, state.first().and_then(|c| change_from_code(*c)), state.get(1).and_then(|c| change_from_code(*c)), Some(original)));
        } else if record.starts_with("u ") {
            let parts: Vec<&str> = record.split(' ').collect();
            files.push(file_at(&tail(&parts, 10), Some(Change::Conflicted), Some(Change::Conflicted), None));
        } else if let Some(path) = record.strip_prefix("? ") {
            files.push(file_at(path, None, Some(Change::Untracked), None));
        } else if let Some(path) = record.strip_prefix("! ") {
            files.push(file_at(path, None, Some(Change::Ignored), None));
        }
        at += 1;
    }
    (branch, files)
}

pub fn parse_git_log(output: &str) -> Vec<Commit> {
    let mut commits = Vec::new();
    for record in output.split('\0') {
        let record = record.trim_start_matches('\n');
        let fields: Vec<&str> = record.split(FIELD).collect();
        let (Some(hash), Some(short), Some(seconds), Some(refs), Some(parents)) = (fields.first(), fields.get(1), fields.get(3), fields.get(4), fields.get(5)) else {
            continue;
        };
        if hash.is_empty() || short.is_empty() {
            continue;
        }
        let author = fields.get(2).copied().unwrap_or("");
        let subject = fields.get(6..).map(|f| f.join(&FIELD.to_string())).unwrap_or_default();
        commits.push(Commit {
            hash: (*hash).to_owned(),
            short_hash: (*short).to_owned(),
            subject: git_text(&subject),
            author: git_text(author),
            authored_at: seconds.parse::<f64>().map(|n| (n * 1_000.0) as u64).unwrap_or(0),
            refs: parse_refs(refs),
            parents: parents.split(' ').filter(|p| !p.is_empty()).take(limits::GIT_PARENTS).map(str::to_owned).collect(),
        });
    }
    commits
}

pub fn parse_git_name_status(output: &str, top: &Path) -> Vec<CommitFile> {
    let mut files = Vec::new();
    let records: Vec<&str> = output.split('\0').collect();
    let mut at = 0;
    while at < records.len() {
        let code = records[at];
        if code.is_empty() {
            at += 1;
            continue;
        }
        let kind = code.chars().next().unwrap_or(' ');
        if kind == 'R' || kind == 'C' {
            let original = records.get(at + 1).copied().unwrap_or("");
            let path = records.get(at + 2).copied().unwrap_or("");
            at += 3;
            if path.is_empty() {
                continue;
            }
            files.push(CommitFile {
                path: join_slashed(top, path),
                relative_path: path.to_owned(),
                change: if kind == 'R' { Change::Renamed } else { Change::Added },
                original_path: if kind == 'R' { Some(join_slashed(top, original)) } else { None },
            });
            continue;
        }
        let path = records.get(at + 1).copied().unwrap_or("");
        at += 2;
        if path.is_empty() {
            continue;
        }
        files.push(CommitFile {
            path: join_slashed(top, path),
            relative_path: path.to_owned(),
            change: change_from_code(kind).unwrap_or(Change::Modified),
            original_path: None,
        });
    }
    files
}

pub fn parse_git_refs(output: &str) -> HashMap<String, Vec<String>> {
    let mut refs = HashMap::new();
    for record in output.split('\0') {
        let record = record.trim_start_matches('\n');
        let mut fields = record.split(FIELD);
        let (Some(hash), Some(text)) = (fields.next(), fields.next()) else { continue };
        if !hash.is_empty() && !text.is_empty() {
            refs.insert(hash.to_owned(), parse_refs(text));
        }
    }
    refs
}

fn parse_refs(text: &str) -> Vec<String> {
    text.split(", ").map(|r| git_text(r.trim())).filter(|r| !r.is_empty()).take(limits::GIT_REFS).collect()
}

#[derive(Clone)]
pub struct Git {
    pub command: String,
    /// Replaces PATH for the git process (TS `gitSearchPath`).
    pub search_path: Option<String>,
    slow_refs: SlowRefs,
}

enum Blob {
    Missing,
    TooLarge,
    Bytes(Vec<u8>),
}

enum Pipe {
    Over,
    Io(std::io::Error),
}

async fn capped(pipe: impl tokio::io::AsyncRead + Unpin, max: usize) -> std::result::Result<Vec<u8>, Pipe> {
    let mut bytes = Vec::new();
    pipe.take(max as u64 + 1).read_to_end(&mut bytes).await.map_err(Pipe::Io)?;
    if bytes.len() > max { Err(Pipe::Over) } else { Ok(bytes) }
}

fn arguments(args: &[&str]) -> Vec<String> {
    args.iter().map(|a| (*a).to_owned()).collect()
}

/// `terminate` of a timed-out git: SIGTERM now, SIGKILL after the grace time when it has not ended.
fn stop_in_background(mut child: Child) {
    #[cfg(unix)]
    if let Some(pid) = child.id().and_then(|id| i32::try_from(id).ok()) {
        let _ = nix::sys::signal::kill(nix::unistd::Pid::from_raw(pid), nix::sys::signal::Signal::SIGTERM);
        tokio::spawn(async move {
            if tokio::time::timeout(GIT_KILL_GRACE, child.wait()).await.is_err() {
                let _ = child.start_kill();
                let _ = child.wait().await;
            }
        });
        return;
    }
    let _ = child.start_kill();
    tokio::spawn(async move {
        let _ = child.wait().await;
    });
}

impl Git {
    pub fn new(command: impl Into<String>, search_path: Option<String>, slow_refs: SlowRefs) -> Self {
        Self { command: command.into(), search_path, slow_refs }
    }

    fn timed_out(cwd: &Path) -> Failure {
        Failure::TimedOut(if is_cloud_folder(cwd) { text::GIT_CLOUD_TIMEOUT } else { text::GIT_TIMEOUT }.to_owned())
    }

    async fn run(&self, cwd: &Path, args: &[String], max: usize, timeout: Option<Duration>) -> std::result::Result<GitResult, Failure> {
        self.run_for(cwd, args, max, timeout.map_or(GIT_TIMEOUT, |t| t.min(GIT_TIMEOUT))).await
    }

    async fn run_for(&self, cwd: &Path, args: &[String], max: usize, limit: Duration) -> std::result::Result<GitResult, Failure> {
        let started = Instant::now();
        let mut command = Command::new(&self.command);
        command
            .arg("--no-optional-locks")
            .args(GIT_SETTINGS)
            .args(args)
            .current_dir(cwd)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .env("GIT_OPTIONAL_LOCKS", "0")
            .env("GIT_TERMINAL_PROMPT", "0")
            .env("GIT_ASKPASS", "")
            .env("SSH_ASKPASS", "")
            .env("GCM_INTERACTIVE", "never")
            .env("LC_ALL", "C");
        if let Some(path) = &self.search_path {
            command.env("PATH", path);
        }
        #[cfg(windows)]
        command.creation_flags(0x0800_0000);
        let mut child = match command.spawn() {
            Ok(child) => child,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Err(Failure::Unavailable(State::GitMissing, vec![])),
            Err(error) => return Err(error.into()),
        };
        let stdout = child.stdout.take().expect("piped");
        let stderr = child.stderr.take().expect("piped");
        // Like `execFile` with `maxBuffer`: either stream over the cap stops the process at once.
        let read = async { tokio::try_join!(capped(stdout, max), capped(stderr, max)) };
        let (out, err) = match tokio::time::timeout(limit, read).await {
            Ok(Ok(outputs)) => outputs,
            Ok(Err(Pipe::Over)) => {
                stop_in_background(child);
                return Err(Failure::TooLarge);
            }
            Ok(Err(Pipe::Io(error))) => {
                stop_in_background(child);
                return Err(error.into());
            }
            Err(_) => {
                stop_in_background(child);
                return Err(Self::timed_out(cwd));
            }
        };
        let left = limit.saturating_sub(started.elapsed());
        let status = match tokio::time::timeout(left, child.wait()).await {
            Ok(status) => status?,
            Err(_) => {
                stop_in_background(child);
                return Err(Self::timed_out(cwd));
            }
        };
        let stderr = String::from_utf8_lossy(&err).into_owned();
        match status.code() {
            Some(code) => Ok(GitResult { stdout: out, stderr, code }),
            // Ended by a signal: `execFile` fails with the command line and the error output.
            None => {
                let mut line = vec![self.command.clone(), "--no-optional-locks".to_owned()];
                line.extend(GIT_SETTINGS.iter().map(|a| (*a).to_owned()));
                line.extend(args.iter().cloned());
                Err(Failure::Error(Error::Other(format!("Command failed: {}\n{stderr}", line.join(" ")))))
            }
        }
    }

    fn failure(result: &GitResult) -> Failure {
        if result.stderr.to_lowercase().contains("not a git repository") {
            return Failure::Unavailable(State::NotRepository, vec![]);
        }
        let line = result.stderr.lines().find(|l| !l.trim().is_empty()).unwrap_or("");
        let detail = git_text(line.strip_prefix("fatal: ").unwrap_or(line));
        Failure::Error(Error::Other(format!("Git reported an error: {detail}")))
    }

    async fn output(&self, cwd: &Path, args: &[&str]) -> std::result::Result<String, Failure> {
        let result = self.run(cwd, &arguments(args), GIT_OUTPUT_BYTES, None).await?;
        if result.code != 0 {
            return Err(Self::failure(&result));
        }
        Ok(String::from_utf8_lossy(&result.stdout).into_owned())
    }

    async fn top_level(&self, folder: &Path) -> std::result::Result<Option<PathBuf>, Failure> {
        let result = self.run(folder, &arguments(&["rev-parse", "--show-toplevel"]), GIT_OUTPUT_BYTES, Some(GIT_PROBE_TIMEOUT)).await?;
        if result.code != 0 {
            return match Self::failure(&result) {
                Failure::Unavailable(..) => Ok(None),
                other => Err(other),
            };
        }
        let out = String::from_utf8_lossy(&result.stdout).into_owned();
        let top = out.strip_suffix('\n').map(|t| t.strip_suffix('\r').unwrap_or(t)).unwrap_or(&out);
        Ok((!top.is_empty()).then(|| normalize(Path::new(top))))
    }

    fn chosen_folder(roots: &[Root], root: &Path, wanted: &str) -> std::result::Result<PathBuf, Failure> {
        let resolved = resolve_inside(roots, wanted)?;
        if !is_inside(root, &resolved.real) || same_path(root, &resolved.real) {
            return Err(Error::outside().into());
        }
        Ok(resolved.real)
    }

    async fn repository(&self, roots: &[Root], root_input: &str, wanted: Option<&str>, discover: bool) -> std::result::Result<Repository, Failure> {
        let resolved = resolve_inside(roots, root_input)?;
        let real = resolved.real;
        if !roots.iter().any(|r| Path::new(&r.path) == real) {
            return Err(Error::outside().into());
        }
        if let Some(top) = self.top_level(&real).await? {
            return Ok(Repository { root: real.clone(), folder: real, top, repositories: vec![] });
        }
        let repositories: Vec<String> = if discover { find_git_repositories(&real, DISCOVERY_BUDGET).await.iter().map(|p| s(p)).collect() } else { vec![] };
        let folder = if discover {
            repositories.iter().find(|candidate| Some(candidate.as_str()) == wanted).or(repositories.first()).map(PathBuf::from)
        } else {
            match wanted {
                None => None,
                Some(wanted) => Some(Self::chosen_folder(roots, &real, wanted)?),
            }
        };
        let top = match &folder {
            Some(folder) => self.top_level(folder).await?,
            None => None,
        };
        match (folder, top) {
            (Some(folder), Some(top)) if same_path(&top, &folder) => Ok(Repository { root: real, folder, top, repositories }),
            _ => Err(Failure::Unavailable(State::NotRepository, repositories)),
        }
    }

    async fn blob(&self, repo: &Repository, revision: &str, path: &Path) -> std::result::Result<Blob, Failure> {
        // `relative(top, path)`: the callers checked that `path` is inside `top`, so its first components are `top`.
        let slashed: Vec<String> =
            path.components().skip(repo.top.components().count()).map(|c| c.as_os_str().to_string_lossy().into_owned()).collect();
        let object = format!("{revision}:{}", slashed.join("/"));
        match self.run(&repo.top, &["cat-file".into(), "blob".into(), object], limits::GIT_DIFF_BYTES, None).await {
            Ok(result) if result.code == 0 => Ok(Blob::Bytes(result.stdout)),
            Ok(_) => Ok(Blob::Missing),
            Err(Failure::TooLarge) => Ok(Blob::TooLarge),
            Err(other) => Err(other),
        }
    }

    async fn working_file(path: &Path) -> std::result::Result<Blob, Failure> {
        match tokio::fs::metadata(path).await {
            Ok(meta) if !meta.is_file() => Ok(Blob::Missing),
            Ok(meta) if meta.len() > limits::GIT_DIFF_BYTES as u64 => Ok(Blob::TooLarge),
            Ok(_) => Ok(Blob::Bytes(tokio::fs::read(path).await?)),
            Err(error) if crate::error::is_missing_io(&error) => Ok(Blob::Missing),
            Err(error) => Err(error.into()),
        }
    }

    async fn parents(&self, repo: &Repository, hash: &str) -> std::result::Result<Vec<String>, Failure> {
        let line = self.output(&repo.top, &["rev-list", "--parents", "-n", "1", hash, "--"]).await?;
        Ok(line.trim().split(' ').skip(1).map(str::to_owned).collect())
    }

    fn refs_paused(&self, top: &Path) -> bool {
        self.slow_refs.lock().unwrap().get(top).is_some_and(|until| *until > Instant::now())
    }

    fn pause_refs(&self, top: &Path) {
        self.slow_refs.lock().unwrap().insert(top.to_path_buf(), Instant::now() + SLOW_REFS_PAUSE);
    }

    async fn commit_refs(&self, repo: &Repository, range: &[String]) -> HashMap<String, Vec<String>> {
        if self.refs_paused(&repo.top) {
            return HashMap::new();
        }
        let mut args = arguments(&["log", "-z", "--no-show-signature", "--no-color"]);
        args.push(format!("--pretty=tformat:%H{FIELD}%D"));
        args.extend(range.iter().cloned());
        match self.run(&repo.folder, &args, GIT_OUTPUT_BYTES, Some(GIT_REFS_TIMEOUT)).await {
            Ok(result) => {
                self.slow_refs.lock().unwrap().remove(&repo.top);
                if result.code == 0 { parse_git_refs(&String::from_utf8_lossy(&result.stdout)) } else { HashMap::new() }
            }
            Err(Failure::TimedOut(_)) => {
                self.pause_refs(&repo.top);
                HashMap::new()
            }
            Err(_) => HashMap::new(),
        }
    }

    fn log_range(repo: &Repository, input: &LogInput, all_branches: bool) -> Vec<String> {
        let mut range = vec!["--date-order".to_owned(), "--parents".to_owned(), format!("--skip={}", input.skip), format!("--max-count={}", input.limit + 1)];
        if all_branches {
            range.extend(arguments(&ALL_BRANCHES));
        }
        if input.folder_only == Some(true) && !same_path(&repo.folder, &repo.top) {
            range.extend(arguments(&["--", "."]));
        }
        range
    }

    async fn read_log(&self, repo: &Repository, range: &[String], timeout: Option<Duration>) -> std::result::Result<GitResult, Failure> {
        let mut args = arguments(&["log", "-z", "--no-show-signature", "--no-color", "--no-decorate"]);
        args.push(format!("--pretty=tformat:%H{FIELD}%h{FIELD}%an{FIELD}%at{FIELD}{FIELD}%P{FIELD}%s"));
        args.extend(range.iter().cloned());
        // For a member with a share of a part of the repository: only what touched this folder, as the status, the files of a
        // commit and the diff do. The owner and the members with all chats see the whole history.
        self.run(&repo.folder, &args, GIT_OUTPUT_BYTES, timeout).await
    }

    async fn all_branches_log(&self, repo: &Repository, input: &LogInput) -> std::result::Result<Option<GitResult>, Failure> {
        if input.all_branches != Some(true) || self.refs_paused(&repo.top) {
            return Ok(None);
        }
        match self.read_log(repo, &Self::log_range(repo, input, true), Some(GIT_REFS_TIMEOUT)).await {
            Ok(result) => Ok((result.code == 0).then_some(result)),
            Err(Failure::TimedOut(_)) => {
                self.pause_refs(&repo.top);
                Ok(None)
            }
            Err(other) => Err(other),
        }
    }

    pub async fn status(&self, roots: &[Root], input: &StatusInput) -> Result<Status> {
        input.validate()?;
        let attempt = async {
            let repo = self.repository(roots, &input.root, input.repository.as_deref(), true).await?;
            let ignored = if input.ignored { "--ignored=matching" } else { "--ignored=no" };
            let text = self
                .output(&repo.folder, &["status", "--porcelain=v2", "-z", "--branch", "--untracked-files=normal", ignored, "--", "."])
                .await?;
            let (branch, parsed) = parse_git_status(&text, &repo.top);
            let files: Vec<GitFile> = parsed.into_iter().filter(|f| is_inside(&repo.folder, Path::new(&f.path))).collect();
            let truncated = files.len() > limits::GIT_FILES;
            Ok::<_, Failure>(Status {
                state: State::Ready,
                root: s(&repo.root),
                repository: Some(s(&repo.top)),
                branch: Some(branch),
                files: files.into_iter().take(limits::GIT_FILES).collect(),
                truncated,
                repositories: repository_list(repo.repositories),
            })
        };
        guarded(attempt, |state, repositories| Status {
            state,
            root: input.root.clone(),
            repository: None,
            branch: None,
            files: vec![],
            truncated: false,
            repositories: repository_list(repositories),
        })
        .await
    }

    /// `git fetch --all --prune` with no prompts. It only moves remote-tracking refs; it never merges.
    async fn fetch(&self, repo: &Repository) -> Option<String> {
        const FAILED: &str = "Git could not fetch from the remote.";
        let args = arguments(&["fetch", "--all", "--prune", "--quiet"]);
        let message: String = match self.run(&repo.top, &args, GIT_OUTPUT_BYTES, Some(GIT_TIMEOUT)).await {
            Ok(result) if result.code == 0 => return None,
            Ok(result) => match Self::failure(&result) {
                Failure::Error(Error::Other(message)) => message,
                _ => FAILED.to_owned(),
            },
            Err(Failure::TimedOut(message) | Failure::Error(Error::Other(message))) => message,
            Err(_) => FAILED.to_owned(),
        };
        Some(git_text(&message))
    }

    pub async fn log(&self, roots: &[Root], input: &LogInput) -> Result<Log> {
        input.validate()?;
        let attempt = async {
            let repo = self.repository(roots, &input.root, input.repository.as_deref(), false).await?;
            let fetch_error = if input.fetch == Some(true) { self.fetch(&repo).await } else { None };
            let wide = self.all_branches_log(&repo, input).await?;
            let all_branches = wide.is_some();
            let range = Self::log_range(&repo, input, all_branches);
            let (result, refs) = match wide {
                Some(result) => (Ok(result), self.commit_refs(&repo, &range).await),
                None => tokio::join!(self.read_log(&repo, &range, None), self.commit_refs(&repo, &range)),
            };
            let result = result?;
            if result.code != 0 {
                if EMPTY_HISTORY.is_match(&result.stderr) {
                    return Ok(Log { state: State::Ready, commits: vec![], more: false, all_branches: Some(all_branches), fetch_error });
                }
                return Err(Self::failure(&result));
            }
            let mut commits: Vec<Commit> = parse_git_log(&String::from_utf8_lossy(&result.stdout))
                .into_iter()
                .map(|mut commit| {
                    commit.refs = refs.get(&commit.hash).cloned().unwrap_or_default();
                    commit
                })
                .collect();
            let more = commits.len() as u64 > input.limit;
            commits.truncate(input.limit as usize);
            Ok::<_, Failure>(Log { state: State::Ready, commits, more, all_branches: Some(all_branches), fetch_error })
        };
        guarded(attempt, |state, _| Log { state, commits: vec![], more: false, all_branches: None, fetch_error: None }).await
    }

    pub async fn commit_files(&self, roots: &[Root], input: &CommitInput) -> Result<CommitFiles> {
        input.validate()?;
        let attempt = async {
            let repo = self.repository(roots, &input.root, input.repository.as_deref(), false).await?;
            let first = self.parents(&repo, &input.hash).await?.into_iter().next();
            let compared: Vec<String> = match first {
                None => vec!["--root".into(), input.hash.clone()],
                Some(first) => vec![first, input.hash.clone()],
            };
            let mut args: Vec<&str> = vec!["diff-tree", "--no-commit-id", "--name-status", "-r", "-M", "-z"];
            args.extend(compared.iter().map(String::as_str));
            args.extend(["--", "."]);
            let text = self.output(&repo.folder, &args).await?;
            let files: Vec<CommitFile> = parse_git_name_status(&text, &repo.top).into_iter().filter(|f| is_inside(&repo.folder, Path::new(&f.path))).collect();
            let truncated = files.len() > limits::GIT_COMMIT_FILES;
            Ok::<_, Failure>(CommitFiles { state: State::Ready, files: files.into_iter().take(limits::GIT_COMMIT_FILES).collect(), truncated })
        };
        guarded(attempt, |state, _| CommitFiles { state, files: vec![], truncated: false }).await
    }

    pub async fn diff(&self, roots: &[Root], input: &DiffInput) -> Result<Diff> {
        input.validate()?;
        let attempt = async {
            let repo = self.repository(roots, &input.root, input.repository.as_deref(), false).await?;
            let path = resolve_nearest(roots, &input.path)?;
            let original = match &input.original_path {
                None => path.clone(),
                Some(original) => resolve_nearest(roots, original)?,
            };
            if !is_inside(&repo.top, &path) || !is_inside(&repo.top, &original) {
                return Err(Error::outside().into());
            }
            let first = match &input.hash {
                None => None,
                Some(hash) => self.parents(&repo, hash).await?.into_iter().next(),
            };
            let before = async {
                match (&input.hash, &first) {
                    (None, _) => self.blob(&repo, "HEAD", &original).await,
                    (Some(_), None) => Ok(Blob::Missing),
                    (Some(_), Some(first)) => self.blob(&repo, first, &original).await,
                }
            };
            let after = async {
                match &input.hash {
                    None => Self::working_file(&path).await,
                    Some(hash) => self.blob(&repo, hash, &path).await,
                }
            };
            let (before, after) = tokio::join!(before, after);
            let (before, after) = (before?, after?);
            let too_large = matches!(before, Blob::TooLarge) || matches!(after, Blob::TooLarge);
            enum Side {
                None,
                Binary,
                Text(String),
            }
            let side = |blob: &Blob| match blob {
                Blob::Missing | Blob::TooLarge => Side::None,
                Blob::Bytes(bytes) => {
                    if bytes.iter().take(BINARY_SNIFF_BYTES).any(|&b| b == 0) {
                        Side::Binary
                    } else {
                        decode_text(bytes, false).map_or(Side::Binary, |d| Side::Text(d.content))
                    }
                }
            };
            let (a, b) = (side(&before), side(&after));
            let binary = matches!(a, Side::Binary) || matches!(b, Side::Binary);
            let shown = |side: Side| match side {
                Side::Text(text) if !binary && !too_large => Some(text),
                _ => None,
            };
            Ok::<_, Failure>(Diff { state: State::Ready, path: input.path.clone(), original: shown(a), modified: shown(b), binary, too_large })
        };
        guarded(attempt, |state, _| Diff { state, path: input.path.clone(), original: None, modified: None, binary: false, too_large: false }).await
    }
}

async fn guarded<T>(attempt: impl std::future::Future<Output = std::result::Result<T, Failure>>, unavailable: impl FnOnce(State, Vec<String>) -> T) -> Result<T> {
    match attempt.await {
        Ok(value) => Ok(value),
        Err(Failure::Unavailable(state, repositories)) => Ok(unavailable(state, repositories)),
        Err(Failure::TooLarge) => Err(Error::Other("Git output was too large.".into())),
        Err(Failure::TimedOut(message)) => Err(Error::Other(message)),
        Err(Failure::Error(error)) => Err(error),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg_attr(windows, ignore = "the recording has POSIX paths")]
    #[test]
    fn parses_status() {
        let out = "# branch.oid 0123456789abcdef0123\0# branch.head main\0# branch.upstream origin/main\0# branch.ab +2 -1\0\
1 .M N... 100644 100644 100644 a b src/a b.ts\0\
2 R. N... 100644 100644 100644 a b R100 new.ts\0old.ts\0\
? dir/\0! junk.log\0u UU N... 1 1 1 1 a b c conflict.ts\0";
        let (branch, files) = parse_git_status(out, Path::new("/repo"));
        assert_eq!(branch.name.as_deref(), Some("main"));
        assert_eq!((branch.ahead, branch.behind), (2, 1));
        assert_eq!(branch.head.as_deref(), Some("0123456789ab"));
        assert_eq!(files.len(), 5);
        assert_eq!(files[0].relative_path, "src/a b.ts");
        assert_eq!((files[0].index, files[0].worktree), (None, Some(Change::Modified)));
        assert_eq!(files[1].original_path.as_deref(), Some("/repo/old.ts"));
        assert!(files[2].directory && files[2].relative_path == "dir");
        assert_eq!(files[3].worktree, Some(Change::Ignored));
        assert_eq!(files[4].index, Some(Change::Conflicted));
    }

    #[cfg_attr(windows, ignore = "the recording has POSIX paths")]
    #[test]
    fn parses_log_and_name_status() {
        let f = FIELD;
        let out = format!("h1{f}h{f}Ann{f}100{f}HEAD -> main, tag: v1{f}p1 p2{f}Fix: a{f}b\0\nh2{f}i{f}Bob{f}200{f}{f}{f}Two\0");
        let commits = parse_git_log(&out);
        assert_eq!(commits.len(), 2);
        assert_eq!(commits[0].authored_at, 100_000);
        assert_eq!(commits[0].refs, vec!["HEAD -> main", "tag: v1"]);
        assert_eq!(commits[0].parents, vec!["p1", "p2"]);
        assert_eq!(commits[0].subject, format!("Fix: a{f}b"));
        let files = parse_git_name_status("M\0a.ts\0R090\0old.ts\0new.ts\0D\0gone.ts\0", Path::new("/r"));
        assert_eq!(files.len(), 3);
        assert_eq!(files[1].change, Change::Renamed);
        assert_eq!(files[1].original_path.as_deref(), Some("/r/old.ts"));
        assert_eq!(files[2].change, Change::Deleted);
    }

    #[test]
    fn parses_refs_by_hash() {
        let f = FIELD;
        let refs = parse_git_refs(&format!("h1{f}HEAD -> main, tag: v1\0\nh2{f}\0\nh3{f}origin/side\0"));
        assert_eq!(refs.get("h1"), Some(&vec!["HEAD -> main".to_owned(), "tag: v1".to_owned()]));
        assert!(!refs.contains_key("h2"), "a commit without refs is left out, like the TS map");
        assert_eq!(refs.get("h3"), Some(&vec!["origin/side".to_owned()]));
    }

    #[test]
    fn checks_inputs_like_the_ts_parsers() {
        assert!(is_git_hash("abc1") && is_git_hash(&"f".repeat(64)));
        for bad in ["abc", "ABCD", "--output=x", "abcg", &"a".repeat(65)] {
            assert!(!is_git_hash(bad), "{bad}");
        }
        let log = |skip, limit| LogInput { root: "/r".into(), skip, limit, all_branches: None, repository: None, fetch: None, folder_only: None };
        assert!(log(0, 1).validate().is_ok() && log(MAX_SAFE_INTEGER, 200).validate().is_ok());
        for (skip, limit) in [(0, 0), (0, 201), (MAX_SAFE_INTEGER + 1, 1), (0, u64::MAX)] {
            assert!(matches!(log(skip, limit).validate(), Err(Error::InvalidParams(_))), "{skip} {limit}");
        }
        let commit = |hash: &str| CommitInput { root: "/r".into(), hash: hash.into(), repository: None };
        assert!(commit("0123abcd").validate().is_ok());
        assert!(matches!(commit("--all").validate(), Err(Error::InvalidParams(_))));
        let diff = |hash: Option<&str>, original: Option<&str>, path: &str| DiffInput {
            root: "/r".into(),
            path: path.into(),
            hash: hash.map(str::to_owned),
            original_path: original.map(str::to_owned),
            repository: None,
        };
        assert!(diff(None, None, "/r/a").validate().is_ok());
        assert!(diff(Some("-p"), None, "/r/a").validate().is_err());
        assert!(diff(None, Some(""), "/r/a").validate().is_err());
        assert!(diff(None, None, "/r/\0").validate().is_err());
        let status = |root: &str, repository: Option<&str>| StatusInput { root: root.into(), ignored: false, repository: repository.map(str::to_owned) };
        assert!(status("/r", Some("/r/lib")).validate().is_ok());
        assert!(status("", None).validate().is_err());
        assert!(status("/r", Some(&"x".repeat(limits::INPUT_PATH + 1))).validate().is_err());
    }

    #[test]
    fn recognises_cloud_folders() {
        assert!(is_cloud_folder(Path::new("/Users/a/Library/CloudStorage/Box/x")));
        assert!(is_cloud_folder(Path::new("/Users/a/Library/Mobile Documents/com~apple~CloudDocs/x")));
        assert!(!is_cloud_folder(Path::new("/Users/a/Documents/x")));
    }

    /// A stand-in for git: a shell script that runs `body` with the git arguments in `$*`.
    #[cfg(unix)]
    fn fake_git(dir: &Path, body: &str) -> Git {
        use std::os::unix::fs::PermissionsExt;
        let path = dir.join("fake-git");
        std::fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        Git::new(s(&path), None, SlowRefs::default())
    }

    #[cfg(unix)]
    fn process_ended(pid: i32) -> bool {
        nix::sys::signal::kill(nix::unistd::Pid::from_raw(pid), None).is_err()
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn stops_a_slow_git_and_names_cloud_folders() {
        let dir = tempfile::tempdir().unwrap();
        let pid_file = dir.path().join("pid");
        let git = fake_git(dir.path(), &format!("echo $$ > '{}'\nexec sleep 30", s(&pid_file)));
        let started = Instant::now();
        let failure = git.run(dir.path(), &arguments(&["status"]), 1_000, Some(Duration::from_millis(300))).await;
        assert!(matches!(&failure, Err(Failure::TimedOut(text)) if text == text::GIT_TIMEOUT), "a plain folder gets the plain text");
        assert!(started.elapsed() < Duration::from_secs(5));
        let pid: i32 = std::fs::read_to_string(&pid_file).unwrap().trim().parse().unwrap();
        let deadline = Instant::now() + GIT_KILL_GRACE + Duration::from_secs(3);
        while !process_ended(pid) && Instant::now() < deadline {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        assert!(process_ended(pid), "the timed-out git was stopped");

        let cloud = dir.path().join("Library/CloudStorage/Drive/project");
        std::fs::create_dir_all(&cloud).unwrap();
        let failure = git.run(&cloud, &arguments(&["status"]), 1_000, Some(Duration::from_millis(200))).await;
        assert!(matches!(&failure, Err(Failure::TimedOut(text)) if text == text::GIT_CLOUD_TIMEOUT), "a cloud folder gets the cloud text");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn stops_at_the_output_cap_without_waiting_for_git() {
        let dir = tempfile::tempdir().unwrap();
        // Writes more than the cap and then keeps both streams open for a long time.
        let git = fake_git(dir.path(), "head -c 5000 /dev/zero\nsleep 30");
        let started = Instant::now();
        assert!(matches!(git.run(dir.path(), &arguments(&["log"]), 1_000, None).await, Err(Failure::TooLarge)));
        let git = fake_git(dir.path(), "head -c 5000 /dev/zero >&2\nsleep 30");
        assert!(matches!(git.run(dir.path(), &arguments(&["log"]), 1_000, None).await, Err(Failure::TooLarge)), "error output has the same cap");
        assert!(started.elapsed() < Duration::from_secs(5), "the cap does not wait for the time limit");

        let git = fake_git(dir.path(), "printf 'line\\n'\necho 'warning' >&2\nexit 3");
        let result = git.run(dir.path(), &arguments(&["log"]), 1_000, None).await.ok().unwrap();
        assert_eq!((result.stdout.as_slice(), result.stderr.as_str(), result.code), (&b"line\n"[..], "warning\n", 3));
        let git = fake_git(dir.path(), "printf '%s' \"$*\"");
        let result = git.run(dir.path(), &arguments(&["log", "-z"]), 1_000, None).await.ok().unwrap();
        assert_eq!(
            String::from_utf8(result.stdout).unwrap(),
            "--no-optional-locks -c core.fsmonitor=false -c core.quotepath=false -c core.trustctime=false -c core.checkStat=minimal log -z"
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn reports_a_missing_git_and_a_signal() {
        let dir = tempfile::tempdir().unwrap();
        let git = Git::new(s(&dir.path().join("no-such-git")), None, SlowRefs::default());
        assert!(matches!(git.run(dir.path(), &[], 1_000, None).await, Err(Failure::Unavailable(State::GitMissing, _))));
        let git = fake_git(dir.path(), "echo bye >&2\nkill -TERM $$");
        let Err(Failure::Error(Error::Other(message))) = git.run(dir.path(), &arguments(&["status"]), 1_000, None).await else {
            panic!("a git ended by a signal is an error")
        };
        assert!(message.starts_with("Command failed: ") && message.ends_with("status\nbye\n"), "{message}");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn pauses_refs_after_a_slow_read() {
        let dir = tempfile::tempdir().unwrap();
        let calls = dir.path().join("calls");
        let git = fake_git(dir.path(), &format!("echo \"$*\" >> '{}'\ncase \"$*\" in *%D*) exec sleep 30;; esac\nexit 0", s(&calls)));
        let repo = Repository { root: dir.path().into(), folder: dir.path().into(), top: dir.path().into(), repositories: vec![] };
        let started = Instant::now();
        assert!(git.commit_refs(&repo, &[]).await.is_empty());
        assert!(started.elapsed() >= GIT_REFS_TIMEOUT && started.elapsed() < GIT_REFS_TIMEOUT + Duration::from_secs(3));
        assert!(git.refs_paused(&repo.top));
        let started = Instant::now();
        assert!(git.commit_refs(&repo, &[]).await.is_empty());
        let input = LogInput { root: s(dir.path()), skip: 0, limit: 10, all_branches: Some(true), repository: None, fetch: None, folder_only: None };
        assert!(git.all_branches_log(&repo, &input).await.ok().unwrap().is_none(), "a paused repository reads one branch");
        assert!(started.elapsed() < Duration::from_secs(1), "paused refs do not run git");
        assert_eq!(std::fs::read_to_string(&calls).unwrap().lines().count(), 1);
        // Another repository is not paused, and a finished read ends the pause.
        let other = Repository { top: dir.path().join("other"), ..repo };
        assert!(!git.refs_paused(&other.top));
        git.slow_refs.lock().unwrap().insert(other.top.clone(), Instant::now() - Duration::from_secs(1));
        assert!(!git.refs_paused(&other.top), "the pause ends after its time");
    }

    #[tokio::test]
    async fn finds_repositories_one_then_two_levels_down() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        for folder in ["b/.git", "a/.git", ".hidden/.git", "node_modules/.git", "c/deep/.git"] {
            std::fs::create_dir_all(root.join(folder)).unwrap();
        }
        let found = find_git_repositories(root, Duration::from_secs(5)).await;
        assert_eq!(found, vec![root.join("a"), root.join("b")], "the second level is read only when the first has none");

        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        std::fs::create_dir_all(root.join("group/inner/.git")).unwrap();
        std::fs::create_dir_all(root.join("group/plain")).unwrap();
        std::fs::write(root.join("group/file.git"), "").unwrap();
        // A `.git` file (a worktree or submodule) counts like a folder.
        std::fs::create_dir_all(root.join("other/worktree")).unwrap();
        std::fs::write(root.join("other/worktree/.git"), "gitdir: /elsewhere\n").unwrap();
        let found = find_git_repositories(root, Duration::from_secs(5)).await;
        assert_eq!(found, vec![root.join("group/inner"), root.join("other/worktree")]);

        let dir = tempfile::tempdir().unwrap();
        for index in 0..25 {
            std::fs::create_dir_all(dir.path().join(format!("r{index:02}/.git"))).unwrap();
        }
        assert_eq!(find_git_repositories(dir.path(), Duration::from_secs(5)).await.len(), limits::GIT_REPOSITORIES);
        assert!(find_git_repositories(dir.path(), Duration::ZERO).await.is_empty(), "no time left finds nothing");
    }
}
