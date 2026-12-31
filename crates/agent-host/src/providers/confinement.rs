//! The confined provider process of a Workspace only agent: port of `src/backend/process-confinement.ts` and the
//! parts of `src/backend/lock/strict-confinement.ts` that it uses. On macOS the CLI runs under `sandbox-exec` with a
//! Seatbelt profile; on Linux under bubblewrap. Writes are possible only in the agent's folders, the temporary folders
//! and the provider's own state folders; the excluded folders, the provider settings and the project settings files of
//! each root are read-only. A Strict folder lock also hides the home area and the external volumes from reads.
//!
//! Owner: AGENT-PROV.
use crate::engine_routes::workspace as folders;
use crate::host::AgentHost;
use crate::texts::{Param, text, text_with};
use codebot_claude::container::Policy;
use codebot_claude::launch::ContainerPlan;
use codebot_claude::lock::{Facts, Platform, shared_temporary_folders, strict_hidden_folders, temporary_paths};
use codebot_providers::process::SpawnTarget;
use serde_json::Value;
use std::path::{Path, PathBuf};

const SANDBOX_EXEC: &str = "/usr/bin/sandbox-exec";

/// `ProcessConfinement`: the folders of one agent.
#[derive(Debug, Clone, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ProcessConfinement {
    pub writable_roots: Vec<String>,
    pub excluded_folders: Vec<String>,
    /// `lockLevel === "strict"`.
    pub strict: bool,
    pub readable_folders: Vec<String>,
    /// The project's lock container (`container`): the process starts in it with `exec`.
    #[serde(skip)]
    pub container: Option<ContainerPlan>,
    pub private_temporary_folder: Option<String>,
}

fn strings(value: Option<&Value>) -> Vec<String> {
    value.and_then(Value::as_array).into_iter().flatten().filter_map(Value::as_str).filter(|text| !text.is_empty()).map(str::to_string).collect()
}

impl ProcessConfinement {
    /// The folders of `agent`, without a container: `workspaceWritableRoots`, `workspaceExcludedFolders` and the level
    /// and read-only folders of its folder lock.
    pub fn of_agent(host: &AgentHost, agent: &Value, shared_root: &Value) -> Self {
        let lock = folders::agent_folder_lock(host, agent, shared_root).unwrap_or(Value::Null);
        ProcessConfinement {
            writable_roots: strings(Some(&Value::Array(folders::workspace_writable_roots(host, agent, shared_root)))),
            excluded_folders: strings(Some(&Value::Array(folders::workspace_excluded_folders(host, agent)))),
            strict: lock["level"] == "strict",
            readable_folders: strings(lock.get("readOnlyFolders")),
            container: None,
            private_temporary_folder: lock["privateTemporaryFolder"].as_str().map(str::to_string),
        }
    }

    /// The part of `#confinedKey` that this confinement gives.
    pub fn key(&self) -> String {
        format!(
            "{:?}|{:?}|{:?}|{}|{}",
            self.private_temporary_folder,
            self.writable_roots,
            self.excluded_folders,
            self.strict,
            self.container.as_ref().map(|container| container.name.as_str()).unwrap_or_default()
        )
    }
}

/// `workspaceEnforcement` of a provider.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Enforcement {
    ToolSandbox,
    CommandSandbox,
    ConfinedProcess,
}

impl Enforcement {
    pub fn of(provider: &str) -> Self {
        match provider {
            "claude" => Enforcement::ToolSandbox,
            "codex" => Enforcement::CommandSandbox,
            _ => Enforcement::ConfinedProcess,
        }
    }
}

/// `LockRefusal`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LockRefusal {
    ClaudeStrictNoSandbox,
    CodexStrictNeedsContainer,
    ProviderNeedsMacOrLinux,
    ProviderToolMissingBubblewrap,
    ContainerMissing,
}

/// `LockStrategy`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LockStrategy {
    Native,
    Container,
    Refuse(LockRefusal),
}

/// `LockFacts`.
pub struct LockFacts {
    pub strict: bool,
    pub enforcement: Enforcement,
    pub platform: Platform,
    pub bubblewrap: bool,
    pub seatbelt: bool,
    pub container_tool: bool,
    pub policy: Policy,
    pub claude_sandbox: Option<bool>,
}

/// `lockStrategy(facts)` (`src/backend/lock/lock-strategy.ts`).
pub fn lock_strategy(facts: &LockFacts) -> LockStrategy {
    let container = facts.container_tool
        && (facts.policy == Policy::Always || (facts.policy == Policy::Auto && facts.platform == Platform::Linux));
    let container_or = |reason| if container { LockStrategy::Container } else { LockStrategy::Refuse(reason) };
    if facts.strict && facts.policy == Policy::Always && facts.enforcement != Enforcement::ConfinedProcess {
        return container_or(LockRefusal::ContainerMissing);
    }
    match facts.enforcement {
        Enforcement::ToolSandbox => {
            if !facts.strict || facts.claude_sandbox != Some(false) {
                return LockStrategy::Native;
            }
            container_or(LockRefusal::ClaudeStrictNoSandbox)
        }
        Enforcement::CommandSandbox => {
            if !facts.strict {
                return LockStrategy::Native;
            }
            container_or(LockRefusal::CodexStrictNeedsContainer)
        }
        Enforcement::ConfinedProcess => match facts.platform {
            Platform::Darwin if facts.seatbelt => LockStrategy::Native,
            Platform::Darwin => LockStrategy::Refuse(LockRefusal::ProviderNeedsMacOrLinux),
            Platform::Linux if facts.bubblewrap => LockStrategy::Native,
            Platform::Linux => LockStrategy::Refuse(LockRefusal::ProviderToolMissingBubblewrap),
            Platform::Windows => LockStrategy::Refuse(LockRefusal::ProviderNeedsMacOrLinux),
        },
    }
}

/// The facts of this computer for `provider` (`providerLock` of `src/backend/lock/lock-runtime.ts`), and the container
/// tool that it found.
pub fn lock_facts(provider: &str, strict: bool) -> (LockFacts, Option<String>) {
    let enforcement = Enforcement::of(provider);
    let policy = codebot_claude::container::policy();
    let tool = if enforcement == Enforcement::CommandSandbox { None } else { codebot_claude::container::find_tool() };
    let platform = platform();
    let facts = LockFacts {
        strict,
        enforcement,
        platform,
        bubblewrap: platform == Platform::Linux && find_bubblewrap().is_some(),
        seatbelt: platform == Platform::Darwin && Path::new(SANDBOX_EXEC).exists(),
        container_tool: tool.is_some(),
        policy,
        claude_sandbox: None,
    };
    (facts, tool)
}

