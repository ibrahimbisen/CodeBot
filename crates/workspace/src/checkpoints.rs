//! File checkpoints of an agent's project folder (`src/main/explorer/explorer-checkpoints.ts`).
//!
//! A checkpoint is a commit under `refs/codebot/checkpoints/<agent>/<id>`, made with a temporary index (a copy of the
//! real one), `git add -A`, `write-tree` and `commit-tree`: the branch, the index and the stash of the user do not
//! change. A restore first saves a `safety` checkpoint, then changes only the files that differ, inside the folder.
use crate::error::{Error, Result};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock, PoisonError};
use std::time::{SystemTime, UNIX_EPOCH};

/// `EXPLORER_CHECKPOINT_LIMIT`.
pub const LIMIT: usize = 200;
const REF_ROOT: &str = "refs/codebot/checkpoints";
const FIELD: char = '\u{1f}';
const RECORD: char = '\u{1e}';
const AUTHOR_NAME: &str = "CodeBot";
const AUTHOR_EMAIL: &str = "codebot@users.noreply.invalid";
const KINDS: [&str; 3] = ["turn-start", "turn-end", "safety"];

/// English texts of `error.explorer.checkpoint*`.
pub const CHECKPOINT_MISSING: &str = "This checkpoint does not exist anymore.";
pub const CHECKPOINT_NO_REPOSITORY: &str = "Checkpoints need a Git repository in the project folder.";

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Checkpoint {
    pub id: String,
    pub hash: String,
    pub kind: String,
    #[serde(rename = "createdAt")]
    pub created_at: u64,
    #[serde(rename = "turnId")]
    pub turn_id: Option<String>,
    #[serde(rename = "threadId")]
    pub thread_id: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct CheckpointList {
    pub state: &'static str,
    pub root: Option<String>,
    pub checkpoints: Vec<Checkpoint>,
}

#[derive(Debug, Clone, Serialize)]
pub struct RestoreResult {
    pub restored: Checkpoint,
    pub safety: Option<Checkpoint>,
    #[serde(rename = "changedFiles")]
    pub changed_files: usize,
}

/// `isExplorerCheckpointId`: `<13 digits>-<kind>-<suffix>`.
pub fn is_checkpoint_id(value: &str) -> bool {
    let Some((time, rest)) = value.split_at_checked(13) else { return false };
    let Some(rest) = rest.strip_prefix('-') else { return false };
    let Some((kind, suffix)) = rest.rsplit_once('-') else { return false };
    value.len() <= 64
        && time.bytes().all(|b| b.is_ascii_digit())
        && !kind.is_empty()
        && kind.len() <= 16
        && kind.bytes().all(|b| b.is_ascii_lowercase() || b == b'-')
        && !suffix.is_empty()
        && suffix.len() <= 16
        && suffix.bytes().all(|b| b.is_ascii_digit() || b.is_ascii_lowercase())
}

enum Unavailable {
    NotRepository,
    GitMissing,
}

impl Unavailable {
    fn state(&self) -> &'static str {
        match self {
            Unavailable::NotRepository => "not-repository",
            Unavailable::GitMissing => "git-missing",
        }
    }
}

enum Failure {
    Unavailable(Unavailable),
    Error(Error),
}

impl From<Error> for Failure {
    fn from(error: Error) -> Self {
        Failure::Error(error)
    }
}

type Outcome<T> = std::result::Result<T, Failure>;

struct Repository {
    top: PathBuf,
    pathspec: String,
    index: PathBuf,
    refs: String,
}

#[derive(Clone)]
pub struct Checkpoints {
    command: String,
    search_path: Option<String>,
}

fn locks() -> &'static Mutex<HashMap<PathBuf, Arc<Mutex<()>>>> {
    static LOCKS: OnceLock<Mutex<HashMap<PathBuf, Arc<Mutex<()>>>>> = OnceLock::new();
    LOCKS.get_or_init(Mutex::default)
}

fn repository_lock(top: &Path) -> Arc<Mutex<()>> {
    locks().lock().unwrap_or_else(PoisonError::into_inner).entry(top.to_path_buf()).or_default().clone()
}

