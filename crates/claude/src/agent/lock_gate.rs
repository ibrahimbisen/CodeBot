//! The folder lock and the Workspace only gates of a Claude thread: `claudeLockPlan` and `claudeLockVerdict`
//! (`src/backend/lock/claude-lock.ts`), `claudeWorkspaceHooks` (`src/backend/claude-workspace-sandbox.ts`),
//! `claudeSandboxState` (`src/backend/lock/claude-sandbox-probe.ts`) and the lock part of `#startThread` and
//! `canUseTool` of `claude-client.ts`.
//!
//! The PreToolUse hooks run for every tool call, also when a Claude allow rule matches, so a write outside the
//! workspace always comes to `can_use_tool`, where the user approves or refuses it.
use super::options::{self, ThreadConfig, absolute, resolve_existing};
use super::query::{Query, QueryOutput};
use super::{ClaudeAgentClient, ClaudeFailure};
use crate::container::{self, Policy};
use crate::launch::{ContainerPlan, Launch};
use crate::lock::{Facts, FolderLock, Level, LockSandboxInput, Platform, default_tmpdir, lock_sandbox, temporary_paths};
use crate::spawn_plan::{self, J};
use regex::Regex;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

/// The hook callback of a Workspace only thread without a folder lock.
pub(crate) const WORKSPACE_HOOK: &str = "codebot_workspace";
/// The hook callback of a thread with a folder lock.
/// The hook that sends each call of a tool of another MCP server to the host.
pub(crate) const EXTERNAL_HOOK: &str = "codebot_external";
pub(crate) const LOCK_HOOK: &str = "codebot_lock";

const WRITE_TOOLS: [&str; 4] = ["Write", "Edit", "MultiEdit", "NotebookEdit"];
const SHELL_TOOLS: [&str; 2] = ["Bash", "PowerShell"];
const SEARCH_ROOT_TOOLS: [&str; 2] = ["Grep", "LS"];
const EDIT_LEVEL_READ_TOOLS: [&str; 5] = ["Read", "NotebookRead", "Grep", "LS", "Glob"];
const OUTSIDE_RULE: &str =
    "Work only inside the project folders. If the task needs something outside them, stop and ask the user.";
const FORCED_STATE_VARIABLE: &str = "CODEBOT_LOCK_CLAUDE_SANDBOX";
const PROBE_TIMEOUT: Duration = Duration::from_secs(60);

/// `ClaudeShellGate`: how the commands of a locked thread are kept in the project folders.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Shell {
    Sandbox,
    Container,
    Ask,
}

/// `ClaudeLockContext`.
pub(crate) struct LockGate {
    lock: FolderLock,
    cwd: String,
    pub shell: Shell,
    config_directory: String,
    readable_folders: Vec<String>,
    session_folder: Mutex<Option<String>>,
}

/// `ClaudeLockPlan`.
pub(crate) struct LockPlan {
    pub gate: Arc<LockGate>,
    pub sandbox: Option<Value>,
    pub container: Option<ContainerPlan>,
}

/// `ClaudeLockVerdict`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Verdict {
    Allow,
    Deny(String),
    Ask,
}

fn deny(message: String) -> Verdict {
    Verdict::Deny(message)
}

fn home() -> String {
    std::env::home_dir().map(|home| home.to_string_lossy().into_owned()).unwrap_or_default()
}

/// The Windows shell of Claude writes `C:\x` also as `/c/x` and `/cygdrive/c/x`.
fn drive_path(text: &str) -> Option<String> {
    static R: OnceLock<Regex> = OnceLock::new();
    let pattern = R.get_or_init(|| Regex::new(r"(?s)^[\\/](?:cygdrive[\\/])?([A-Za-z])(?:[\\/](.*))?$").expect("drive pattern"));
    let found = pattern.captures(text)?;
    Some(format!("{}:\\{}", found[1].to_uppercase(), found.get(2).map_or("", |rest| rest.as_str())))
}