/// `lockRefusalMessage(reason, provider, level)`.
pub fn lock_refusal_message(reason: LockRefusal, provider_name: &str, level: &str) -> String {
    let label = match level {
        "strict" => "Strict",
        "edit" => "Edit",
        _ => "Normal",
    };
    match reason {
        LockRefusal::ContainerMissing => text("error.lock.containerMissing"),
        LockRefusal::ClaudeStrictNoSandbox => text("error.lock.claudeNoSandboxStrict"),
        LockRefusal::CodexStrictNeedsContainer => text("error.lock.codexStrictNeedsSandbox"),
        LockRefusal::ProviderToolMissingBubblewrap => text_with(
            "error.lock.providerToolMissing",
            &[("level", Param::Text(label)), ("tool", Param::Text("bubblewrap (bwrap)"))],
        ),
        LockRefusal::ProviderNeedsMacOrLinux => text_with(
            "error.lock.providerNeedsMacOrLinux",
            &[("provider", Param::Text(provider_name)), ("level", Param::Text(label))],
        ),
    }
}

/// `ProviderStatePaths`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct StatePaths {
    pub writable: Vec<String>,
    pub readable: Vec<String>,
    pub sign_in_files: Vec<String>,
    pub protected: Vec<String>,
    /// `protectedInProjects`: `(folders, names)`.
    pub protected_in_projects: Option<(Vec<String>, Vec<String>)>,
    pub writable_contents: Vec<String>,
    pub lock_folders: Vec<String>,
    pub lock_files_in: Vec<String>,
}

/// The variables that the state paths read: `extra` (the agent or account environment, the last value wins), then the
/// app's own environment. An empty or blank value counts as unset (`env.NAME?.trim() || default`).
pub struct Env<'a>(pub &'a [(String, String)]);

impl Env<'_> {
    pub(super) fn var(&self, name: &str) -> Option<String> {
        self.0
            .iter()
            .rev()
            .find(|(key, _)| key == name)
            .map(|(_, value)| value.clone())
            .or_else(|| std::env::var(name).ok())
            .map(|value| value.trim().to_string())
            .filter(|value| !value.is_empty())
    }
}

fn home() -> String {
    std::env::home_dir().map(|home| home.to_string_lossy().into_owned()).unwrap_or_default()
}

fn join(base: &str, name: &str) -> String {
    Path::new(base).join(name).to_string_lossy().into_owned()
}

fn unique(values: Vec<String>) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for value in values {
        if !out.contains(&value) {
            out.push(value);
        }
    }
    out
}

fn tmpdir() -> String {
    codebot_claude::lock::default_tmpdir()
}

fn in_each(root: &str, names: &[&str]) -> Vec<String> {
    names.iter().map(|name| join(root, name)).collect()
}

/// `grokHomeDirectory(env)`.
pub fn grok_home(env: &Env<'_>) -> String {
    env.var("GROK_HOME").unwrap_or_else(|| join(&home(), ".grok"))
}

/// `grokStatePaths(env)`.
pub fn grok_state_paths(env: &Env<'_>) -> StatePaths {
    let grok = grok_home(env);
    StatePaths {
        writable: vec![grok.clone()],
        protected: in_each(
            &grok,
            &[
                "config.toml",
                "managed_config.toml",
                "sandbox.toml",
                "trusted_folders.toml",
                "hooks",
                "hooks-paths",
                "installed-plugins",
                "marketplace-cache",
                "skills",
                "commands",
                "agents",
                "bin",
                "bundled",
            ],
        ),
        ..StatePaths::default()
    }
}

/// `antigravityStatePaths(env)`.
pub fn antigravity_state_paths(env: &Env<'_>) -> StatePaths {
    let gemini = env.var("GEMINI_HOME").unwrap_or_else(|| join(&home(), ".gemini"));
    let acp = join(&gemini, "antigravity-acp");
    StatePaths {
        writable: vec![acp.clone(), join(&gemini, "artifacts"), join(&join(&gemini, "config"), "projects")],
        protected: vec![join(&acp, "settings.json"), join(&acp, "trusted_workspaces.json")],
        ..StatePaths::default()
    }
}

fn cursor_confined_cache() -> String {
    join(&tmpdir(), "codebot-confined-cursor-cache")
}

fn cursor_confined_config(home: &str) -> String {
    join(&join(home, ".cursor"), "codebot-confined")
}

/// `cursorConfinedEnv()`.
pub fn cursor_confined_env() -> Vec<(String, String)> {
    vec![
        ("CURSOR_CONFIG_DIR".into(), cursor_confined_config(&home())),
        ("NODE_COMPILE_CACHE".into(), cursor_confined_cache()),
    ]
}

/// `keychainLockFiles()`: the lock file of the macOS keychain, which a CLI with a keychain sign-in writes.
fn keychain_lock_files() -> Vec<String> {
    if !cfg!(target_os = "macos") {
        return Vec::new();
    }
    static FILE: std::sync::OnceLock<Option<String>> = std::sync::OnceLock::new();
    let file = FILE.get_or_init(|| {
        let output = std::process::Command::new("/usr/bin/getconf").arg("DARWIN_USER_CACHE_DIR").output().ok()?;
        let cache = String::from_utf8_lossy(&output.stdout).trim().to_string();
        if cache.is_empty() {
            return None;
        }
        Some(join(&join(&cache, "mds"), "mds.lock"))
    });
    let Some(file) = file.clone() else { return Vec::new() };
    if let Some(parent) = Path::new(&file).parent() {
        make_private_folder(parent);
    }
    let _ = std::fs::OpenOptions::new().create(true).append(true).open(&file);
    vec![file]
}

/// `cursorStatePaths(env)`.
pub fn cursor_state_paths(env: &Env<'_>) -> StatePaths {
    let home = home();
    let user_config = env
        .var("CURSOR_CONFIG_DIR")
        .or_else(|| env.var("XDG_CONFIG_HOME").map(|config| join(&config, "cursor")))
        .unwrap_or_else(|| join(&home, ".cursor"));
    let data = env.var("CURSOR_DATA_DIR").unwrap_or_else(|| join(&home, ".cursor"));
    let fixed = join(&home, ".cursor");
    let settings = [
        "cli-config.json",
        "permissions.json",
        "acp-config.json",
        "mcp.json",
        "hooks.json",
        "sandbox.json",
        "argv.json",
        "extensions",
        "plugins",
        "skills",
        "skills-cursor",
        "agents",
        "commands",
        "rules",
    ];
    StatePaths {
        writable: unique(vec![cursor_confined_config(&home), data.clone(), fixed.clone(), cursor_confined_cache()]),
        writable_contents: keychain_lock_files(),
        protected: unique([user_config, data.clone(), fixed.clone()].iter().flat_map(|root| in_each(root, &settings)).collect()),
        protected_in_projects: Some((
            unique(vec![join(&data, "projects"), join(&fixed, "projects")]),
            vec![".workspace-trusted".into(), "mcp-approvals.json".into()],
        )),
        ..StatePaths::default()
    }
}

