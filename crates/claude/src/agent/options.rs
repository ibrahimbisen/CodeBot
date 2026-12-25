use serde_json::{Map, Value, json};
use std::collections::HashSet;
use std::path::{Path, PathBuf};

pub const CLAUDE_EFFORTS: [&str; 5] = ["low", "medium", "high", "xhigh", "max"];
pub const CLAUDE_ULTRACODE_EFFORT: &str = "xhigh";
pub const CLAUDE_NATIVE_SCHEDULING: [&str; 7] =
    ["CronCreate", "CronDelete", "CronList", "ScheduleWakeup", "RemoteTrigger", "Skill(schedule)", "Skill(loop)"];
pub const CLAUDE_DUPLICATE_TOOLS: [&str; 1] = ["ListAgents"];
pub const CLAUDE_WORKFLOW_SKILL: &str = "workflow-authoring";
pub const CLAUDE_WORKFLOW_TOOLS: [&str; 2] = ["Workflow", "Skill(workflow-authoring)"];
pub const CLAUDE_HOST_TOOLS: [&str; 6] = [
    "ReportFindings",
    "DesignSync",
    "PushNotification",
    "Agent(statusline-setup)",
    "Agent(claude-code-guide)",
    "Agent(claude)",
];
pub const CLAUDE_UNFIT_SKILLS: [&str; 12] = [
    "deep-research",
    "design",
    "design-sync",
    "doctor",
    "fewer-permission-prompts",
    "keybindings-help",
    "loop",
    "plugin-authoring",
    "schedule",
    "send-to-project",
    "update-config",
    "workflow-authoring",
];
pub const CLAUDE_NAME_ONLY_SKILLS: [&str; 11] = [
    "batch",
    "claude-api",
    "code-review",
    "dataviz",
    "debug",
    "init",
    "run",
    "run-skill-generator",
    "security-review",
    "simplify",
    "verify",
];
pub const CLAUDE_OTHER_API_VARIABLES: [&str; 8] = [
    "ANTHROPIC_BASE_URL",
    "CLAUDE_CODE_USE_BEDROCK",
    "CLAUDE_CODE_USE_VERTEX",
    "CLAUDE_CODE_USE_FOUNDRY",
    "CLAUDE_CODE_USE_GATEWAY",
    "CLAUDE_CODE_USE_ANTHROPIC_AWS",
    "CLAUDE_CODE_USE_ANTHROPIC_GOOGLE_CLOUD",
    "CLAUDE_CODE_USE_MANTLE",
];
pub const CODEBOT_CLAUDE_CLIENT: [(&str, &str); 4] = [
    ("CLAUDE_AGENT_SDK_CLIENT_APP", "codebot/0.1.0"),
    ("CLAUDE_CODE_ARTIFACT", "0"),
    ("CLAUDE_CODE_ENTRYPOINT", "codebot"),
    ("CLAUDE_CODE_SILENT_TURN_REMINDER", "0"),
];
pub const CLAUDE_TERMINAL_NO_UPDATE_TOOL: &str = "mcp__codebot__routine_no_update";
pub const CLAUDE_TERMINAL_CHANNEL_TOOLS: [&str; 2] = ["mcp__codebot__channel_result", "mcp__codebot__channel_reply"];
pub const CLAUDE_SESSION_TITLE: &str = "CodeBot";
pub const MCP_STDIO_PROBE_TIMEOUT_MS: u64 = 60_000;
pub const CLAUDE_DEFAULT_MODEL: &str = "claude-haiku-5-5";
pub const CLAUDE_NEW_AGENT_MODEL: &str = "claude-opus-5-6";
pub const CLAUDE_NEW_AGENT_MODEL_PREFIX: &str = "claude-opus-";

/// The newest `claude-opus-<major>[-<minor>]` id (a plain id before its `[variant]`; a long
/// number such as a date is no minor version), so a new Opus release leads by itself.
pub fn newest_opus<'a, 'b>(ids: &'b [&'a str]) -> Option<&'b &'a str> {
    let version = |id: &str| -> Option<(u32, u32, bool)> {
        let rest = id.strip_prefix(CLAUDE_NEW_AGENT_MODEL_PREFIX)?;
        let (base, plain) = rest.split_once('[').map_or((rest, true), |(base, _)| (base, false));
        let mut parts = base.split('-');
        let major = parts.next().filter(|p| !p.is_empty() && p.len() <= 3 && p.bytes().all(|b| b.is_ascii_digit()))?;
        let minor = parts.next().filter(|p| !p.is_empty() && p.len() <= 2 && p.bytes().all(|b| b.is_ascii_digit()));
        Some((major.parse().ok()?, minor.and_then(|m| m.parse().ok()).unwrap_or(0), plain))
    };
    let mut best: Option<(&'b &'a str, (u32, u32, bool))> = None;
    for id in ids {
        let Some(v) = version(id) else { continue };
        if best.is_none_or(|(_, top)| v > top) {
            best = Some((id, v));
        }
    }
    best.map(|(id, _)| id)
}