/// `claudeEnginePath(raw, cwd)`.
fn engine_path(raw: &str, cwd: &str) -> String {
    let text = raw.trim();
    if text.is_empty() {
        return absolute(cwd, ".").to_string_lossy().into_owned();
    }
    if text == "~" {
        return home();
    }
    if let Some(rest) = text.strip_prefix("~/").or_else(|| text.strip_prefix("~\\")) {
        return Path::new(&home()).join(rest).to_string_lossy().into_owned();
    }
    let drive = if cfg!(windows) { drive_path(text) } else { None };
    absolute(cwd, drive.as_deref().unwrap_or(text)).to_string_lossy().into_owned()
}

fn path_key() -> &'static Regex {
    static R: OnceLock<Regex> = OnceLock::new();
    R.get_or_init(|| {
        Regex::new(r"(?:^|_)(?:path|paths|file|files|dir|dirs|directory|directories|folder|folders|cwd)$|(?:Path|Paths|File|Files|Dir|Directory|Folder)$")
            .expect("path key pattern")
    })
}

fn pattern_leaves_base() -> &'static Regex {
    static R: OnceLock<Regex> = OnceLock::new();
    R.get_or_init(|| Regex::new(r"(?:^|[\\/{,])\.\.(?:[\\/},]|$)|(?:^|[{,])(?:~|[\\/]|[A-Za-z]:)").expect("glob pattern"))
}

fn is_glob(part: &str) -> bool {
    part.contains(['*', '?', '[', ']', '{', '}'])
}

/// `staticPrefix(pattern)`.
fn static_prefix(pattern: &str) -> String {
    let parts: Vec<&str> = pattern.split(['/', '\\']).collect();
    let kept = match parts.iter().position(|part| is_glob(part)) {
        Some(first) => &parts[..first],
        None => &parts[..],
    };
    let joined = kept.join("/");
    if joined.is_empty() { "/".into() } else { joined }
}

struct Target {
    path: String,
    known: bool,
}

/// `readTargets(toolName, input, cwd)`: `None` when a search pattern leaves its folder.
fn read_targets(tool: &str, input: &serde_json::Map<String, Value>, cwd: &str) -> Option<Vec<Target>> {
    let at = |value: Option<&Value>| Target { path: engine_path(value.and_then(Value::as_str).unwrap_or(""), cwd), known: true };
    match tool {
        "Read" => return Some(vec![at(input.get("file_path"))]),
        "NotebookRead" => return Some(vec![at(input.get("notebook_path"))]),
        _ if SEARCH_ROOT_TOOLS.contains(&tool) => return Some(vec![at(input.get("path"))]),
        "Glob" => {
            let pattern = input.get("pattern").and_then(Value::as_str).unwrap_or("").trim().to_string();
            if Path::new(&pattern).is_absolute() && !pattern.starts_with('{') {
                return Some(vec![at(input.get("path")), at(Some(&json!(static_prefix(&pattern))))]);
            }
            return if pattern_leaves_base().is_match(&pattern) { None } else { Some(vec![at(input.get("path"))]) };
        }
        _ => {}
    }
    let mut targets = Vec::new();
    for (key, value) in input {
        if !path_key().is_match(key) {
            continue;
        }
        let values: Vec<&str> = match value {
            Value::String(text) => vec![text.as_str()],
            Value::Array(items) => items.iter().filter_map(Value::as_str).collect(),
            _ => Vec::new(),
        };
        for path in values.into_iter().filter(|path| !path.trim().is_empty()) {
            targets.push(Target { path: engine_path(path, cwd), known: false });
        }
    }
    Some(targets)
}

/// `claudeExcludedWriteMessage(path)`.
pub(crate) fn excluded_write_message(path: &str) -> String {
    format!("Workspace only: the user excluded the folder that holds {path}. Do not write there.")
}