/// `kimiStatePaths(env)` (the Python Kimi CLI).
pub fn kimi_state_paths(env: &Env<'_>) -> StatePaths {
    let kimi = env.var("KIMI_SHARE_DIR").unwrap_or_else(|| join(&home(), ".kimi"));
    StatePaths {
        writable: unique(vec![kimi.clone(), join(&join(&home(), ".kimi"), "plans")]),
        protected: in_each(&kimi, &["config.toml", "config.json", "mcp.json", "plugins", "skills", "bin"]),
        ..StatePaths::default()
    }
}

/// `kimiCodeStatePaths(env)` (Kimi Code).
pub fn kimi_code_state_paths(env: &Env<'_>) -> StatePaths {
    let kimi = env.var("KIMI_CODE_HOME").unwrap_or_else(|| join(&home(), ".kimi-code"));
    StatePaths {
        writable: vec![kimi.clone()],
        protected: in_each(
            &kimi,
            &["config.toml", "mcp.json", "AGENTS.md", "agents", "plugins", "skills", "bin", "tui.toml", "themes"],
        ),
        ..StatePaths::default()
    }
}

/// `piAgentDirectory(env)`.
pub fn pi_agent_directory(env: &Env<'_>) -> String {
    env.var("PI_CODING_AGENT_DIR").unwrap_or_else(|| join(&join(&home(), ".pi"), "agent"))
}

/// `piStatePaths(env)`.
pub fn pi_state_paths(env: &Env<'_>) -> StatePaths {
    let agent = pi_agent_directory(env);
    let lock_folders: Vec<String> = ["auth.json", "settings.json", "trust.json", "models-store.json"]
        .iter()
        .map(|name| join(&agent, &format!("{name}.lock")))
        .collect();
    StatePaths {
        writable: vec![join(&agent, "sessions")],
        readable: ["models.json", "settings.json"].iter().map(|name| join(&agent, name)).chain(lock_folders.clone()).collect(),
        sign_in_files: vec![join(&agent, "auth.json")],
        lock_folders,
        ..StatePaths::default()
    }
}

/// The `confine` of `piClient`: the state folders, and an empty `auth.json` so that Pi's lock of it works.
pub fn prepare_pi(env: &Env<'_>) -> StatePaths {
    let paths = pi_state_paths(env);
    for path in &paths.writable {
        make_private_folder(Path::new(path));
    }
    let auth = Path::new(&pi_agent_directory(env)).join("auth.json");
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    if let Ok(mut file) = options.open(&auth) {
        use std::io::Write;
        let _ = file.write_all(b"{}");
    }
    paths
}

/// `museStatePaths(env)`.
pub fn muse_state_paths(env: &Env<'_>) -> StatePaths {
    let data = env.var("XDG_DATA_HOME").unwrap_or_else(|| join(&join(&home(), ".local"), "share"));
    let root = join(&data, "muse");
    let mut writable = vec![join(&root, "sessions"), join(&root, "logs")];
    writable.extend(["", "-wal", "-shm", "-journal"].iter().map(|suffix| join(&root, &format!("session-index.db{suffix}"))));
    StatePaths { writable, ..StatePaths::default() }
}

/// The `confine` of the Muse driver: the state folders.
pub fn prepare_muse(env: &Env<'_>) -> StatePaths {
    let paths = muse_state_paths(env);
    for path in &paths.writable {
        let file = Path::new(path);
        let is_index = file.file_name().is_some_and(|name| name.to_string_lossy().starts_with("session-index.db"));
        make_private_folder(if is_index { file.parent().unwrap_or(file) } else { file });
    }
    paths
}

fn opencode_confined_cache() -> String {
    join(&tmpdir(), "codebot-confined-cache")
}

/// `openCodeDataDirectory(env)`.
pub fn opencode_data_directory(env: &Env<'_>) -> String {
    join(&env.var("XDG_DATA_HOME").unwrap_or_else(|| join(&join(&home(), ".local"), "share")), "opencode")
}

/// `openCodeStatePaths(env)`.
pub fn opencode_state_paths(env: &Env<'_>) -> StatePaths {
    StatePaths {
        writable: vec![
            opencode_data_directory(env),
            join(&env.var("XDG_STATE_HOME").unwrap_or_else(|| join(&join(&home(), ".local"), "state")), "opencode"),
            opencode_confined_cache(),
        ],
        ..StatePaths::default()
    }
}

/// `OPENCODE_CONFINED_ENV`.
pub fn opencode_confined_env() -> Vec<(String, String)> {
    let cache = opencode_confined_cache();
    let npm = join(&cache, "npm-cache");
    vec![("XDG_CACHE_HOME".into(), cache), ("npm_config_cache".into(), npm.clone()), ("NPM_CONFIG_CACHE".into(), npm)]
}

/// `clineStatePaths(env)`.
pub fn cline_state_paths(env: &Env<'_>) -> StatePaths {
    let cline = env.var("CLINE_DIR").unwrap_or_else(|| join(&home(), ".cline"));
    let data = env.var("CLINE_DATA_DIR").unwrap_or_else(|| join(&cline, "data"));
    let db = env.var("CLINE_DB_DATA_DIR").unwrap_or_else(|| join(&data, "db"));
    let connectors = env.var("CLINE_CONNECTOR_DATA_DIR").unwrap_or_else(|| join(&data, "connectors"));
    let databases = [
        env.var("CLINE_CONNECTORS_DB_PATH").unwrap_or_else(|| join(&db, "connectors.db")),
        env.var("CLINE_CRON_DB_PATH").unwrap_or_else(|| join(&db, "cron.db")),
        env.var("CLINE_TASKS_DB_PATH").unwrap_or_else(|| join(&db, "tasks.db")),
    ];
    let settings = join(&data, "settings");
    let mut protected = vec![
        env.var("CLINE_GLOBAL_SETTINGS_PATH").unwrap_or_else(|| join(&settings, "global-settings.json")),
        env.var("CLINE_MCP_SETTINGS_PATH").unwrap_or_else(|| join(&settings, "cline_mcp_settings.json")),
        connectors.clone(),
        env.var("CLINE_CONNECTOR_SETTINGS_PATH").unwrap_or_else(|| join(&connectors, "settings.json")),
    ];
    for file in databases {
        for suffix in ["", "-wal", "-shm", "-journal"] {
            protected.push(format!("{file}{suffix}"));
        }
    }
    StatePaths {
        writable: unique(vec![data.clone(), db, env.var("CLINE_SESSION_DATA_DIR").unwrap_or_else(|| join(&data, "sessions"))]),
        protected: unique(protected),
        ..StatePaths::default()
    }
}