#[derive(Clone, Debug, PartialEq)]
pub struct ThreadConfig {
    pub cwd: String,
    pub model: Option<String>,
    pub effort: Option<String>,
    pub developer_instructions: String,
    pub additional_directories: Vec<String>,
    pub persist_session: bool,
    pub profile_generation: bool,
    pub output_schema: Option<Value>,
    pub computer_use: bool,
    pub channel_tools: bool,
    pub workspace_only: bool,
    pub excluded_folders: Vec<String>,
    pub excluded_instruction_files: Vec<String>,
    /// `configIsolatedRoots`: folders whose own `.claude` must not load with the project's (not `additionalDirectories`).
    pub config_isolated_roots: Vec<String>,
    /// `shortPromptCache`: a routine run far from the next one uses a 5-minute prompt cache.
    pub short_prompt_cache: bool,
    pub folder_lock: Option<Value>,
    pub agent_id: Option<String>,
    pub chrome: bool,
    /// `dynamicTools` of thread/start or thread/resume: the app's tool namespaces (`codebot`, `codebot_browser`),
    /// served to the CLI as in-process MCP servers.
    pub dynamic_tools: Vec<Value>,
}

impl ThreadConfig {
    pub fn same(&self, other: &ThreadConfig, with_model: bool) -> bool {
        let strip = |config: &ThreadConfig| {
            let mut config = config.clone();
            if !with_model {
                config.model = None;
                config.effort = None;
            }
            config
        };
        strip(self) == strip(other)
    }

    /// Whether `other` differs only in what the running process can get later. A change of the folders or of the access
    /// cannot wait.
    pub fn can_wait(&self, other: &ThreadConfig) -> bool {
        let strip = |config: &ThreadConfig| {
            let mut config = config.clone();
            config.model = None;
            config.effort = None;
            config.developer_instructions = String::new();
            config.dynamic_tools = Vec::new();
            config.short_prompt_cache = false;
            config
        };
        strip(self) == strip(other)
    }
}

impl ThreadConfig {
    pub fn private_temporary_folder(&self) -> Option<String> {
        self.folder_lock.as_ref()?.get("privateTemporaryFolder")?.as_str().map(str::to_string)
    }
}

fn strings(value: Option<&Value>) -> Vec<String> {
    value.and_then(Value::as_array).map(|items| items.iter().filter_map(Value::as_str).map(str::to_string).collect()).unwrap_or_default()
}

pub fn str_param<'a>(params: &'a Value, key: &str) -> Option<&'a str> {
    params.get(key).and_then(Value::as_str)
}

fn read_folder_lock(params: &Value) -> Option<Value> {
    let value = params.get("folderLock").filter(|value| value.is_object())?;
    let level = value.get("level").and_then(Value::as_str)?;
    if !matches!(level, "strict" | "normal" | "edit") {
        return None;
    }
    Some(value.clone())
}

pub fn read_thread_config(params: &Value, chrome: bool) -> Result<ThreadConfig, String> {
    let cwd = str_param(params, "cwd").ok_or_else(|| "cwd is required.".to_string())?.to_string();
    let cwd_text = cwd.clone();
    let mut additional_directories = vec![cwd.clone()];
    for root in strings(params.get("runtimeWorkspaceRoots")) {
        if !additional_directories.contains(&root) {
            additional_directories.push(root);
        }
    }
    let profile_generation = params.get("profileGeneration") == Some(&Value::Bool(true));
    let folder_lock = read_folder_lock(params);
    let workspace_only = params.get("workspaceOnly") == Some(&Value::Bool(true)) || folder_lock.is_some();
    let chrome = chrome && !profile_generation && !workspace_only && folder_lock.is_none();
    Ok(ThreadConfig {
        cwd,
        model: str_param(params, "model").map(str::to_string),
        effort: str_param(params, "effort").map(str::to_string),
        developer_instructions: str_param(params, "developerInstructions").unwrap_or("").to_string(),
        additional_directories,
        persist_session: params.get("persistSession") != Some(&Value::Bool(false)),
        profile_generation,
        output_schema: if profile_generation { params.get("outputSchema").filter(|schema| schema.is_object()).cloned() } else { None },
        computer_use: !params.is_object() || params.get("computerUse") != Some(&Value::Bool(false)),
        channel_tools: params.get("channelTools") == Some(&Value::Bool(true)),
        workspace_only,
        excluded_folders: strings(params.get("excludedFolders")),
        excluded_instruction_files: strings(params.get("excludedInstructionFiles")),
        config_isolated_roots: strings(params.get("configIsolatedRoots")).into_iter().filter(|root| *root != cwd_text).collect(),
        folder_lock,
        short_prompt_cache: params.get("shortPromptCache") == Some(&Value::Bool(true)),
        agent_id: str_param(params, "codebotAgentId").map(str::to_string),
        chrome,
        dynamic_tools: if profile_generation {
            Vec::new()
        } else {
            params.get("dynamicTools").and_then(Value::as_array).cloned().unwrap_or_default()
        },
    })
}