fn now_ms() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0)
}

fn suffix() -> String {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let nanos = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.subsec_nanos()).unwrap_or(0);
    let mixed = (u64::from(nanos) ^ (u64::from(std::process::id()) << 20)) + NEXT.fetch_add(1, Ordering::Relaxed);
    format!("{:08x}", mixed & 0xffff_ffff)
}

fn ref_segment(agent_id: &str) -> String {
    agent_id.chars().map(|c| if c.is_ascii_alphanumeric() || c == '_' || c == '-' { c } else { '_' }).collect()
}

fn slashed(path: &Path) -> String {
    path.components().map(|c| c.as_os_str().to_string_lossy().into_owned()).collect::<Vec<_>>().join("/")
}

fn message(kind: &str, turn_id: Option<&str>, thread_id: Option<&str>) -> String {
    format!("CodeBot checkpoint\n\nkind: {kind}\nturn: {}\nthread: {}\n", turn_id.unwrap_or(""), thread_id.unwrap_or(""))
}

fn parse_checkpoint(record: &str, refs: &str) -> Option<Checkpoint> {
    let mut parts = record.split(FIELD);
    let ref_name = parts.next()?;
    let hash = parts.next()?.to_owned();
    let body = parts.next().unwrap_or("");
    let id = ref_name.strip_prefix(refs)?.to_owned();
    if !is_checkpoint_id(&id) {
        return None;
    }
    let mut fields = HashMap::new();
    for line in body.lines() {
        if let Some((key, value)) = line.split_once(": ") {
            fields.insert(key.to_owned(), value.trim().to_owned());
        }
    }
    let kind = fields.get("kind").filter(|kind| KINDS.contains(&kind.as_str()))?.clone();
    let field = |key: &str| fields.get(key).filter(|value| !value.is_empty()).cloned();
    Some(Checkpoint { created_at: id[..13].parse().ok()?, id, hash, kind, turn_id: field("turn"), thread_id: field("thread") })
}

fn inside(top: &Path, path: &Path) -> bool {
    path.starts_with(top) && path != top
}

impl Checkpoints {
    pub fn new(command: impl Into<String>, search_path: Option<String>) -> Self {
        Self { command: command.into(), search_path }
    }