fn hermes_configured_home(env: &Env<'_>) -> String {
    match env.var("HERMES_HOME") {
        Some(configured) if configured == "~" => home(),
        Some(configured) if configured.starts_with("~/") => join(&home(), &configured[2..]),
        Some(configured) => configured,
        None if cfg!(windows) => {
            join(&env.var("LOCALAPPDATA").unwrap_or_else(|| join(&join(&home(), "AppData"), "Local")), "hermes")
        }
        None => join(&home(), ".hermes"),
    }
}

fn is_hermes_profile(path: &str) -> bool {
    Path::new(path).parent().and_then(Path::file_name).is_some_and(|name| name == "profiles")
}

fn hermes_active_profile(root: &str) -> String {
    let Ok(text) = std::fs::read_to_string(Path::new(root).join("active_profile")) else { return root.to_string() };
    let name = text.trim_start_matches('\u{feff}').trim().to_lowercase();
    let valid = !name.is_empty()
        && name.len() <= 64
        && name.chars().next().is_some_and(|first| first.is_ascii_lowercase() || first.is_ascii_digit())
        && name.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_' || c == '-');
    if name == "default" || !valid {
        return root.to_string();
    }
    let profile = join(&join(root, "profiles"), &name);
    if Path::new(&profile).exists() { profile } else { root.to_string() }
}

/// `hermesHome(env)`: the configured home, or its active profile.
pub fn hermes_home(env: &Env<'_>) -> String {
    let root = hermes_configured_home(env);
    if is_hermes_profile(&root) { root } else { hermes_active_profile(&root) }
}

fn hermes_install_states(env: &Env<'_>) -> String {
    let configured = hermes_configured_home(env);
    let base = if is_hermes_profile(&configured) {
        Path::new(&configured)
            .parent()
            .and_then(Path::parent)
            .map(|path| path.to_string_lossy().into_owned())
            .unwrap_or(configured)
    } else {
        configured
    };
    join(&base, "installs")
}

/// `hermesStatePaths(env)`.
pub fn hermes_state_paths(env: &Env<'_>) -> StatePaths {
    let root = hermes_home(env);
    StatePaths {
        writable: vec![root.clone()],
        protected: in_each(
            &root,
            &[
                "hermes-agent",
                "hermes-setup",
                "config.yaml",
                ".env",
                "SOUL.md",
                "skills",
                "skill-bundles",
                "hooks",
                "cron",
                "scripts",
                "plugins",
                "desktop-plugins",
                "relay-plugins.toml",
                "profiles",
                "active_profile",
                "pairing",
                "platforms",
                "installs",
                "bootstrap-cache",
                "tools",
            ],
        ),
        lock_files_in: vec![hermes_install_states(env)],
        ..StatePaths::default()
    }
}

/// `confineHermesTarget`: the Hermes home exists before the confined start.
pub fn prepare_hermes(env: &Env<'_>) -> StatePaths {
    make_private_folder(Path::new(&hermes_home(env)));
    hermes_state_paths(env)
}

/// `mistralHomeDirectory(env)`.
pub fn mistral_home(env: &Env<'_>) -> String {
    env.var("VIBE_HOME").unwrap_or_else(|| join(&home(), ".vibe"))
}

fn write_new_private_file(path: &Path, content: &str) {
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    if let Ok(mut file) = options.open(path) {
        use std::io::Write;
        let _ = file.write_all(content.as_bytes());
    }
}

/// `mistralStatePaths(env)`, with `makeMistralTrustedFolders`.
pub fn mistral_state_paths(env: &Env<'_>) -> StatePaths {
    let vibe = mistral_home(env);
    make_private_folder(Path::new(&vibe));
    write_new_private_file(&Path::new(&vibe).join("trusted_folders.toml"), "trusted = []\nuntrusted = []\n");
    StatePaths {
        writable: vec![vibe.clone()],
        writable_contents: keychain_lock_files(),
        protected: in_each(
            &vibe,
            &[
                "config.toml",
                ".env",
                "trusted_folders.toml",
                "hooks.toml",
                "AGENTS.md",
                "tools",
                "skills",
                "skills.toml",
                "skills-registry-cache",
                "agents",
                "prompts",
                "plugins",
                "projects.toml",
                "local_projects.toml",
                "managed_config_cache.json",
                "model_catalog_cache.json",
                "connector_bootstrap_cache.json",
            ],
        ),
        ..StatePaths::default()
    }
}

/// `devinDataDirectory(env)`.
pub fn devin_data_directory(env: &Env<'_>) -> String {
    join(&env.var("XDG_DATA_HOME").unwrap_or_else(|| join(&join(&home(), ".local"), "share")), "devin")
}

/// `devinStatePaths(env)`.
pub fn devin_state_paths(env: &Env<'_>) -> StatePaths {
    let data = devin_data_directory(env);
    StatePaths {
        writable: vec![
            join(&data, "cli"),
            join(&data, "mcp"),
            join(&env.var("XDG_CACHE_HOME").unwrap_or_else(|| join(&home(), ".cache")), "devin"),
            join(&join(&home(), ".devin"), "plans"),
        ],
        protected: vec![join(&join(&data, "cli"), "plugins")],
        ..StatePaths::default()
    }
}

/// `copilotHomeDirectory(env)`.
pub fn copilot_home(env: &Env<'_>) -> String {
    env.var("COPILOT_HOME").unwrap_or_else(|| join(&home(), ".copilot"))
}

fn copilot_confined_cache() -> String {
    join(&tmpdir(), "codebot-confined-copilot-cache")
}

/// `COPILOT_CONFINED_ENV`.
pub fn copilot_confined_env() -> Vec<(String, String)> {
    let cache = copilot_confined_cache();
    vec![("COPILOT_PKG_CACHE_HOME".into(), join(&cache, "pkg")), ("COPILOT_CACHE_HOME".into(), cache)]
}