/// `PROMPT_CACHE_CHOICE_VARIABLES`: a user choice of the prompt cache time.
const PROMPT_CACHE_CHOICE_VARIABLES: [&str; 4] =
    ["ENABLE_PROMPT_CACHING_1H", "FORCE_PROMPT_CACHING_5M", "CLAUDE_CODE_PROMPT_CACHE_TTL", "CLAUDE_CODE_SUBAGENT_PROMPT_CACHE_TTL"];

/// `shortPromptCacheEnvironment(environment)`: the 5-minute cache variables, unless the user chose a cache time.
pub fn short_prompt_cache_environment(environment: &[(String, String)]) -> Vec<(&'static str, &'static str)> {
    if PROMPT_CACHE_CHOICE_VARIABLES.iter().any(|name| env_get(environment, name).is_some()) {
        return Vec::new();
    }
    vec![("CLAUDE_CODE_PROMPT_CACHE_TTL", "5m"), ("CLAUDE_CODE_SUBAGENT_PROMPT_CACHE_TTL", "5m")]
}

/// `claudeSdkDirectories`: with the `project` setting source, the folders whose own config is isolated are left out.
pub fn sdk_directories(config: &ThreadConfig, sources: &[&str]) -> Vec<String> {
    if !sources.contains(&"project") {
        return config.additional_directories.clone();
    }
    config.additional_directories.iter().filter(|folder| !config.config_isolated_roots.contains(folder)).cloned().collect()
}

pub fn normalize_effort(effort: &str) -> &'static str {
    if effort == "ultra" {
        return CLAUDE_ULTRACODE_EFFORT;
    }
    CLAUDE_EFFORTS.iter().find(|known| **known == effort).copied().unwrap_or("high")
}

pub fn setting_sources(config: &ThreadConfig, user_setup: bool) -> Vec<&'static str> {
    if config.profile_generation {
        return Vec::new();
    }
    let mut sources = if user_setup { vec!["user"] } else { Vec::new() };
    if !config.workspace_only {
        sources.extend(["project", "local"]);
    }
    sources
}

pub fn read_settings_file(path: &Path) -> Map<String, Value> {
    let Ok(text) = std::fs::read_to_string(path) else { return Map::new() };
    match serde_json::from_str::<Value>(&text) {
        Ok(Value::Object(map)) => map,
        Ok(_) => Map::new(),
        Err(_) => {
            tracing::warn!(path = %path.display(), "CodeBot reads no values from a Claude settings file: the file is not valid JSON.");
            Map::new()
        }
    }
}

pub fn skill_folder_names(directory: &Path) -> Vec<String> {
    let Ok(entries) = std::fs::read_dir(directory) else { return Vec::new() };
    let mut names: Vec<String> =
        entries.filter_map(Result::ok).map(|entry| entry.file_name().to_string_lossy().into_owned()).filter(|name| !name.starts_with('.')).collect();
    names.sort();
    names.into_iter().filter(|name| directory.join(name).join("SKILL.md").is_file()).collect()
}

pub struct FlagSettings {
    pub settings: Map<String, Value>,
    pub first_party_api: bool,
    pub custom_api_host: Option<String>,
}

pub struct FlagInput<'a> {
    pub user_settings: &'a Map<String, Value>,
    pub config_directory: &'a Path,
    pub cwd: &'a str,
    pub sources: &'a [&'static str],
    pub environment: &'a [(String, String)],
    pub excluded_instruction_files: &'a [String],
    pub workflow_tools: bool,
    pub os_home: &'a Path,
}