/// The answer of a PreToolUse hook (`hookSpecificOutput`), `{}` for no opinion.
pub(crate) fn hook_answer(verdict: &Verdict, ask_reason: &str) -> Value {
    match verdict {
        Verdict::Allow => json!({}),
        Verdict::Deny(message) => json!({
            "hookSpecificOutput": { "hookEventName": "PreToolUse", "permissionDecision": "deny", "permissionDecisionReason": message }
        }),
        Verdict::Ask => json!({
            "hookSpecificOutput": { "hookEventName": "PreToolUse", "permissionDecision": "ask", "permissionDecisionReason": ask_reason }
        }),
    }
}

/// The hook of `claudeWorkspaceHooks(cwd, roots, excluded)`: a write in an excluded folder is refused, and a write
/// outside the agent's folders asks the user.
pub(crate) fn workspace_hook(config: &ThreadConfig, input: &Value) -> Value {
    if input.get("hook_event_name").and_then(Value::as_str) != Some("PreToolUse") {
        return json!({});
    }
    let tool = input.get("tool_name").and_then(Value::as_str).unwrap_or("");
    let tool_input = input.get("tool_input").cloned().unwrap_or(Value::Null);
    if let Some(path) = options::write_in_excluded(tool, &tool_input, &config.cwd, &config.excluded_folders) {
        return hook_answer(&deny(excluded_write_message(&path)), "");
    }
    match options::write_outside_roots(tool, &tool_input, &config.cwd, &config.additional_directories) {
        Some(target) => hook_answer(
            &Verdict::Ask,
            &format!(
                "Workspace only: {target} is outside the agent's workspace, the shared folder, the folders the user gave it and the temporary folders."
            ),
        ),
        None => json!({}),
    }
}

impl LockGate {
    fn writable_folders(&self) -> Vec<String> {
        let mut folders = self.lock.allowed_folders.clone();
        match &self.lock.private_temporary_folder {
            Some(private) => folders.push(private.clone()),
            None => folders.extend(temporary_paths(Platform::current(), &default_tmpdir())),
        }
        folders
    }

    fn holds(&self, path: &str) -> bool {
        let Some(real) = resolve_existing(Path::new(path), 0) else { return false };
        let inside = |folder: &String| resolve_existing(Path::new(&crate::lock::resolve(folder)), 0).is_some_and(|root| real.starts_with(root));
        self.writable_folders().iter().any(inside)
    }