/// `copilotStatePaths(env)`, with `makeCopilotConfig`.
pub fn copilot_state_paths(env: &Env<'_>) -> StatePaths {
    let copilot = copilot_home(env);
    make_private_folder(Path::new(&copilot));
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_millis() as i64;
    let first_launch = serde_json::json!({ "firstLaunchAt": codebot_runtime::turn_lifecycle::util::iso(now) });
    let content = format!("{}\n", serde_json::to_string_pretty(&first_launch).unwrap_or_else(|_| "{}".into()));
    write_new_private_file(&Path::new(&copilot).join("config.json"), &content);
    StatePaths {
        writable: vec![copilot.clone(), copilot_confined_cache()],
        writable_contents: keychain_lock_files(),
        protected: in_each(
            &copilot,
            &[
                "config.json",
                "config",
                "settings.json",
                "mcp-config.json",
                "lsp-config.json",
                "permissions-config.json",
                "mcp-oauth-config",
                "mcp-oauth-config.json",
                "copilot-instructions.md",
                "instructions",
                "hooks",
                "skills",
                "agents",
                "plugins",
                "installed-plugins",
                "extensions",
                "pkg",
            ],
        ),
        ..StatePaths::default()
    }
}

/// `confineWithState`: the writable folders exist before the confined start.
pub fn with_state_folders(paths: StatePaths) -> StatePaths {
    for folder in &paths.writable {
        make_private_folder(Path::new(folder));
    }
    paths
}

/// `customAgentStatePaths()`.
pub fn custom_agent_state_paths() -> StatePaths {
    StatePaths::default()
}

pub fn make_private_folder(path: &Path) {
    let mut builder = std::fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    let _ = builder.create(path);
}

/// `PROJECT_SETTINGS`: the settings files and folders of the providers in a project, which a confined agent may not
/// change.
const PROJECT_SETTINGS: [&str; 27] = [
    ".claude",
    ".codex",
    ".grok",
    ".opencode",
    "opencode.json",
    "opencode.jsonc",
    ".cursor",
    ".cline",
    ".clinerules",
    ".kimi",
    ".kimi-code",
    ".vibe",
    ".devin",
    ".windsurf",
    ".pi",
    ".muse",
    ".gemini",
    ".agents",
    ".agent",
    "_agents",
    "_agent",
    ".mcp.json",
    ".github/mcp.json",
    ".github/copilot",
    ".github/hooks",
    ".github/skills",
    ".github/agents",
];

fn platform() -> Platform {
    Platform::current()
}

/// `canConfineProcesses()`: macOS with `sandbox-exec`, or Linux with a working bubblewrap.
pub fn can_confine() -> bool {
    match platform() {
        Platform::Darwin => Path::new(SANDBOX_EXEC).exists(),
        Platform::Linux => find_bubblewrap().is_some(),
        Platform::Windows => false,
    }
}

/// `findBubblewrap()`.
pub fn find_bubblewrap() -> Option<&'static str> {
    if !cfg!(target_os = "linux") {
        return None;
    }
    static FOUND: std::sync::OnceLock<Option<&'static str>> = std::sync::OnceLock::new();
    *FOUND.get_or_init(|| {
        ["/usr/bin/bwrap", "/usr/local/bin/bwrap", "/bin/bwrap"].into_iter().find(|candidate| {
            Path::new(candidate).exists()
                // No console flag: Linux only.
                && std::process::Command::new(candidate)
                    .args(["--ro-bind", "/", "/", "--", "true"])
                    .stdin(std::process::Stdio::null())
                    .stdout(std::process::Stdio::null())
                    .stderr(std::process::Stdio::null())
                    .status()
                    .is_ok_and(|status| status.success())
        })
    })
}

/// `confineSpawnTarget(target, confinement, state)`.
pub fn confine_spawn_target(target: SpawnTarget, confinement: &ProcessConfinement, state: &StatePaths) -> Result<SpawnTarget, String> {
    let mut writable = confinement.writable_roots.clone();
    writable.extend(state.writable.iter().cloned());
    match &confinement.private_temporary_folder {
        Some(private) => writable.push(private.clone()),
        None => writable.extend(temporary_paths(platform(), &tmpdir())),
    }
    let mut readable = confinement.readable_folders.clone();
    let sign_in_files: &[String] = if confinement.private_temporary_folder.is_none() { &state.sign_in_files } else { &[] };
    if confinement.private_temporary_folder.is_none() {
        readable.extend(state.readable.iter().chain(sign_in_files).cloned());
    }
    let excluded = &confinement.excluded_folders;
    let mut protected = state.protected.clone();
    protected.extend(excluded.iter().cloned());
    protected.extend(confinement.writable_roots.iter().flat_map(|root| in_each(root, &PROJECT_SETTINGS)));
    let mut held = excluded.clone();
    held.extend(confinement.writable_roots.iter().flat_map(|root| {
        PROJECT_SETTINGS.iter().filter(|name| name.contains('/')).map(|name| join(root, name)).collect::<Vec<_>>()
    }));
    if let Some(container) = &confinement.container {
        let inner = codebot_claude::launch::SpawnTarget { command: target.command, args: target.args, windows_verbatim: false };
        let names: Vec<String> = std::env::vars_os().filter_map(|(name, _)| name.into_string().ok()).collect();
        let exec = codebot_claude::launch::container_exec_target(container, &inner, None, &names);
        return Ok(SpawnTarget { command: exec.command, args: exec.args, windows_verbatim: false });
    }
    match platform() {
        Platform::Linux => {
            let program = find_bubblewrap().ok_or_else(|| unavailable("bubblewrap (bwrap)"))?;
            readable.extend(strict_readable_folders(&target.command));
            writable.extend(sign_in_files.iter().cloned());
            let args = bubblewrap_args(&target, &writable, &protected, &readable, confinement.strict, &home());
            Ok(SpawnTarget { command: program.to_string(), args, windows_verbatim: false })
        }
        Platform::Darwin => {
            if !Path::new(SANDBOX_EXEC).exists() {
                return Err(unavailable("macOS sandbox-exec"));
            }
            let mut read_rules = if confinement.strict { strict_read_rules(&target, &writable, &readable, confinement) } else { Vec::new() };
            if confinement.private_temporary_folder.is_some() {
                read_rules.extend(isolation_rules(&writable));
            }
            let profile = seatbelt_profile(&writable, &protected, state, sign_in_files, &held, &read_rules);
            let mut args = vec!["-p".to_string(), profile];
            if let Some(private) = &confinement.private_temporary_folder {
                args.extend(["/usr/bin/env".to_string(), format!("TMPDIR={private}"), "GIT_CONFIG_GLOBAL=/dev/null".to_string()]);
            }
            args.push(target.command);
            args.extend(target.args);
            Ok(SpawnTarget { command: SANDBOX_EXEC.to_string(), args, windows_verbatim: false })
        }
        Platform::Windows => Err(text("error.agent.workspaceOnlyMacOnly")),
    }
}