pub fn custom_api_host(base_url: Option<&str>) -> Option<String> {
    let text = base_url?.trim();
    let after = text.split_once("://").map(|(_, rest)| rest)?;
    let authority = after.split(['/', '?', '#']).next().unwrap_or("");
    let host_port = authority.rsplit_once('@').map_or(authority, |(_, rest)| rest);
    let host = if host_port.starts_with('[') {
        host_port.split_once(']').map(|(inner, _)| format!("{inner}]")).unwrap_or_default()
    } else {
        host_port.split(':').next().unwrap_or("").to_lowercase()
    };
    (!host.is_empty() && host != "api.anthropic.com").then_some(host)
}

fn is_auto_tool_search(value: Option<&str>) -> bool {
    let Some(value) = value else { return false };
    if value == "auto" {
        return true;
    }
    let Some(rest) = value.strip_prefix("auto:") else { return false };
    let digits: String = rest.trim_start().chars().take_while(|c| c.is_ascii_digit() || *c == '-' || *c == '+').collect();
    match digits.parse::<i64>() {
        Ok(percent) => percent > 0 && percent < 100,
        Err(_) => true,
    }
}

fn workspace_instruction_excludes(cwd: &str, files: &[String]) -> Vec<String> {
    files
        .iter()
        .map(|file| {
            Path::new(cwd)
                .join(file)
                .to_string_lossy()
                .chars()
                .map(|c| if "*?[]{}()!".contains(c) { '?' } else { c })
                .collect()
        })
        .collect()
}

pub fn flag_settings(input: FlagInput<'_>) -> FlagSettings {
    let FlagInput { user_settings, config_directory, cwd, sources, environment, excluded_instruction_files, workflow_tools, os_home } =
        input;
    let mut project_files = Vec::new();
    if sources.contains(&"project") {
        project_files.push(Path::new(cwd).join(".claude").join("settings.json"));
    }
    if sources.contains(&"local") {
        project_files.push(Path::new(cwd).join(".claude").join("settings.local.json"));
    }
    let project_settings: Vec<Map<String, Value>> = project_files.iter().map(|path| read_settings_file(path)).collect();
    let user = sources.contains(&"user");
    let mut own_settings: Vec<&Map<String, Value>> = Vec::new();
    if user {
        own_settings.push(user_settings);
    }
    own_settings.extend(project_settings.iter());
    let env_files: Vec<&Map<String, Value>> = if user {
        std::iter::once(user_settings).chain(project_settings.iter()).collect()
    } else {
        project_settings.iter().chain(std::iter::once(user_settings)).collect()
    };
    let environment_value = |name: &str| -> Option<String> {
        env_files
            .iter()
            .rev()
            .find_map(|file| file.get("env").and_then(Value::as_object).and_then(|env| env.get(name)).and_then(Value::as_str))
            .map(str::to_string)
            .or_else(|| environment.iter().find(|(key, _)| key == name).map(|(_, value)| value.clone()))
    };
    let first_party_api = CLAUDE_OTHER_API_VARIABLES.iter().all(|name| environment_value(name).is_none_or(|value| value.is_empty()));
    let mut own_skills: HashSet<String> = HashSet::new();
    if user {
        own_skills.extend(skill_folder_names(&config_directory.join("skills")));
    }
    if sources.contains(&"project") {
        own_skills.extend(skill_folder_names(&Path::new(cwd).join(".claude").join("skills")));
    }
    let own_override =
        |skill: &str| own_settings.iter().any(|file| file.get("skillOverrides").and_then(Value::as_object).is_some_and(|o| o.contains_key(skill)));
    let mut overrides = Map::new();
    let unfit = CLAUDE_UNFIT_SKILLS.iter().filter(|skill| !workflow_tools || **skill != CLAUDE_WORKFLOW_SKILL).map(|skill| (*skill, "off"));
    let name_only = CLAUDE_NAME_ONLY_SKILLS.iter().map(|skill| (*skill, "name-only"));
    for (skill, value) in unfit.chain(name_only) {
        if !own_skills.contains(skill) && !own_override(skill) {
            overrides.insert(skill.to_string(), json!(value));
        }
    }
    let own_attribution = own_settings.iter().any(|file| file.contains_key("attribution") || file.contains_key("includeCoAuthoredBy"));
    let mut memory_excludes = Vec::new();
    if sources.contains(&"project") {
        if !user {
            let folder = os_home.join(".claude");
            memory_excludes.push(folder.join("CLAUDE.md").to_string_lossy().into_owned());
            memory_excludes.push(folder.join("rules").join("**").to_string_lossy().into_owned());
        }
        memory_excludes.extend(workspace_instruction_excludes(cwd, excluded_instruction_files));
    }
    let mut settings = Map::new();
    if !own_attribution {
        settings.insert("attribution".into(), json!({"commit": "", "pr": ""}));
    }
    settings.insert("disableRemoteControl".into(), json!(true));
    settings.insert("skillOverrides".into(), Value::Object(overrides));
    if first_party_api && is_auto_tool_search(environment_value("ENABLE_TOOL_SEARCH").as_deref()) {
        settings.insert("env".into(), json!({"ENABLE_TOOL_SEARCH": "true"}));
    }
    if !memory_excludes.is_empty() {
        settings.insert("claudeMdExcludes".into(), json!(memory_excludes));
    }
    FlagSettings { settings, first_party_api, custom_api_host: custom_api_host(environment_value("ANTHROPIC_BASE_URL").as_deref()) }
}

