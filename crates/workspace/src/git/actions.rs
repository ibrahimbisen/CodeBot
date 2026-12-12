use super::{Failure, Git, GIT_OUTPUT_BYTES, GIT_PROBE_TIMEOUT, Repository, State, arguments, check_git_input, git_text, guarded, invalid, is_path};
use crate::error::{Error, Result};
use crate::limits;
use crate::paths::{Root, is_inside, normalize, s};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::LazyLock;
use std::time::Duration;
use tokio::process::Command;

const HOOK_TIMEOUT: Duration = Duration::from_secs(10 * 60);
const GH_PROBE_TIMEOUT: Duration = Duration::from_secs(8);
const GH_CREATE_TIMEOUT: Duration = Duration::from_secs(90);
const DIFF_CHARS: usize = 24_000;
const MESSAGE_CHARS: usize = 20_000;
const TITLE_CHARS: usize = 500;
const BODY_CHARS: usize = 20_000;
const BRANCH_CHARS: usize = 200;
const HOOKS: [&str; 4] = ["pre-commit", "commit-msg", "pre-push", "post-commit"];

static PULL_REQUEST_URL: LazyLock<regex::Regex> =
    LazyLock::new(|| regex::Regex::new(r"https://\S+/pull/\d+").expect("valid pattern"));
static GITHUB_REMOTE: LazyLock<regex::Regex> = LazyLock::new(|| {
    regex::Regex::new(r"^(?:https://(?:[^@/]+@)?|ssh://git@|git@)github\.com[:/]([^/\s]+)/([^/\s]+?)(?:\.git)?/?$").expect("valid pattern")
});