fn unavailable(tool: &str) -> String {
    text_with("error.agent.workspaceOnlyToolMissing", &[("tool", Param::Text(tool))])
}

fn facts_env() -> Vec<(String, String)> {
    codebot_bridge::process::environment().collect()
}

/// `strictReadableFolders(command, [])`: the folders of the CLI and of the app that are in a hidden area.
fn strict_readable_folders(command: &str) -> Vec<String> {
    let env = facts_env();
    let home = home();
    let hidden = strict_hidden_folders(&Facts { platform: platform(), env: &env, home: &home });
    let own = std::env::current_exe().map(|path| path.to_string_lossy().into_owned()).unwrap_or_default();
    let programs: Vec<String> = [command.to_string(), own]
        .iter()
        .filter(|program| !program.is_empty())
        .flat_map(|program| {
            let real = std::fs::canonicalize(program).map(|path| path.to_string_lossy().into_owned()).unwrap_or_else(|_| program.clone());
            [parent_of(program), parent_of(&real)]
        })
        .collect();
    unique(programs).into_iter().filter(|folder| hidden.iter().any(|area| is_inside(area, folder))).collect()
}

fn parent_of(path: &str) -> String {
    Path::new(path).parent().map(|parent| parent.to_string_lossy().into_owned()).unwrap_or_else(|| ".".into())
}

fn is_inside(root: &str, target: &str) -> bool {
    Path::new(&resolve(target)).starts_with(resolve(root))
}

fn strict_read_rules(target: &SpawnTarget, writable: &[String], folders: &[String], confinement: &ProcessConfinement) -> Vec<String> {
    let env = facts_env();
    let home = home();
    let mut hidden = strict_hidden_folders(&Facts { platform: platform(), env: &env, home: &home });
    let mut readable = writable.to_vec();
    readable.extend(folders.iter().cloned());
    readable.extend(strict_readable_folders(&target.command));
    if confinement.private_temporary_folder.is_none() {
        return seatbelt_read_rules(&hidden, &readable);
    }
    hidden.extend(shared_temporary_folders(platform(), &tmpdir()));
    let mut rules = seatbelt_read_rules(&hidden, &readable);
    let above: Vec<String> = unique(
        readable
            .iter()
            .flat_map(|path| real_paths(path))
            .flat_map(|path| Path::new(&path).ancestors().map(|folder| folder.to_string_lossy().into_owned()).collect::<Vec<_>>())
            .collect(),
    );
    rules.push(format!(
        "(allow file-read-metadata {})",
        above.iter().map(|path| format!("(literal {})", sbpl(path))).collect::<Vec<_>>().join(" ")
    ));
    rules
}

const ISOLATED_SERVICES: [&str; 12] = [
    "com.apple.pasteboard.1",
    "com.apple.windowserver.active",
    "com.apple.windowserver",
    "com.apple.screencapture.interactive",
    "com.apple.replayd",
    "com.apple.metadata.mds",
    "com.apple.metadata.mds.legacy",
    "com.apple.spotlight.IndexAgent",
    "com.apple.coreservices.appleevents",
    "com.apple.coreservices.launchservicesd",
    "com.apple.lsd.open",
    "com.apple.tccd",
];

fn isolation_rules(writable: &[String]) -> Vec<String> {
    let services: Vec<String> = ISOLATED_SERVICES.iter().map(|name| format!("(global-name {})", sbpl(name))).collect();
    let sockets: Vec<String> = unique(writable.iter().flat_map(|path| real_paths(path)).collect())
        .iter()
        .map(|path| format!("(remote unix-socket (subpath {}))", sbpl(path)))
        .collect();
    vec![
        "(deny lsopen)".into(),
        "(deny appleevent-send)".into(),
        "(deny job-creation)".into(),
        "(deny process-info* (target others))".into(),
        format!("(deny mach-lookup {})", services.join(" ")),
        "(deny network-outbound (remote unix-socket))".into(),
        "(allow network-outbound (remote unix-socket (path-literal \"/private/var/run/mDNSResponder\")))".into(),
        format!("(allow network-outbound {})", sockets.join(" ")),
    ]
}

/// `seatbeltReadRules(hidden, readable)`.
fn seatbelt_read_rules(hidden: &[String], readable: &[String]) -> Vec<String> {
    let denied: Vec<String> =
        unique(hidden.iter().flat_map(|path| real_paths(path)).collect()).iter().map(|path| format!("(subpath {})", sbpl(path))).collect();
    if denied.is_empty() {
        return Vec::new();
    }
    let allowed: Vec<String> =
        unique(readable.iter().flat_map(|path| real_paths(path)).collect()).iter().map(|path| format!("(subpath {})", sbpl(path))).collect();
    let mut rules = vec![format!("(deny file-read* {})", denied.join(" "))];
    if !allowed.is_empty() {
        rules.push(format!("(allow file-read* {})", allowed.join(" ")));
    }
    rules
}

const SYSTEM_FOLDERS: [&str; 9] = ["/usr", "/bin", "/sbin", "/lib", "/lib32", "/lib64", "/etc", "/opt", "/run/systemd/resolve"];

/// `bubblewrapArgs(input)` without the program (it is the command).
fn bubblewrap_args(
    target: &SpawnTarget,
    writable: &[String],
    protected: &[String],
    readable: &[String],
    strict: bool,
    home: &str,
) -> Vec<String> {
    let existing = |paths: &[String]| -> Vec<String> {
        unique(paths.iter().map(|path| resolve(path)).collect()).into_iter().filter(|path| Path::new(path).exists()).collect()
    };
    let writable = existing(writable);
    let protected = existing(protected);
    let readable = existing(readable);
    let mut args: Vec<String> = ["--die-with-parent", "--new-session", "--dev", "/dev", "--proc", "/proc"].map(String::from).to_vec();
    let bind = |args: &mut Vec<String>, flag: &str, paths: &[String]| {
        for path in paths {
            args.extend([flag.to_string(), path.clone(), path.clone()]);
        }
    };
    if !strict {
        args.extend(["--ro-bind", "/", "/"].map(String::from));
        bind(&mut args, "--bind", &writable);
        bind(&mut args, "--ro-bind", &protected);
    } else {
        let system: Vec<String> = SYSTEM_FOLDERS.iter().filter(|path| Path::new(path).exists()).map(|path| path.to_string()).collect();
        bind(&mut args, "--ro-bind", &system);
        args.extend(["--tmpfs", "/tmp"].map(String::from));
        let kept_in_home = writable.iter().chain(&readable).any(|path| is_inside(home, path));
        if kept_in_home {
            args.extend(["--tmpfs".to_string(), home.to_string()]);
        }
        let not_temporary = |paths: &[String]| -> Vec<String> { paths.iter().filter(|path| !is_inside("/tmp", path)).cloned().collect() };
        bind(&mut args, "--ro-bind", &not_temporary(&readable));
        bind(&mut args, "--bind", &not_temporary(&writable));
        bind(&mut args, "--ro-bind", &not_temporary(&protected));
    }
    args.push("--".into());
    args.push(target.command.clone());
    args.extend(target.args.iter().cloned());
    args
}