    fn run(&self, cwd: &Path, args: &[&str], env: &[(&str, &str)], input: Option<&[u8]>) -> Outcome<(String, String, bool)> {
        let mut command = Command::new(&self.command);
        command
            .args(["--no-optional-locks", "--literal-pathspecs", "-c", "core.quotepath=false"])
            .args(args)
            .current_dir(cwd)
            .env("GIT_TERMINAL_PROMPT", "0")
            .env("GIT_ASKPASS", "")
            .env("SSH_ASKPASS", "")
            .env("GCM_INTERACTIVE", "never")
            .env("LC_ALL", "C")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        if let Some(path) = &self.search_path {
            command.env("PATH", path);
        }
        for (key, value) in env {
            command.env(key, value);
        }
        codebot_bridge::process::hide_console(&mut command);
        let mut child = match command.spawn() {
            Ok(child) => child,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return Err(Failure::Unavailable(Unavailable::GitMissing));
            }
            Err(error) => return Err(Failure::Error(Error::Io(error))),
        };
        if let (Some(mut stdin), Some(bytes)) = (child.stdin.take(), input) {
            let _ = stdin.write_all(bytes);
        }
        let output = child.wait_with_output().map_err(Error::Io)?;
        Ok((
            String::from_utf8_lossy(&output.stdout).into_owned(),
            String::from_utf8_lossy(&output.stderr).into_owned(),
            output.status.success(),
        ))
    }

    fn output(&self, cwd: &Path, args: &[&str], env: &[(&str, &str)], input: Option<&[u8]>) -> Outcome<String> {
        let (stdout, stderr, ok) = self.run(cwd, args, env, input)?;
        if ok {
            return Ok(stdout);
        }
        let line = stderr.lines().find(|line| !line.trim().is_empty()).unwrap_or("");
        let detail: String = line.trim_start_matches("fatal: ").chars().take(500).collect();
        Err(Failure::Error(Error::Other(format!("Git reported an error: {detail}"))))
    }

    fn repository(&self, folder: Option<&str>, agent_id: &str) -> Outcome<Repository> {
        let not_repository = || Failure::Unavailable(Unavailable::NotRepository);
        let folder = folder.ok_or_else(not_repository)?;
        let real = dunce::canonicalize(folder).map_err(|_| not_repository())?;
        let (stdout, _, ok) = self.run(&real, &["rev-parse", "--show-toplevel", "--git-path", "index"], &[], None)?;
        if !ok {
            return Err(not_repository());
        }
        let mut lines = stdout.lines();
        let (top, index) = match (lines.next(), lines.next()) {
            (Some(top), Some(index)) if !top.is_empty() && !index.is_empty() => (top, index),
            _ => return Err(not_repository()),
        };
        let top = dunce::canonicalize(top).unwrap_or_else(|_| PathBuf::from(top));
        let relative = real.strip_prefix(&top).map(slashed).unwrap_or_default();
        Ok(Repository {
            pathspec: if relative.is_empty() { ".".into() } else { relative },
            index: real.join(index),
            refs: format!("{REF_ROOT}/{}/", ref_segment(agent_id)),
            top,
        })
    }

    fn with_index<T>(&self, repo: &Repository, work: impl FnOnce(&str) -> Outcome<T>) -> Outcome<T> {
        // Beside the index of the repository: on the same disk the system clones the file. A copy to the temporary folder
        // writes the whole index again at each checkpoint of a project on another disk, hundreds of MB over a day.
        let index = repo.index.with_file_name(format!("codebot-checkpoint-{}{}.index", suffix(), suffix()));
        let _ = std::fs::copy(&repo.index, &index);
        let result = work(&index.to_string_lossy());
        let _ = std::fs::remove_file(&index);
        let _ = std::fs::remove_file(index.with_extension("index.lock"));
        result
    }

    fn read(&self, repo: &Repository) -> Outcome<Vec<Checkpoint>> {
        let text = self.output(
            &repo.top,
            &["for-each-ref", "--format=%(refname)%1f%(objectname)%1f%(contents:body)%1e", &repo.refs],
            &[],
            None,
        )?;
        let mut list: Vec<Checkpoint> =
            text.split(RECORD).filter_map(|record| parse_checkpoint(record.trim_start_matches('\n'), &repo.refs)).collect();
        list.sort_by(|a, b| b.created_at.cmp(&a.created_at).then_with(|| b.id.cmp(&a.id)));
        Ok(list)
    }

    fn prune(&self, repo: &Repository) -> Outcome<()> {
        let list = self.read(repo)?;
        if list.len() <= LIMIT {
            return Ok(());
        }
        let input: String = list[LIMIT..].iter().map(|c| format!("delete {}{}\n", repo.refs, c.id)).collect();
        self.output(&repo.top, &["update-ref", "--stdin"], &[], Some(input.as_bytes()))?;
        Ok(())
    }

    fn snapshot(&self, repo: &Repository, kind: &str, turn_id: Option<&str>, thread_id: Option<&str>) -> Outcome<Checkpoint> {
        let tree = self.with_index(repo, |index| {
            let env = [("GIT_INDEX_FILE", index)];
            self.output(&repo.top, &["add", "-A", "--ignore-errors", "--", &repo.pathspec], &env, None)?;
            Ok(self.output(&repo.top, &["write-tree"], &env, None)?.trim().to_owned())
        })?;
        let (head, _, has_head) = self.run(&repo.top, &["rev-parse", "--verify", "-q", "HEAD^{commit}"], &[], None)?;
        let head = head.trim().to_owned();
        let mut args = vec!["commit-tree", tree.as_str()];
        if has_head && !head.is_empty() {
            args.extend(["-p", head.as_str()]);
        }
        args.extend(["-F", "-"]);
        let env = [
            ("GIT_AUTHOR_NAME", AUTHOR_NAME),
            ("GIT_AUTHOR_EMAIL", AUTHOR_EMAIL),
            ("GIT_COMMITTER_NAME", AUTHOR_NAME),
            ("GIT_COMMITTER_EMAIL", AUTHOR_EMAIL),
        ];
        let body = message(kind, turn_id, thread_id);
        let hash = self.output(&repo.top, &args, &env, Some(body.as_bytes()))?.trim().to_owned();
        let created_at = now_ms();
        let id = format!("{created_at:013}-{kind}-{}", suffix());
        self.output(&repo.top, &["update-ref", &format!("{}{id}", repo.refs), &hash], &[], None)?;
        self.prune(repo)?;
        Ok(Checkpoint {
            id,
            hash,
            kind: kind.to_owned(),
            created_at,
            turn_id: turn_id.map(str::to_owned),
            thread_id: thread_id.map(str::to_owned),
        })
    }

    /// Saves a checkpoint of the agent's first folder. `Ok(None)`: the folder is not in a Git repository.
    pub fn capture(&self, folder: Option<&str>, agent_id: &str, kind: &str, turn_id: Option<&str>, thread_id: Option<&str>) -> Result<Option<Checkpoint>> {
        let repo = match self.repository(folder, agent_id) {
            Ok(repo) => repo,
            Err(Failure::Unavailable(_)) => return Ok(None),
            Err(Failure::Error(error)) => return Err(error),
        };
        let lock = repository_lock(&repo.top);
        let _held = lock.lock().unwrap_or_else(PoisonError::into_inner);
        match self.snapshot(&repo, kind, turn_id, thread_id) {
            Ok(checkpoint) => Ok(Some(checkpoint)),
            Err(Failure::Unavailable(_)) => Ok(None),
            Err(Failure::Error(error)) => Err(error),
        }
    }

    /// `explorer:checkpoints`.
    pub fn list(&self, folder: Option<&str>, agent_id: &str) -> Result<CheckpointList> {
        let attempt = self.repository(folder, agent_id).and_then(|repo| {
            let checkpoints = self.read(&repo)?;
            Ok(CheckpointList { state: "ready", root: Some(repo.top.to_string_lossy().into_owned()), checkpoints })
        });
        match attempt {
            Ok(list) => Ok(list),
            Err(Failure::Unavailable(reason)) => Ok(CheckpointList { state: reason.state(), root: None, checkpoints: Vec::new() }),
            Err(Failure::Error(error)) => Err(error),
        }
    }

    /// `explorer:checkpoint-restore`.
    pub fn restore(&self, folder: Option<&str>, agent_id: &str, id: &str) -> Result<RestoreResult> {
        let repo = match self.repository(folder, agent_id) {
            Ok(repo) => repo,
            Err(Failure::Unavailable(_)) => return Err(Error::Other(CHECKPOINT_NO_REPOSITORY.into())),
            Err(Failure::Error(error)) => return Err(error),
        };
        let lock = repository_lock(&repo.top);
        let _held = lock.lock().unwrap_or_else(PoisonError::into_inner);
        match self.restore_to(&repo, id) {
            Ok(result) => Ok(result),
            Err(Failure::Unavailable(_)) => Err(Error::Other(CHECKPOINT_NO_REPOSITORY.into())),
            Err(Failure::Error(error)) => Err(error),
        }
    }

    fn restore_to(&self, repo: &Repository, id: &str) -> Outcome<RestoreResult> {
        let target = self
            .read(repo)?
            .into_iter()
            .find(|checkpoint| checkpoint.id == id)
            .ok_or_else(|| Failure::Error(Error::Other(CHECKPOINT_MISSING.into())))?;
        let safety = self.snapshot(repo, "safety", None, None)?;
        let changes = self.output(
            &repo.top,
            &["diff-tree", "-r", "-z", "--no-renames", "--name-status", &target.hash, &safety.hash, "--", &repo.pathspec],
            &[],
            None,
        )?;
        let fields: Vec<&str> = changes.split('\0').filter(|field| !field.is_empty()).collect();
        let mut removed = Vec::new();
        let mut restored = Vec::new();
        for pair in fields.chunks_exact(2) {
            if pair[0].starts_with('A') {
                removed.push(pair[1]);
            } else {
                restored.push(pair[1]);
            }
        }
        for path in &removed {
            let absolute = repo.top.join(path);
            if !inside(&repo.top, &absolute) {
                continue;
            }
            let _ = std::fs::remove_file(&absolute);
            let mut folder = absolute.parent().map(Path::to_path_buf);
            while let Some(current) = folder {
                if !inside(&repo.top, &current) || std::fs::remove_dir(&current).is_err() {
                    break;
                }
                folder = current.parent().map(Path::to_path_buf);
            }
        }
        if !restored.is_empty() {
            let mut input = restored.join("\0");
            input.push('\0');
            self.with_index(repo, |index| {
                self.output(
                    &repo.top,
                    &["checkout", &target.hash, "--pathspec-from-file=-", "--pathspec-file-nul"],
                    &[("GIT_INDEX_FILE", index)],
                    Some(input.as_bytes()),
                )
            })?;
        }
        Ok(RestoreResult { changed_files: removed.len() + restored.len(), restored: target, safety: Some(safety) })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn git(dir: &Path, args: &[&str]) {
        let status = Command::new("git").args(args).current_dir(dir).status().unwrap();
        assert!(status.success());
    }

    #[test]
    fn captures_and_restores_without_touching_the_index() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        git(root, &["init", "-q"]);
        git(root, &["config", "core.autocrlf", "false"]);
        git(root, &["-c", "user.name=a", "-c", "user.email=a@b", "commit", "-q", "--allow-empty", "-m", "init"]);
        std::fs::write(root.join("a.txt"), "one\n").unwrap();
        std::fs::write(root.join("staged.txt"), "staged\n").unwrap();
        git(root, &["add", "staged.txt"]);
        let checkpoints = Checkpoints::new("git", None);
        let folder = root.to_string_lossy().into_owned();
        let first = checkpoints.capture(Some(&folder), "agent-1", "turn-start", Some("t1"), None).unwrap().unwrap();
        std::fs::write(root.join("a.txt"), "two\n").unwrap();
        std::fs::create_dir(root.join("new")).unwrap();
        std::fs::write(root.join("new/b.txt"), "b\n").unwrap();
        let list = checkpoints.list(Some(&folder), "agent-1").unwrap();
        assert_eq!(list.state, "ready");
        assert_eq!(list.checkpoints.len(), 1);
        assert_eq!(list.checkpoints[0].turn_id.as_deref(), Some("t1"));
        let result = checkpoints.restore(Some(&folder), "agent-1", &first.id).unwrap();
        assert_eq!(result.changed_files, 2);
        assert_eq!(std::fs::read_to_string(root.join("a.txt")).unwrap(), "one\n");
        assert!(!root.join("new").exists());
        let status = Command::new("git").args(["status", "--porcelain"]).current_dir(root).output().unwrap();
        assert!(String::from_utf8_lossy(&status.stdout).contains("A  staged.txt"));
        let undo = checkpoints.restore(Some(&folder), "agent-1", &result.safety.unwrap().id).unwrap();
        assert_eq!(undo.changed_files, 2);
        assert!(root.join("new/b.txt").exists());
    }

    #[test]
    fn the_temporary_index_is_on_the_disk_of_the_index() {
        let dir = tempfile::tempdir().unwrap();
        git(dir.path(), &["init", "-q"]);
        std::fs::write(dir.path().join("a.txt"), "one\n").unwrap();
        git(dir.path(), &["add", "a.txt"]);
        let checkpoints = Checkpoints::new("git", None);
        let repo = checkpoints.repository(Some(&dir.path().to_string_lossy()), "agent-1").unwrap_or_else(|_| panic!("a repository"));
        let used = checkpoints.with_index(&repo, |index| Ok(PathBuf::from(index))).unwrap_or_else(|_| panic!("a path"));
        assert_eq!(used.parent(), repo.index.parent());
        assert_ne!(used, repo.index);
        assert!(!used.exists(), "removed after the work");
    }

    #[test]
    fn reads_checkpoint_ids() {
        assert!(is_checkpoint_id("1767000000000-turn-start-0f1e2d3c"));
        assert!(!is_checkpoint_id("176700000000-turn-start-0f1e2d3c"));
        assert!(!is_checkpoint_id("1767000000000-turn-start-"));
    }
}