pub fn sign_in_settings(parsed: &Map<String, Value>) -> Map<String, Value> {
    let mut settings = Map::new();
    for key in ["apiKeyHelper", "proxyAuthHelper", "awsCredentialExport", "awsAuthRefresh", "gcpAuthRefresh"] {
        if let Some(value) = parsed.get(key).and_then(Value::as_str).filter(|value| !value.is_empty()) {
            settings.insert(key.into(), json!(value));
        }
    }
    if let Some(method) = parsed.get("forceLoginMethod").and_then(Value::as_str).filter(|m| matches!(*m, "claudeai" | "console" | "gateway")) {
        settings.insert("forceLoginMethod".into(), json!(method));
    }
    match parsed.get("forceLoginOrgUUID") {
        Some(value @ Value::String(_)) => {
            settings.insert("forceLoginOrgUUID".into(), value.clone());
        }
        Some(value @ Value::Array(items)) if items.iter().all(Value::is_string) => {
            settings.insert("forceLoginOrgUUID".into(), value.clone());
        }
        _ => {}
    }
    if let Some(env) = parsed.get("env").and_then(Value::as_object) {
        let env: Map<String, Value> = env.iter().filter(|(_, value)| value.is_string()).map(|(k, v)| (k.clone(), v.clone())).collect();
        if !env.is_empty() {
            settings.insert("env".into(), Value::Object(env));
        }
    }
    settings
}

pub fn without_replaced_gateway(mut settings: Map<String, Value>, environment: Option<&[(String, String)]>) -> Map<String, Value> {
    let gateway = environment.and_then(|env| env.iter().find(|(key, _)| key == "ANTHROPIC_BASE_URL")).is_some_and(|(_, value)| !value.is_empty());
    if !gateway || !settings.contains_key("env") {
        return settings;
    }
    let replaced: HashSet<&str> =
        CLAUDE_OTHER_API_VARIABLES.iter().copied().chain(["ANTHROPIC_AUTH_TOKEN", "ANTHROPIC_API_KEY"]).collect();
    let env: Map<String, Value> = settings
        .remove("env")
        .and_then(|env| env.as_object().cloned())
        .unwrap_or_default()
        .into_iter()
        .filter(|(name, _)| !replaced.contains(name.as_str()))
        .collect();
    if !env.is_empty() {
        settings.insert("env".into(), Value::Object(env));
    }
    settings
}

const SIGN_IN_VARIABLE_PREFIXES: [&str; 5] = ["ANTHROPIC_", "CLAUDE_CODE_", "AWS_", "AZURE_", "VERTEX_"];
const SIGN_IN_VARIABLES: [&str; 9] = [
    "CLOUD_ML_REGION",
    "GCLOUD_PROJECT",
    "GOOGLE_APPLICATION_CREDENTIALS",
    "GOOGLE_CLOUD_PROJECT",
    "NODE_EXTRA_CA_CERTS",
    "HTTP_PROXY",
    "HTTPS_PROXY",
    "NO_PROXY",
    "ALL_PROXY",
];

/// The sign-in settings for the agent of another person: the other variables of the owner's settings are not for them.
pub fn without_other_variables(mut settings: Map<String, Value>) -> Map<String, Value> {
    let signs_in = |name: &str| {
        SIGN_IN_VARIABLE_PREFIXES.iter().any(|prefix| name.starts_with(prefix))
            || SIGN_IN_VARIABLES.iter().any(|known| known.eq_ignore_ascii_case(name))
    };
    if let Some(env) = settings.get_mut("env").and_then(Value::as_object_mut) {
        env.retain(|name, _| signs_in(name));
    }
    settings
}