    fn readable(&self) -> Vec<String> {
        let mut folders = self.writable_folders();
        folders.extend(self.readable_folders.iter().cloned());
        if let Some(session) = self.session_folder.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).clone() {
            folders.push(session);
        }
        folders
    }

    /// `noteSessionFolder(context, sessionId, transcriptPath)`: the session's own folder in the Claude config may be
    /// read.
    fn note_session_folder(&self, session_id: &str, transcript_path: &str) {
        let mut folder = self.session_folder.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        if folder.is_some() || session_id.is_empty() || transcript_path.is_empty() {
            return;
        }
        let projects = Path::new(&self.config_directory).join("projects");
        let transcript = crate::lock::resolve(transcript_path);
        let named = Path::new(&transcript).file_name().is_some_and(|name| name.to_string_lossy() == format!("{session_id}.jsonl"));
        if !named || !Path::new(&transcript).starts_with(&projects) {
            return;
        }
        let parent = Path::new(&transcript).parent().unwrap_or(Path::new("/"));
        *folder = Some(parent.join(session_id).to_string_lossy().into_owned());
    }

    /// The hook of `claudeLockHooks(context)`.
    pub(crate) fn hook(&self, input: &Value) -> Value {
        if input.get("hook_event_name").and_then(Value::as_str) != Some("PreToolUse") {
            return json!({});
        }
        let text = |key: &str| input.get(key).and_then(Value::as_str).unwrap_or("");
        self.note_session_folder(text("session_id"), text("transcript_path"));
        let cwd = if text("cwd").is_empty() { self.cwd.clone() } else { text("cwd").to_string() };
        let verdict = self.verdict(text("tool_name"), input.get("tool_input").unwrap_or(&Value::Null), &cwd);
        hook_answer(&verdict, "Folder lock: the OS sandbox is not available, so the user must allow this command.")
    }

    /// `claudeLockVerdict(context, toolName, toolInput, cwd)`.
    fn verdict(&self, tool: &str, tool_input: &Value, cwd: &str) -> Verdict {
        if tool.starts_with("mcp__") {
            return Verdict::Allow;
        }
        let empty = serde_json::Map::new();
        let input = tool_input.as_object().unwrap_or(&empty);
        if WRITE_TOOLS.contains(&tool) {
            return self.write_verdict(tool, input, cwd);
        }
        if SHELL_TOOLS.contains(&tool) || input.get("command").is_some_and(Value::is_string) {
            return self.shell_verdict(input);
        }
        if self.lock.level == Some(Level::Edit) && EDIT_LEVEL_READ_TOOLS.contains(&tool) {
            return Verdict::Allow;
        }
        if input.get("url").and_then(Value::as_str).is_some_and(|url| url.trim_start().to_lowercase().starts_with("file:")) {
            return deny(format!("Folder lock: {tool} cannot open a file address. {OUTSIDE_RULE}"));
        }
        let Some(targets) = read_targets(tool, input, cwd) else {
            return deny(format!(
                "Folder lock: the search pattern of {tool} leaves the search folder. Give a folder inside the project folders in path, and a pattern below it. {OUTSIDE_RULE}"
            ));
        };
        if targets.is_empty() {
            return Verdict::Allow;
        }
        let folders = if targets.iter().all(|target| target.known) { self.readable() } else { self.writable_folders() };
        let roots: Vec<PathBuf> =
            folders.iter().filter_map(|folder| resolve_existing(Path::new(&crate::lock::resolve(folder)), 0)).collect();
        for target in targets {
            let inside = resolve_existing(Path::new(&target.path), 0).is_some_and(|real| roots.iter().any(|root| real.starts_with(root)));
            if !inside {
                return deny(format!(
                    "Folder lock: {} is outside the project folders. Do not read, search or list outside them. {OUTSIDE_RULE}",
                    target.path
                ));
            }
        }
        Verdict::Allow
    }

    fn write_verdict(&self, tool: &str, input: &serde_json::Map<String, Value>, cwd: &str) -> Verdict {
        let raw = input.get("file_path").filter(|value| !value.is_null()).or_else(|| input.get("notebook_path"));
        let target = match raw.and_then(Value::as_str).filter(|raw| !raw.trim().is_empty()) {
            Some(raw) => json!({ "file_path": engine_path(raw, cwd) }),
            None => json!({}),
        };
        if let Some(path) = options::write_in_excluded(tool, &target, cwd, &self.lock.excluded_folders) {
            return deny(excluded_write_message(&path));
        }
        let private = self.lock.private_temporary_folder.is_some();
        let roots = if private { self.writable_folders() } else { self.lock.allowed_folders.clone() };
        let outside_private = private
            && !target.get("file_path").and_then(Value::as_str).is_some_and(|path| self.holds(path));
        let outside = options::write_outside_roots(tool, &target, cwd, &roots)
            .or_else(|| outside_private.then(|| target["file_path"].as_str().unwrap_or("an unknown path").to_string()));
        match outside {
            Some(outside) => deny(format!(
                "Folder lock: {outside} is outside the project folders, or it is a settings file of the provider. This write is blocked, and no approval can allow it. {OUTSIDE_RULE}"
            )),
            None => Verdict::Allow,
        }
    }

    fn shell_verdict(&self, input: &serde_json::Map<String, Value>) -> Verdict {
        match self.shell {
            Shell::Ask if self.lock.private_temporary_folder.is_some() => {
                deny("Folder lock: the OS sandbox is not available on this computer, so this agent cannot run commands.".into())
            }
            Shell::Ask => Verdict::Ask,
            Shell::Sandbox if input.get("dangerouslyDisableSandbox") == Some(&Value::Bool(true)) => {
                deny("Folder lock: a command cannot run outside the sandbox. Send the command again without that option.".into())
            }
            Shell::Sandbox | Shell::Container => Verdict::Allow,
        }
    }
}