fn seatbelt_profile(
    writable: &[String],
    protected: &[String],
    state: &StatePaths,
    sign_in_files: &[String],
    held: &[String],
    read_rules: &[String],
) -> String {
    let literal = |path: &String| format!("(literal {})", sbpl(path));
    let writable_real = unique(writable.iter().flat_map(|path| real_paths(path)).collect());
    let allowed: Vec<String> = writable_real.iter().map(|path| format!("(subpath {})", sbpl(path))).collect();
    let holders: Vec<String> = unique(
        held.iter()
            .flat_map(|path| real_paths(path))
            .flat_map(|folder| writable_real.iter().flat_map(move |root| holder_folders(root, &folder)).collect::<Vec<_>>())
            .collect(),
    )
    .iter()
    .map(literal)
    .collect();
    let files: Vec<String> = unique(state.writable_contents.iter().chain(sign_in_files).flat_map(|path| real_paths(path)).collect())
        .iter()
        .map(literal)
        .collect();
    let locks: Vec<String> = unique(state.lock_folders.iter().flat_map(|path| real_paths(path)).collect()).iter().map(literal).collect();
    let lock_files: Vec<String> = unique(state.lock_files_in.iter().flat_map(|path| real_paths(path)).collect())
        .iter()
        .flat_map(|folder| {
            let folder = regex_text(folder);
            [
                format!("(regex {})", sbpl(&format!("^{folder}/(.+/)?\\.[A-Za-z0-9_-]+\\.lock$"))),
                format!("(regex {})", sbpl(&format!("^{folder}/(.+/)?\\.leases(/[^/]+)?$"))),
            ]
        })
        .collect();
    let mut denied: Vec<String> = unique(protected.iter().flat_map(|path| real_paths(path)).collect())
        .iter()
        .map(|path| format!("(literal {0}) (subpath {0})", sbpl(path)))
        .collect();
    if let Some((folders, names)) = &state.protected_in_projects
        && !names.is_empty()
    {
        let names = names.iter().map(|name| regex_text(name)).collect::<Vec<_>>().join("|");
        denied.extend(
            unique(folders.iter().flat_map(|path| real_paths(path)).collect())
                .iter()
                .map(|folder| format!("(regex {})", sbpl(&format!("^{}/(.+/)?({names})(/|$)", regex_text(folder))))),
        );
    }
    let mut lines = vec!["(version 1)".to_string(), "(allow default)".to_string()];
    lines.extend(read_rules.iter().cloned());
    lines.push("(deny file-write*)".into());
    lines.push(format!("(allow file-write* {})", allowed.join(" ")));
    if !files.is_empty() {
        lines.push(format!("(allow file-write-data {})", files.join(" ")));
    }
    if !locks.is_empty() {
        lines.push(format!("(allow file-write* {})", locks.join(" ")));
        lines.push(format!(
            "(deny file-write-create (require-all (require-any {}) (require-not (vnode-type DIRECTORY))))",
            locks.join(" ")
        ));
    }
    lines.push(r#"(allow file-write* (literal "/dev/null") (literal "/dev/zero") (literal "/dev/tty") (literal "/dev/ptmx") (literal "/dev/dtracehelper") (regex #"^/dev/ttys[0-9]+$") (regex #"^/dev/fd/"))"#.into());
    if !denied.is_empty() {
        lines.push(format!("(deny file-write* {})", denied.join(" ")));
    }
    if !lock_files.is_empty() {
        lines.push(format!("(allow file-write* {})", lock_files.join(" ")));
    }
    if !holders.is_empty() {
        lines.push(format!("(deny file-write-unlink file-write-create {})", holders.join(" ")));
    }
    lines.push(String::new());
    lines.join("\n")
}

/// `holderFolders(root, folder)`: the folders between `root` and `folder` (the root too), which may not be removed or
/// made again (a rename would move the read-only folder away).
fn holder_folders(root: &str, folder: &str) -> Vec<String> {
    let mut holders = Vec::new();
    let mut current = PathBuf::from(folder);
    while let Some(parent) = current.parent().map(Path::to_path_buf) {
        if parent == current || !parent.starts_with(root) {
            break;
        }
        holders.push(parent.to_string_lossy().into_owned());
        current = parent;
    }
    holders
}

/// Lexical `path.resolve`.
fn resolve(path: &str) -> String {
    codebot_claude::lock::resolve(path)
}

/// `realPaths(path)`: the path and its real path (of the deepest folder that exists).
fn real_paths(path: &str) -> Vec<String> {
    let absolute = resolve(path);
    let real = resolve_existing(Path::new(&absolute)).to_string_lossy().into_owned();
    unique(vec![absolute, real])
}

fn resolve_existing(path: &Path) -> PathBuf {
    if let Ok(real) = std::fs::canonicalize(path) {
        return real;
    }
    match (path.parent(), path.file_name()) {
        (Some(parent), Some(name)) if parent != path => resolve_existing(parent).join(name),
        _ => path.to_path_buf(),
    }
}

/// `regexText(value)`.
fn regex_text(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for character in value.chars() {
        if ".*+?^${}()|[]\\".contains(character) {
            out.push('\\');
        }
        out.push(character);
    }
    out
}

/// `sbplString(value)`: `JSON.stringify(value)`.
fn sbpl(value: &str) -> String {
    serde_json::to_string(value).unwrap_or_else(|_| "\"\"".into())
}

#[cfg(test)]
mod strategy_tests {
    use super::*;

    #[test]
    fn a_provider_in_a_confined_process_needs_the_sandbox_of_the_computer_and_not_a_container() {
        let facts = |bubblewrap: bool, policy: Policy| LockFacts {
            strict: true,
            enforcement: Enforcement::ConfinedProcess,
            platform: Platform::Linux,
            bubblewrap,
            seatbelt: false,
            container_tool: true,
            policy,
            claude_sandbox: None,
        };
        for policy in [Policy::Auto, Policy::Always] {
            assert_eq!(lock_strategy(&facts(true, policy)), LockStrategy::Native);
            assert_eq!(lock_strategy(&facts(false, policy)), LockStrategy::Refuse(LockRefusal::ProviderToolMissingBubblewrap));
        }
    }
}

#[cfg(all(test, target_os = "macos"))]
mod member_tests {
    use super::*;
    use std::process::Command;

    struct Place {
        _root: tempfile::TempDir,
        workspace: PathBuf,
        outside: PathBuf,
        confinement: ProcessConfinement,
    }

    fn place() -> Place {
        let root = tempfile::tempdir().unwrap();
        let path = std::fs::canonicalize(root.path()).unwrap();
        let (workspace, private, outside) = (path.join("workspace"), path.join("private"), path.join("owner.txt"));
        std::fs::create_dir_all(&workspace).unwrap();
        make_private_folder(&private);
        std::fs::write(&outside, "secret of the owner").unwrap();
        let confinement = ProcessConfinement {
            writable_roots: vec![workspace.display().to_string()],
            strict: true,
            private_temporary_folder: Some(private.display().to_string()),
            ..ProcessConfinement::default()
        };
        Place { _root: root, workspace, outside, confinement }
    }

    fn shell(place: &Place, script: &str) -> (bool, String) {
        let target = SpawnTarget { command: "/bin/sh".into(), args: vec!["-c".into(), script.into()], windows_verbatim: false };
        let confined = confine_spawn_target(target, &place.confinement, &StatePaths::default()).unwrap();
        let output = Command::new(confined.command).args(confined.args).current_dir(&place.workspace).output().unwrap();
        (output.status.success(), format!("{}{}", String::from_utf8_lossy(&output.stdout), String::from_utf8_lossy(&output.stderr)))
    }

    #[test]
    fn the_agent_of_a_member_works_in_its_own_folders() {
        let place = place();
        let (ok, said) = shell(&place, "echo hello > mine.txt && cat mine.txt && echo temporary > \"$TMPDIR/a\" && cat \"$TMPDIR/a\" && pwd");
        assert!(ok && said.contains("hello") && said.contains("temporary"), "{said}");
        let (ok, said) = shell(&place, "git init -q . && git status --short && /usr/bin/curl --version");
        assert!(ok, "{said}");
    }

    #[test]
    fn the_agent_of_a_member_does_not_read_the_files_of_the_owner() {
        let place = place();
        let outside = place.outside.display().to_string();
        std::os::unix::fs::symlink(&place.outside, place.workspace.join("link")).unwrap();
        let attempts = [
            format!("cat '{outside}'"),
            "cat link".to_string(),
            format!("ln '{outside}' hard && cat hard"),
            "ls \"$HOME\"".to_string(),
            "ls /Users/Shared".to_string(),
            "ls /private/tmp".to_string(),
            "ls /Volumes".to_string(),
            format!("echo changed > '{outside}'"),
            "/usr/bin/security find-generic-password -s anything".to_string(),
        ];
        for attempt in attempts {
            let (ok, said) = shell(&place, &attempt);
            assert!(!ok && !said.contains("secret of the owner"), "{attempt}: {said}");
        }
        assert_eq!(std::fs::read_to_string(&place.outside).unwrap(), "secret of the owner");
    }

    #[test]
    fn the_agent_of_a_member_does_not_reach_the_services_of_the_owner() {
        let place = place();
        let socket = place.outside.with_extension("sock");
        let _listener = std::os::unix::net::UnixListener::bind(&socket).unwrap();
        assert!(isolation_rules(&[]).iter().any(|rule| rule.contains("com.apple.pasteboard.1")));
        let connect = format!("/usr/bin/nc -U -w 1 '{}' </dev/null", socket.display());
        assert!(Command::new("/bin/sh").arg("-c").arg(&connect).output().unwrap().status.success());
        assert!(!shell(&place, &connect).0);
    }

    #[test]
    fn an_agent_of_the_owner_renews_the_sign_in_of_its_provider_and_the_agent_of_a_member_does_not_reach_it() {
        let mut place = place();
        let agent = std::env::home_dir().unwrap().join(format!(".codebot-test-{}", uuid::Uuid::new_v4().simple()));
        std::fs::create_dir(&agent).unwrap();
        let sign_in = agent.join("auth.json");
        std::fs::write(&sign_in, "old").unwrap();
        let state = pi_state_paths(&Env(&[("PI_CODING_AGENT_DIR".to_string(), agent.display().to_string())]));
        let run = |confinement: &ProcessConfinement, script: &str| {
            let script = format!("F='{}'; {script}", sign_in.display());
            let target = SpawnTarget { command: "/bin/sh".into(), args: vec!["-c".into(), script], windows_verbatim: false };
            let confined = confine_spawn_target(target, confinement, &state).unwrap();
            Command::new(confined.command).args(confined.args).current_dir(&place.workspace).output().unwrap().status.success()
        };
        let renew = "mkdir \"$F.lock\" && stat \"$F.lock\" && cat \"$F\" && echo new > \"$F\" && rmdir \"$F.lock\"";
        let of_member = run(&place.confinement, "cat \"$F\"") || run(&place.confinement, "echo member > \"$F\"");
        let after_member = std::fs::read_to_string(&sign_in).unwrap();
        place.confinement.private_temporary_folder = None;
        let strict = run(&place.confinement, renew);
        let after_owner = std::fs::read_to_string(&sign_in).unwrap();
        let other_files = run(&place.confinement, "echo x > \"$F.other\"") || run(&place.confinement, "rm -f \"$F\"");
        place.confinement.strict = false;
        let normal = run(&place.confinement, renew);
        std::fs::remove_dir_all(&agent).unwrap();
        assert!(!of_member && after_member == "old");
        assert!(strict && normal && after_owner == "new\n" && !other_files);
    }

    #[test]
    fn the_lock_of_the_owner_does_not_change() {
        let mut place = place();
        place.confinement.private_temporary_folder = None;
        place.confinement.strict = false;
        let (ok, said) = shell(&place, &format!("cat '{}' && ls /private/tmp > /dev/null", place.outside.display()));
        assert!(ok && said.contains("secret of the owner"), "{said}");
    }
}