/// The settings of a process that signs in with the user's settings; the app's own `settings` win.
pub fn with_sign_in(sign_in: &Map<String, Value>, settings: &Map<String, Value>) -> Map<String, Value> {
    let env_of = |map: &Map<String, Value>| map.get("env").and_then(Value::as_object).cloned().unwrap_or_default();
    let mut env = env_of(sign_in);
    env.extend(env_of(settings));
    let mut all = sign_in.clone();
    all.extend(settings.clone());
    all.insert("env".into(), Value::Object(env));
    all
}

pub fn launch_flags(arguments: &[String]) -> Option<Vec<(String, Option<String>)>> {
    let mut flags: Vec<(String, Option<String>)> = Vec::new();
    let mut set = |name: String, value: Option<String>| match flags.iter_mut().find(|(key, _)| *key == name) {
        Some(slot) => slot.1 = value,
        None => flags.push((name, value)),
    };
    let mut index = 0;
    while index < arguments.len() {
        let argument = &arguments[index];
        if !argument.starts_with("--") || argument.len() <= 2 {
            return None;
        }
        if let Some(equals) = argument.find('=').filter(|equals| *equals > 2) {
            set(argument[2..equals].to_string(), Some(argument[equals + 1..].to_string()));
            index += 1;
            continue;
        }
        match arguments.get(index + 1).filter(|next| !next.starts_with('-')) {
            Some(next) => {
                set(argument[2..].to_string(), Some(next.clone()));
                index += 2;
            }
            None => {
                set(argument[2..].to_string(), None);
                index += 1;
            }
        }
    }
    Some(flags)
}

pub fn takes_prompt_snapshot_flag(version: &str) -> bool {
    let parts: Vec<f64> = version.split('.').map(|part| part.parse::<f64>().unwrap_or(f64::NAN)).collect();
    for (index, required) in [2.0, 1.0, 263.0].iter().enumerate() {
        let part = parts.get(index).copied().unwrap_or(f64::NAN);
        if part > *required {
            return true;
        }
        if part < *required {
            return false;
        }
    }
    true
}

pub fn env_set(env: &mut Vec<(String, String)>, name: &str, value: &str) {
    match env.iter_mut().find(|(key, _)| key == name) {
        Some(slot) => slot.1 = value.to_string(),
        None => env.push((name.to_string(), value.to_string())),
    }
}

pub fn env_get<'a>(env: &'a [(String, String)], name: &str) -> Option<&'a str> {
    env.iter().find(|(key, _)| key == name).map(|(_, value)| value.as_str())
}

pub fn terminal_tools(channel_tools: bool) -> Vec<&'static str> {
    let mut tools = vec![CLAUDE_TERMINAL_NO_UPDATE_TOOL];
    if channel_tools {
        tools.extend(CLAUDE_TERMINAL_CHANNEL_TOOLS);
    }
    tools
}

/// `workspaceTemporaryPaths()`: `/tmp` and the OS temporary folder.
pub fn workspace_temporary_paths() -> Vec<String> {
    let mut paths = vec!["/tmp".to_string()];
    let temp = std::env::temp_dir().to_string_lossy().trim_end_matches('/').to_string();
    if !temp.is_empty() && !paths.contains(&temp) {
        paths.push(temp);
    }
    paths
}

fn writable_roots(roots: &[String]) -> Vec<String> {
    roots.iter().cloned().chain(workspace_temporary_paths()).collect()
}

/// `claudeWorkspaceSandbox(roots, excluded)`: the Claude sandbox of a Workspace only agent.
pub fn workspace_sandbox(roots: &[String], excluded: &[String]) -> Value {
    let mut filesystem = Map::new();
    filesystem.insert("allowWrite".into(), json!(writable_roots(roots)));
    if !excluded.is_empty() {
        filesystem.insert("denyWrite".into(), json!(excluded));
    }
    json!({
        "enabled": true,
        "failIfUnavailable": true,
        "autoAllowBashIfSandboxed": true,
        "allowUnsandboxedCommands": false,
        "filesystem": filesystem,
    })
}

const WRITE_TOOLS: [&str; 4] = ["Write", "Edit", "MultiEdit", "NotebookEdit"];

fn write_path(input: &Value) -> Option<String> {
    let path = input.get("file_path").filter(|value| !value.is_null()).or_else(|| input.get("notebook_path"));
    path.and_then(Value::as_str).filter(|path| !path.is_empty()).map(str::to_string)
}

const MAX_LINKS: usize = 40;