#[derive(Debug, Clone, Deserialize)]
pub struct ActionInput {
    pub root: String,
    #[serde(default)]
    pub repository: Option<String>,
    #[serde(default)]
    pub paths: Option<Vec<String>>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct PullRequestInput {
    pub title: String,
    pub body: String,
}

#[derive(Debug, Clone, Deserialize)]
pub struct RunInput {
    pub root: String,
    #[serde(default)]
    pub repository: Option<String>,
    #[serde(default)]
    pub paths: Option<Vec<String>>,
    pub message: String,
    #[serde(default)]
    pub branch: Option<String>,
    pub push: bool,
    #[serde(rename = "pushToDefault", default)]
    pub push_to_default: bool,
    #[serde(rename = "pullRequest", default)]
    pub pull_request: Option<PullRequestInput>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub enum GhState {
    #[serde(rename = "ready")]
    Ready,
    #[serde(rename = "signed-out")]
    SignedOut,
    #[serde(rename = "missing")]
    Missing,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Plan {
    pub state: State,
    pub repository: Option<String>,
    pub branch: Option<String>,
    pub default_branch: Option<String>,
    pub upstream: Option<String>,
    pub remote: Option<String>,
    pub web_url: Option<String>,
    pub hooks: Vec<String>,
    pub gh: GhState,
    pub diff: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RunResult {
    pub commit: String,
    pub branch: Option<String>,
    pub pushed: bool,
    pub upstream_set: bool,
    pub pull_request_url: Option<String>,
    pub compare_url: Option<String>,
    pub pull_request_error: Option<String>,
}

fn check_paths(paths: Option<&Vec<String>>) -> Result<()> {
    match paths {
        Some(list) if list.is_empty() || list.len() > limits::GIT_FILES || !list.iter().all(|p| is_path(p)) => {
            Err(invalid("Invalid git action paths."))
        }
        _ => Ok(()),
    }
}

impl ActionInput {
    fn validate(&self) -> Result<()> {
        check_git_input(&self.root, self.repository.as_deref())?;
        check_paths(self.paths.as_ref())
    }
}

fn bounded(text: &str, max: usize) -> bool {
    !text.trim().is_empty() && text.encode_utf16().count() <= max
}

impl RunInput {
    fn validate(&self) -> Result<()> {
        check_git_input(&self.root, self.repository.as_deref())?;
        check_paths(self.paths.as_ref())?;
        if !bounded(&self.message, MESSAGE_CHARS)
            || self.branch.as_deref().is_some_and(|b| !bounded(b, BRANCH_CHARS) || b.starts_with('-'))
            || self.pull_request.as_ref().is_some_and(|p| !bounded(&p.title, TITLE_CHARS) || p.body.encode_utf16().count() > BODY_CHARS)
            || (self.pull_request.is_some() && !self.push)
        {
            return Err(invalid("Invalid git action input."));
        }
        Ok(())
    }
}

struct Spec {
    cwd: PathBuf,
    specs: Vec<String>,
}

fn literal(top: &Path, path: &str) -> std::result::Result<String, Failure> {
    let target = normalize(Path::new(path));
    if !target.is_absolute() || !is_inside(top, &target) {
        return Err(Failure::Error(Error::outside()));
    }
    let parts: Vec<String> =
        target.components().skip(top.components().count()).map(|c| c.as_os_str().to_string_lossy().into_owned()).collect();
    if parts.is_empty() || parts.iter().any(|p| p == "..") {
        return Err(Failure::Error(Error::outside()));
    }
    Ok(format!(":(literal){}", parts.join("/")))
}

fn spec(repo: &Repository, paths: Option<&Vec<String>>) -> std::result::Result<Spec, Failure> {
    match paths {
        None => Ok(Spec { cwd: repo.folder.clone(), specs: vec![".".to_owned()] }),
        Some(list) => {
            let mut specs = Vec::with_capacity(list.len());
            for path in list {
                let item = literal(&repo.top, path)?;
                if !is_inside(&repo.folder, &normalize(Path::new(path))) {
                    return Err(Failure::Error(Error::outside()));
                }
                if !specs.contains(&item) {
                    specs.push(item);
                }
            }
            Ok(Spec { cwd: repo.top.clone(), specs })
        }
    }
}

fn first_line(text: &str) -> String {
    let line = text.lines().map(str::trim).find(|l| !l.is_empty()).unwrap_or("");
    git_text(line.strip_prefix("fatal: ").or_else(|| line.strip_prefix("error: ")).unwrap_or(line))
}

fn failed(stderr: &str, stdout: &str) -> Failure {
    let detail = if stderr.trim().is_empty() { first_line(stdout) } else { first_line(stderr) };
    Failure::Error(Error::Other(format!("Git reported an error: {detail}")))
}

fn cut(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        return text.to_owned();
    }
    let mut out: String = text.chars().take(max).collect();
    out.push_str("\n[diff cut]\n");
    out
}

pub fn web_url(remote_url: &str) -> Option<String> {
    let captures = GITHUB_REMOTE.captures(remote_url.trim())?;
    Some(format!("https://github.com/{}/{}", &captures[1], &captures[2]))
}

pub fn compare_url(web: &str, base: &str, head: &str) -> String {
    format!("https://github.com/{}/compare/{base}...{head}?expand=1", web.trim_start_matches("https://github.com/"))
}

struct Program {
    code: Option<i32>,
    stdout: String,
    stderr: String,
}

impl Git {
    async fn line(&self, cwd: &Path, args: &[&str]) -> std::result::Result<Option<String>, Failure> {
        let result = self.run(cwd, &arguments(args), GIT_OUTPUT_BYTES, Some(GIT_PROBE_TIMEOUT)).await?;
        let text = String::from_utf8_lossy(&result.stdout).trim().to_owned();
        Ok((result.code == 0 && !text.is_empty()).then_some(text))
    }

    async fn long(&self, cwd: &Path, args: Vec<String>) -> std::result::Result<String, Failure> {
        let result = self.run_for(cwd, &args, GIT_OUTPUT_BYTES, HOOK_TIMEOUT).await?;
        let stdout = String::from_utf8_lossy(&result.stdout).into_owned();
        if result.code != 0 {
            return Err(failed(&result.stderr, &stdout));
        }
        Ok(stdout)
    }

    async fn program(&self, program: &str, cwd: &Path, args: &[&str], limit: Duration) -> Option<Program> {
        for candidate in program_candidates(program) {
            if let Some(result) = self.program_at(&candidate, cwd, args, limit).await {
                return Some(result);
            }
        }
        None
    }

    async fn program_at(&self, program: &str, cwd: &Path, args: &[&str], limit: Duration) -> Option<Program> {
        let mut command = Command::new(program);
        command
            .args(args)
            .current_dir(cwd)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .env("GH_PROMPT_DISABLED", "1")
            .env("GH_NO_UPDATE_NOTIFIER", "1")
            .env("NO_COLOR", "1")
            .env("GIT_TERMINAL_PROMPT", "0");
        if let Some(path) = &self.search_path {
            command.env("PATH", path);
        }
        #[cfg(windows)]
        command.creation_flags(0x0800_0000);
        let output = tokio::time::timeout(limit, command.output()).await.ok()?.ok()?;
        Some(Program {
            code: output.status.code(),
            stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
            stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
        })
    }

    async fn gh_state(&self, cwd: &Path) -> GhState {
        match self.program("gh", cwd, &["auth", "status", "--hostname", "github.com"], GH_PROBE_TIMEOUT).await {
            None => GhState::Missing,
            Some(result) if result.code == Some(0) => GhState::Ready,
            Some(_) => GhState::SignedOut,
        }
    }

    async fn current_branch(&self, repo: &Repository) -> std::result::Result<Option<String>, Failure> {
        self.line(&repo.top, &["symbolic-ref", "--short", "-q", "HEAD"]).await
    }

    async fn push_remote(&self, repo: &Repository, branch: Option<&str>) -> std::result::Result<Option<String>, Failure> {
        if let Some(branch) = branch {
            for key in [format!("branch.{branch}.pushRemote"), format!("branch.{branch}.remote")] {
                if let Some(remote) = self.line(&repo.top, &["config", "--get", &key]).await? {
                    return Ok(Some(remote));
                }
            }
        }
        if let Some(remote) = self.line(&repo.top, &["config", "--get", "remote.pushDefault"]).await? {
            return Ok(Some(remote));
        }
        let remotes = self.line(&repo.top, &["remote"]).await?.unwrap_or_default();
        let list: Vec<&str> = remotes.lines().map(str::trim).filter(|r| !r.is_empty()).collect();
        Ok(list.iter().find(|r| **r == "origin").or(list.first()).map(|r| (*r).to_owned()))
    }

    async fn default_branch(&self, repo: &Repository, remote: Option<&str>) -> std::result::Result<Option<String>, Failure> {
        if let Some(remote) = remote {
            let reference = format!("refs/remotes/{remote}/HEAD");
            if let Some(name) = self.line(&repo.top, &["symbolic-ref", "--short", "-q", &reference]).await? {
                let prefix = format!("{remote}/");
                return Ok(Some(name.strip_prefix(&prefix).unwrap_or(&name).to_owned()));
            }
        }
        for candidate in ["main", "master", "trunk"] {
            let reference = format!("refs/heads/{candidate}");
            if self.line(&repo.top, &["rev-parse", "--verify", "-q", &reference]).await?.is_some() {
                return Ok(Some(candidate.to_owned()));
            }
        }
        Ok(None)
    }

    async fn upstream(&self, repo: &Repository) -> std::result::Result<Option<String>, Failure> {
        self.line(&repo.top, &["rev-parse", "--abbrev-ref", "--symbolic-full-name", "@{u}"]).await
    }

    async fn hooks(&self, repo: &Repository) -> std::result::Result<Vec<String>, Failure> {
        let Some(folder) = self.line(&repo.top, &["rev-parse", "--git-path", "hooks"]).await? else { return Ok(vec![]) };
        let folder = match self.line(&repo.top, &["config", "--get", "core.hooksPath"]).await? {
            Some(custom) => PathBuf::from(custom),
            None => PathBuf::from(folder),
        };
        let folder = if folder.is_absolute() { folder } else { repo.top.join(folder) };
        Ok(HOOKS.iter().filter(|name| is_runnable(&folder.join(name))).map(|name| (*name).to_owned()).collect())
    }

    async fn diff_text(&self, repo: &Repository, spec: &Spec) -> std::result::Result<String, Failure> {
        let mut status = arguments(&["status", "--porcelain=v1", "--untracked-files=all", "--"]);
        status.extend(spec.specs.iter().cloned());
        let names = self.run(&spec.cwd, &status, GIT_OUTPUT_BYTES, None).await?;
        let mut text = String::from_utf8_lossy(&names.stdout).into_owned();
        let has_head = self.line(&repo.top, &["rev-parse", "--verify", "-q", "HEAD"]).await?.is_some();
        if has_head {
            let mut diff = arguments(&["diff", "HEAD", "--no-color", "--no-ext-diff", "--stat", "--patch", "--"]);
            diff.extend(spec.specs.iter().cloned());
            if let Ok(result) = self.run(&spec.cwd, &diff, GIT_OUTPUT_BYTES, None).await {
                text.push('\n');
                text.push_str(&String::from_utf8_lossy(&result.stdout));
            }
        }
        Ok(cut(&text, DIFF_CHARS))
    }

    pub async fn action_plan(&self, roots: &[Root], input: &ActionInput) -> Result<Plan> {
        input.validate()?;
        let attempt = async {
            let repo = self.repository(roots, &input.root, input.repository.as_deref(), true).await?;
            let spec = spec(&repo, input.paths.as_ref())?;
            let branch = self.current_branch(&repo).await?;
            let remote = self.push_remote(&repo, branch.as_deref()).await?;
            let default_branch = self.default_branch(&repo, remote.as_deref()).await?;
            let upstream = self.upstream(&repo).await?;
            let web = match &remote {
                Some(remote) => self.line(&repo.top, &["remote", "get-url", remote]).await?.and_then(|url| web_url(&url)),
                None => None,
            };
            let hooks = self.hooks(&repo).await?;
            let gh = if web.is_some() { self.gh_state(&repo.top).await } else { GhState::Missing };
            let diff = self.diff_text(&repo, &spec).await?;
            Ok::<_, Failure>(Plan {
                state: State::Ready,
                repository: Some(s(&repo.top)),
                branch,
                default_branch,
                upstream,
                remote,
                web_url: web,
                hooks,
                gh,
                diff,
            })
        };
        guarded(attempt, |state, _| Plan {
            state,
            repository: None,
            branch: None,
            default_branch: None,
            upstream: None,
            remote: None,
            web_url: None,
            hooks: vec![],
            gh: GhState::Missing,
            diff: String::new(),
        })
        .await
    }

    async fn new_branch(&self, repo: &Repository, name: &str) -> std::result::Result<(), Failure> {
        let check = self.run(&repo.top, &arguments(&["check-ref-format", "--branch", name]), GIT_OUTPUT_BYTES, Some(GIT_PROBE_TIMEOUT)).await?;
        if check.code != 0 {
            return Err(Failure::Error(Error::Other(format!("This is not a valid branch name: {}", git_text(name)))));
        }
        self.long(&repo.top, arguments(&["switch", "-c", name])).await.map(|_| ())
    }

    async fn commit(&self, spec: &Spec, message: &str) -> std::result::Result<(), Failure> {
        let mut add = arguments(&["add", "-A", "--"]);
        add.extend(spec.specs.iter().cloned());
        self.long(&spec.cwd, add).await?;
        let mut commit = arguments(&["commit", "--only", "-m", message, "--"]);
        commit.extend(spec.specs.iter().cloned());
        self.long(&spec.cwd, commit).await.map(|_| ())
    }

    async fn push(&self, repo: &Repository, branch: &str) -> std::result::Result<bool, Failure> {
        if self.upstream(repo).await?.is_some() {
            let remote = self.line(&repo.top, &["config", "--get", &format!("branch.{branch}.remote")]).await?;
            let merge = self.line(&repo.top, &["config", "--get", &format!("branch.{branch}.merge")]).await?;
            if let (Some(remote), Some(merge)) = (remote, merge) {
                self.long(&repo.top, vec!["push".into(), remote, format!("HEAD:{merge}")]).await?;
                return Ok(false);
            }
        }
        let remote = self
            .push_remote(repo, Some(branch))
            .await?
            .ok_or_else(|| Failure::Error(Error::Other("This repository has no remote to push to.".into())))?;
        self.long(&repo.top, vec!["push".into(), "-u".into(), remote, branch.to_owned()]).await?;
        Ok(true)
    }

    async fn pull_request(&self, repo: &Repository, input: &PullRequestInput, base: &str, head: &str) -> std::result::Result<String, String> {
        let args = ["pr", "create", "--title", input.title.as_str(), "--body", input.body.as_str(), "--base", base, "--head", head];
        let result = self.program("gh", &repo.top, &args, GH_CREATE_TIMEOUT).await.ok_or_else(|| "GitHub CLI did not answer.".to_owned())?;
        let all = format!("{}\n{}", result.stdout, result.stderr);
        if let Some(found) = PULL_REQUEST_URL.find(&all) {
            return Ok(found.as_str().to_owned());
        }
        Err(first_line(if result.stderr.trim().is_empty() { &result.stdout } else { &result.stderr }))
    }

    pub async fn action_run(&self, roots: &[Root], input: &RunInput) -> Result<RunResult> {
        input.validate()?;
        let attempt = async {
            let repo = self.repository(roots, &input.root, input.repository.as_deref(), true).await?;
            let spec = spec(&repo, input.paths.as_ref())?;
            if let Some(name) = &input.branch {
                self.new_branch(&repo, name.trim()).await?;
            }
            let branch = self.current_branch(&repo).await?;
            let remote = self.push_remote(&repo, branch.as_deref()).await?;
            let default_branch = self.default_branch(&repo, remote.as_deref()).await?;
            if input.push {
                let Some(current) = &branch else {
                    return Err(Failure::Error(Error::Other("Git is not on a branch. Create a branch first.".into())));
                };
                if default_branch.as_deref() == Some(current.as_str()) && !input.push_to_default {
                    return Err(Failure::Error(Error::Other("This is the default branch. Create a new branch first.".into())));
                }
            }
            self.commit(&spec, &input.message).await?;
            let commit = self.line(&repo.top, &["rev-parse", "HEAD"]).await?.unwrap_or_default();
            let mut result = RunResult {
                commit,
                branch: branch.clone(),
                pushed: false,
                upstream_set: false,
                pull_request_url: None,
                compare_url: None,
                pull_request_error: None,
            };
            if !input.push {
                return Ok(result);
            }
            let current = branch.unwrap_or_default();
            result.upstream_set = self.push(&repo, &current).await?;
            result.pushed = true;
            let Some(pull_request) = &input.pull_request else { return Ok(result) };
            let remote = self.push_remote(&repo, Some(&current)).await?;
            let web = match &remote {
                Some(remote) => self.line(&repo.top, &["remote", "get-url", remote]).await?.and_then(|url| web_url(&url)),
                None => None,
            };
            let (Some(web), Some(base)) = (web, default_branch) else {
                result.pull_request_error = Some("The remote is not on GitHub, so no pull request was made.".into());
                return Ok(result);
            };
            result.compare_url = Some(compare_url(&web, &base, &current));
            if self.gh_state(&repo.top).await == GhState::Ready {
                match self.pull_request(&repo, pull_request, &base, &current).await {
                    Ok(url) => result.pull_request_url = Some(url),
                    Err(error) => result.pull_request_error = Some(error),
                }
            }
            Ok(result)
        };
        match attempt.await {
            Ok(result) => Ok(result),
            Err(Failure::Unavailable(State::GitMissing, _)) => Err(Error::Other("Git is not installed on this computer.".into())),
            Err(Failure::Unavailable(..)) => Err(Error::Other("This folder is not a git repository.".into())),
            Err(Failure::TooLarge) => Err(Error::Other("Git output was too large.".into())),
            Err(Failure::TimedOut(message)) => Err(Error::Other(message)),
            Err(Failure::Error(error)) => Err(error),
        }
    }
}

fn program_candidates(program: &str) -> Vec<String> {
    let mut list = vec![program.to_owned()];
    if cfg!(target_os = "macos") || cfg!(target_os = "linux") {
        for folder in ["/opt/homebrew/bin", "/usr/local/bin", "/home/linuxbrew/.linuxbrew/bin", "/usr/bin"] {
            let path = Path::new(folder).join(program);
            if path.is_file() {
                list.push(s(&path));
            }
        }
    }
    list
}

#[cfg(unix)]
fn is_runnable(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    std::fs::metadata(path).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
}

#[cfg(not(unix))]
fn is_runnable(path: &Path) -> bool {
    std::fs::metadata(path).is_ok_and(|m| m.is_file())
}