/// `isClaudeShellTool(toolName)`.
pub(crate) fn is_shell_tool(tool: &str) -> bool {
    SHELL_TOOLS.contains(&tool)
}

/// `ClaudeSandboxState`: `None` when the sandbox is available, else the reason.
type SandboxState = Option<String>;

fn sandbox_failure(text: &str) -> Option<String> {
    static R: OnceLock<Regex> = OnceLock::new();
    let pattern = R.get_or_init(|| {
        Regex::new(r"Sandbox required but unavailable: ([\s\S]+?)\.? Set sandbox\.failIfUnavailable=false").expect("sandbox pattern")
    });
    pattern.captures(text).and_then(|found| found.get(1)).map(|reason| reason.as_str().trim().to_string())
}

/// `sandboxRefusal(message)`.
fn sandbox_refusal(message: &Value) -> Option<String> {
    if message.get("type").and_then(Value::as_str) != Some("result") {
        return None;
    }
    message.get("errors")?.as_array()?.iter().filter_map(Value::as_str).find_map(sandbox_failure)
}

impl ClaudeAgentClient {
    /// `claudeSandboxState(probe)`: one check of the Claude sandbox per CLI.
    async fn sandbox_state(&self) -> SandboxState {
        if std::env::var(FORCED_STATE_VARIABLE).is_ok_and(|value| value == "unavailable") {
            return Some(format!("{FORCED_STATE_VARIABLE}=unavailable"));
        }
        static STATES: OnceLock<Mutex<HashMap<String, SandboxState>>> = OnceLock::new();
        let states = STATES.get_or_init(Mutex::default);
        let key = format!("{} {}", self.inner.cli.executable, self.inner.cli.version);
        if let Some(known) = states.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).get(&key) {
            return known.clone();
        }
        let state = self.run_sandbox_probe().await;
        tracing::info!(available = state.is_none(), reason = state.as_deref().unwrap_or(""), "Checked the Claude sandbox.");
        states.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).insert(key, state.clone());
        state
    }

    async fn run_sandbox_probe(&self) -> SandboxState {
        let folder = std::env::temp_dir().join(format!("codebot-sandbox-probe-{}", super::new_uuid()));
        if let Err(error) = std::fs::create_dir_all(&folder) {
            return Some(error.to_string());
        }
        let state = self.probe_sandbox_in(&folder).await;
        let _ = std::fs::remove_dir_all(&folder);
        state
    }

    async fn probe_sandbox_in(&self, folder: &Path) -> SandboxState {
        let (options, env) = self.probe_options();
        let J::Obj(entries) = options else { return Some("no probe options".into()) };
        let mut entries: Vec<(String, J)> =
            entries.into_iter().filter(|(key, _)| !matches!(key.as_str(), "cwd" | "settingSources")).collect();
        entries.insert(0, ("cwd".into(), J::Str(folder.to_string_lossy().into_owned())));
        entries.push(("settingSources".into(), J::Arr(Vec::new())));
        entries.push(("tools".into(), J::Arr(Vec::new())));
        entries.push((
            "sandbox".into(),
            J::Obj(vec![("enabled".into(), J::Bool(true)), ("failIfUnavailable".into(), J::Bool(true))]),
        ));
        let spawn = match spawn_plan::plan(&J::Obj(entries), &env) {
            Ok(spawn) => spawn,
            Err(error) => return Some(error),
        };
        let (query, mut outputs) = Query::start(spawn, Launch::Direct);
        let refused = async {
            while let Some(output) = outputs.recv().await {
                match output {
                    QueryOutput::Message(message) => {
                        if let Some(reason) = sandbox_refusal(&message) {
                            return Some(reason);
                        }
                    }
                    QueryOutput::Failed(text) => return sandbox_failure(&text),
                    QueryOutput::Done => return None,
                    _ => {}
                }
            }
            None
        };
        tokio::pin!(refused);
        let ready = query_ready(&query);
        tokio::pin!(ready);
        let sleep = tokio::time::sleep(PROBE_TIMEOUT);
        tokio::pin!(sleep);
        let mut refused_done = false;
        let first: Option<SandboxState> = tokio::select! {
            reason = &mut refused => {
                refused_done = true;
                reason.map(Some)
            }
            ready = &mut ready => ready.then_some(None),
            () = &mut sleep => None,
        };
        let state = match first {
            Some(state) => state,
            None if refused_done => cfg!(windows).then(|| "the check of the sandbox did not finish".to_string()),
            None => {
                let late = tokio::select! {
                    reason = &mut refused => reason,
                    () = &mut sleep => None,
                };
                late.or_else(|| cfg!(windows).then(|| "the check of the sandbox did not finish".to_string()))
            }
        };
        query.close();
        state
    }

    /// `#lockPlan(lock, cwd, configDirectory, environment, plugins)`.
    pub(crate) async fn lock_plan(&self, config: &ThreadConfig) -> Result<Option<LockPlan>, ClaudeFailure> {
        let Some(lock) = config.folder_lock.as_ref().filter(|_| !config.profile_generation).and_then(FolderLock::from_json) else {
            return Ok(None);
        };
        let strict = lock.level == Some(Level::Strict);
        let policy = container::policy();
        let tool = if policy == Policy::Never { None } else { container::find_tool() };
        let forced = policy == Policy::Always && strict;
        let state = if forced { Some("container".to_string()) } else { self.sandbox_state().await };
        let use_container = match (forced, &state) {
            (true, _) => {
                if tool.is_none() {
                    return Err(super::other(super::source_text("error.lock.containerMissing", &[])));
                }
                true
            }
            (false, Some(reason)) if strict => {
                let allowed = policy == Policy::Always || (policy == Policy::Auto && Platform::current() == Platform::Linux);
                if tool.is_none() || !allowed {
                    return Err(super::other(super::source_text("error.lock.claudeStrictNoSandbox", &[("reason", reason.clone())])));
                }
                true
            }
            _ => false,
        };
        let config_directory = self.inner.config_directory().to_string_lossy().into_owned();
        let engine_folder =
            Path::new(&self.inner.cli.executable).parent().map(|folder| folder.to_string_lossy().into_owned()).unwrap_or_default();
        let container = match tool.filter(|_| use_container) {
            Some(tool) => {
                let mut writable = lock.allowed_folders.clone();
                writable.push(config_directory.clone());
                let mut read_only = lock.read_only_folders.clone();
                read_only.push(engine_folder.clone());
                let project = lock.project_id.clone().unwrap_or_else(|| config.cwd.clone());
                let plan = container::plan(&tool, &project, &writable, &read_only, &config.cwd);
                container::ensure(&plan)
                    .await
                    .map_err(|reason| super::other(super::source_text("error.lock.containerFailed", &[("reason", reason)])))?;
                Some(plan)
            }
            None => None,
        };
        let shell = if container.is_some() {
            Shell::Container
        } else if state.is_none() {
            Shell::Sandbox
        } else {
            Shell::Ask
        };
        let skill_folders = vec![Path::new(&config_directory).join("skills").to_string_lossy().into_owned()];
        let sandbox = (shell == Shell::Sandbox).then(|| {
            let env: Vec<(String, String)> = codebot_bridge::process::environment().collect();
            let home = home();
            lock_sandbox(
                &lock,
                &LockSandboxInput { config_directory: &config_directory, engine_folder: Some(&engine_folder), skill_folders: &skill_folders },
                &Facts { platform: Platform::current(), env: &env, home: &home },
                &default_tmpdir(),
            )
        });
        let mut readable_folders = lock.read_only_folders.clone();
        let own = lock.private_temporary_folder.is_some();
        for folder in skill_folders.into_iter().filter(|_| !own) {
            if !readable_folders.contains(&folder) {
                readable_folders.push(folder);
            }
        }
        let gate = LockGate {
            lock,
            cwd: config.cwd.clone(),
            shell,
            config_directory,
            readable_folders,
            session_folder: Mutex::new(None),
        };
        Ok(Some(LockPlan { gate: Arc::new(gate), sandbox, container }))
    }
}