/// `resolveExisting(path, links)`: the real path, also through links in a part that does not exist yet. `None` when
/// nobody can know it.
pub(crate) fn resolve_existing(path: &Path, links: usize) -> Option<PathBuf> {
    let missing = |error: &std::io::Error| error.kind() == std::io::ErrorKind::NotFound;
    match std::fs::canonicalize(path) {
        Ok(real) => return Some(real),
        Err(error) if !missing(&error) => return None,
        Err(_) => {}
    }
    match std::fs::symlink_metadata(path) {
        Err(error) if !missing(&error) => None,
        Err(_) => match (path.parent(), path.file_name()) {
            (Some(parent), Some(name)) if parent != path => Some(resolve_existing(parent, links)?.join(name)),
            _ => Some(path.to_path_buf()),
        },
        Ok(meta) if meta.file_type().is_symlink() && links < MAX_LINKS => {
            let target = std::fs::read_link(path).ok()?;
            resolve_existing(&absolute(&path.parent()?.to_string_lossy(), &target.to_string_lossy()), links + 1)
        }
        Ok(_) => None,
    }
}

/// `resolve(cwd, path)`.
pub(crate) fn absolute(cwd: &str, path: &str) -> PathBuf {
    PathBuf::from(crate::lock::resolve(&Path::new(cwd).join(path).to_string_lossy()))
}

fn is_claude_settings_file(path: &Path) -> bool {
    let in_claude = path.parent().and_then(Path::file_name).and_then(|name| name.to_str()).is_some_and(|name| file_system_name(name) == ".claude");
    let name = file_system_name(path.file_name().and_then(|name| name.to_str()).unwrap_or(""));
    in_claude && (name == "settings.json" || name == "settings.local.json")
}

fn file_system_name(name: &str) -> String {
    let name = match name.split_once(':') {
        Some((file, _)) if cfg!(windows) => file,
        _ => name,
    };
    let name = if cfg!(windows) { name.trim_end_matches(['.', ' ']) } else { name };
    if cfg!(any(windows, target_os = "macos")) { name.to_lowercase() } else { name.to_string() }
}

/// Whether `target` is in one of `folders`; `None` when a path cannot be resolved.
fn inside_one(target: &Path, cwd: &str, folders: &[String]) -> Option<bool> {
    let target = resolve_existing(target, 0)?;
    let folders: Option<Vec<PathBuf>> = folders.iter().map(|folder| resolve_existing(&absolute(cwd, folder), 0)).collect();
    Some(folders?.iter().any(|folder| target.starts_with(folder)))
}

/// `claudeWriteInExcluded(toolName, toolInput, cwd, excluded)`: the path of a write in an excluded folder.
pub fn write_in_excluded(tool: &str, input: &Value, cwd: &str, excluded: &[String]) -> Option<String> {
    if excluded.is_empty() || !WRITE_TOOLS.contains(&tool) {
        return None;
    }
    let path = write_path(input)?;
    inside_one(&absolute(cwd, &path), cwd, excluded).unwrap_or(true).then_some(path)
}

/// `claudeWriteOutsideRoots(toolName, toolInput, cwd, roots)`: the path of a write outside the writable folders (or in
/// a Claude settings file).
pub fn write_outside_roots(tool: &str, input: &Value, cwd: &str, roots: &[String]) -> Option<String> {
    if !WRITE_TOOLS.contains(&tool) {
        return None;
    }
    let Some(path) = write_path(input) else { return Some("an unknown path".to_string()) };
    let target = absolute(cwd, &path);
    if resolve_existing(&target, 0).is_none_or(|target| is_claude_settings_file(&target)) {
        return Some(path);
    }
    if inside_one(&target, cwd, &writable_roots(roots)).unwrap_or(false) { None } else { Some(path) }
}

#[cfg(test)]
mod project_files_tests {
    use super::*;
    use serde_json::json;

    fn env(pairs: &[(&str, &str)]) -> Vec<(String, String)> {
        pairs.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect()
    }

    /// `claudeSdkDirectories`: an isolated folder is dropped only when the `project` source is on; the cwd is never isolated.
    #[test]
    fn isolated_roots_leave_the_sdk_directories_with_the_project_source() {
        let params = json!({ "cwd": "/p", "runtimeWorkspaceRoots": ["/own", "/other"], "configIsolatedRoots": ["/own", "/p"] });
        let config = read_thread_config(&params, false).unwrap();
        assert_eq!(config.config_isolated_roots, vec!["/own".to_string()]);
        assert_eq!(sdk_directories(&config, &["user", "project"]), vec!["/p".to_string(), "/other".to_string()]);
        assert_eq!(sdk_directories(&config, &["user"]), vec!["/p".to_string(), "/own".to_string(), "/other".to_string()]);
    }