/// `initializationResult()`: true when the query started.
async fn query_ready(query: &Arc<Query>) -> bool {
    query.initialization().await.is_ok()
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    fn gate(root: &Path, shell: Shell, private: bool) -> LockGate {
        let text = |name: &str| root.join(name).display().to_string();
        let mut lock = json!({ "level": "strict", "allowedFolders": [text("workspace")], "excludedFolders": [], "readOnlyFolders": [text("files")] });
        if private {
            lock["privateTemporaryFolder"] = json!(text("private"));
        }
        for name in ["workspace", "private", "files"] {
            std::fs::create_dir_all(root.join(name)).unwrap();
        }
        LockGate {
            lock: FolderLock::from_json(&lock).unwrap(),
            cwd: text("workspace"),
            shell,
            config_directory: text("config"),
            readable_folders: vec![text("files")],
            session_folder: Mutex::new(None),
        }
    }

    fn allowed(gate: &LockGate, tool: &str, input: Value) -> bool {
        matches!(gate.verdict(tool, &input, &gate.cwd), Verdict::Allow)
    }

    #[test]
    fn a_drive_of_the_windows_shell_becomes_a_windows_path() {
        for (told, path) in [("/c/Users/ann/a.txt", r"C:\Users/ann/a.txt"), ("/cygdrive/d", r"D:\"), ("\\e\\x", r"E:\x")] {
            assert_eq!(drive_path(told).as_deref(), Some(path));
        }
        for other in ["/code/a.txt", "c/a.txt", "/cygdrive/data/x", "C:/x"] {
            assert_eq!(drive_path(other), None, "{other}");
        }
    }

    #[test]
    fn the_agent_of_a_member_reads_and_writes_only_its_own_folders() {
        let place = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(place.path()).unwrap();
        let gate = gate(&root, Shell::Sandbox, true);
        std::fs::write(root.join("owner.txt"), "secret").unwrap();
        std::os::unix::fs::symlink(root.join("owner.txt"), root.join("workspace/link")).unwrap();
        let path = |name: &str| root.join(name).display().to_string();
        for own in ["workspace/a.txt", "private/a.txt"] {
            assert!(allowed(&gate, "Write", json!({ "file_path": path(own), "content": "" })), "{own}");
            assert!(allowed(&gate, "Read", json!({ "file_path": path(own) })), "{own}");
        }
        assert!(allowed(&gate, "Read", json!({ "file_path": path("files/a.txt") })));
        assert!(!allowed(&gate, "Write", json!({ "file_path": path("files/a.txt"), "content": "" })));
        for other in [path("owner.txt"), path("workspace/link"), "/tmp/other.txt".to_string(), path("config/skills/a/SKILL.md")] {
            assert!(!allowed(&gate, "Read", json!({ "file_path": other })), "{other}");
            assert!(!allowed(&gate, "Write", json!({ "file_path": other, "content": "" })), "{other}");
            assert!(!allowed(&gate, "Edit", json!({ "file_path": other, "old_string": "a", "new_string": "b" })), "{other}");
        }
        assert!(allowed(&gate, "Bash", json!({ "command": "ls" })));
        assert!(!allowed(&gate, "Bash", json!({ "command": "ls", "dangerouslyDisableSandbox": true })));
    }

    #[test]
    fn without_a_sandbox_the_agent_of_a_member_runs_no_command() {
        let place = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(place.path()).unwrap();
        let command = json!({ "command": "ls" });
        assert!(matches!(gate(&root, Shell::Ask, true).verdict("Bash", &command, "/"), Verdict::Deny(_)));
        assert!(matches!(gate(&root, Shell::Ask, false).verdict("Bash", &command, "/"), Verdict::Ask));
    }
}