    /// `shortPromptCacheEnvironment`: the 5-minute cache unless the user chose a cache time or set a variable.
    #[test]
    fn short_prompt_cache_respects_a_choice_of_the_user() {
        assert!(read_thread_config(&json!({ "cwd": "/p", "shortPromptCache": true }), false).unwrap().short_prompt_cache);
        assert!(!read_thread_config(&json!({ "cwd": "/p" }), false).unwrap().short_prompt_cache);
        let short = short_prompt_cache_environment(&env(&[("PATH", "/bin")]));
        assert_eq!(short, vec![("CLAUDE_CODE_PROMPT_CACHE_TTL", "5m"), ("CLAUDE_CODE_SUBAGENT_PROMPT_CACHE_TTL", "5m")]);
        for name in ["ENABLE_PROMPT_CACHING_1H", "FORCE_PROMPT_CACHING_5M", "CLAUDE_CODE_PROMPT_CACHE_TTL", "CLAUDE_CODE_SUBAGENT_PROMPT_CACHE_TTL"] {
            assert!(short_prompt_cache_environment(&env(&[(name, "")])).is_empty(), "{name}");
        }
    }
}

#[cfg(test)]
mod settings_file_tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_locked_agent_cannot_write_the_claude_settings_in_any_spelling() {
        let place = tempfile::tempdir().unwrap();
        let root = place.path().to_string_lossy().into_owned();
        let outside = |path: &str| {
            write_outside_roots("Write", &json!({ "file_path": path }), &root, std::slice::from_ref(&root)).is_some()
        };
        assert!(outside(".claude/settings.json") && outside(".claude/settings.local.json"));
        assert!(!outside(".claude/notes.md") && !outside("settings.json"));
        if cfg!(any(windows, target_os = "macos")) {
            assert!(outside(".Claude/Settings.local.json"));
        }
        if cfg!(windows) {
            assert!(outside(".claude./settings.json ") && outside(".claude\\settings.json::$DATA"));
        }
    }
}

#[cfg(all(test, unix))]
mod write_tests {
    use super::*;
    use serde_json::json;

    const ROOT: &str = "/codebot-no-such-folder/workspace";

    fn write(path: &str) -> Value {
        json!({ "file_path": path, "content": "" })
    }

    #[test]
    fn a_path_that_goes_up_through_a_missing_folder_is_outside() {
        let roots = [ROOT.to_string()];
        let outside = |path: &str| write_outside_roots("Write", &write(path), ROOT, &roots).is_some();
        assert!(!outside(&format!("{ROOT}/a/b.txt")) && !outside("a/b.txt") && !outside("a/../b.txt"));
        for path in [format!("{ROOT}/a/../../../etc/new"), "a/../../new".to_string(), "../new".to_string(), "/etc/new".to_string()] {
            assert!(outside(&path), "{path}");
        }
        let excluded = [format!("{ROOT}/private")];
        for path in ["private/a", "a/../private/b"] {
            assert!(write_in_excluded("Write", &write(path), ROOT, &excluded).is_some(), "{path}");
        }
    }

    #[test]
    fn a_link_to_a_file_that_does_not_exist_yet_counts_as_its_target() {
        let place = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(place.path()).unwrap();
        let text = |path: &Path| path.to_string_lossy().into_owned();
        for name in ["workspace", "private"] {
            std::fs::create_dir(root.join(name)).unwrap();
        }
        let cwd = text(&root.join("workspace"));
        let link = |name: &str, target: &Path| {
            let path = root.join("workspace").join(name);
            std::os::unix::fs::symlink(target, &path).unwrap();
            text(&path)
        };
        let outside = link("outside", Path::new("/codebot-no-such-folder/new"));
        let private = link("into-private", Path::new("../private/new"));
        let round = link("round", Path::new("round"));
        let roots = [cwd.clone()];
        assert!(write_outside_roots("Write", &write(&outside), &cwd, &roots).is_some());
        assert!(write_outside_roots("Write", &write(&round), &cwd, &roots).is_some());
        assert!(write_outside_roots("Write", &write(&text(&root.join("workspace/new"))), &cwd, &roots).is_none());
        let excluded = [text(&root.join("private"))];
        assert!(write_in_excluded("Write", &write(&private), &cwd, &excluded).is_some());
        assert!(write_in_excluded("Write", &write(&round), &cwd, &excluded).is_some());
        assert!(write_in_excluded("Write", &write("new"), &cwd, &excluded).is_none());
    }
}
