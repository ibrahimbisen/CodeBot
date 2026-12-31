use serde_json::{Map, Value, json};
use std::path::{Path, PathBuf};
use std::time::Duration;

const BACKUP_SUFFIX: &str = "openbotcode-backup";
const NAME_LIMIT: usize = 64;
const CONTENT_LIMIT: usize = 200_000;
const COMMAND_LIMIT: usize = 4_000;
const MATCHER_LIMIT: usize = 500;
const TARGET_LIMIT: usize = 500;
const CLI_TIMEOUT: Duration = Duration::from_secs(180);
const LIST_TIMEOUT: Duration = Duration::from_secs(30);

pub const HOOK_EVENTS: &[&str] = &[
    "PreToolUse",
    "PostToolUse",
    "PostToolUseFailure",
    "PermissionRequest",
    "PermissionDenied",
    "UserPromptSubmit",
    "Notification",
    "Stop",
    "StopFailure",
    "SubagentStart",
    "SubagentStop",
    "PreCompact",
    "PostCompact",
    "SessionStart",
    "SessionEnd",
    "Setup",
    "InstructionsLoaded",
    "ConfigChange",
    "CwdChanged",
    "FileChanged",
    "TaskCreated",
    "TaskCompleted",
    "TeammateIdle",
    "Elicitation",
    "ElicitationResult",
    "WorktreeCreate",
    "WorktreeRemove",
    "PreModelSwitch",
    "PostModelSwitch",
    "UserPromptExpansion",
    "PostToolBatch",
    "Interrupt",
    "DirectoryAdded",
    "MessageDisplay",
    "PreSkillShellCommand",
];

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Scope {
    User,
    Project,
    Local,
}

impl Scope {
    pub fn parse(text: &str) -> Result<Self, String> {
        match text {
            "user" => Ok(Self::User),
            "project" => Ok(Self::Project),
            "local" => Ok(Self::Local),
            other => Err(format!("Unknown Claude settings scope: {other}.")),
        }
    }

    fn as_str(self) -> &'static str {
        match self {
            Self::User => "user",
            Self::Project => "project",
            Self::Local => "local",
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum FileKind {
    Agent,
    OutputStyle,
}

impl FileKind {
    pub fn parse(text: &str) -> Result<Self, String> {
        match text {
            "agent" => Ok(Self::Agent),
            "outputStyle" => Ok(Self::OutputStyle),
            other => Err(format!("Unknown Claude file kind: {other}.")),
        }
    }

    fn folder(self) -> &'static str {
        match self {
            Self::Agent => "agents",
            Self::OutputStyle => "output-styles",
        }
    }
}

pub fn config_dir() -> PathBuf {
    if let Some(dir) = std::env::var_os("CLAUDE_CONFIG_DIR").filter(|dir| !dir.is_empty()) {
        return PathBuf::from(dir);
    }
    std::env::home_dir().unwrap_or_default().join(".claude")
}

fn project_root(project: Option<&str>) -> Result<PathBuf, String> {
    let Some(folder) = project.filter(|folder| !folder.is_empty()) else {
        return Err("Choose a project folder first.".into());
    };
    let path = PathBuf::from(folder);
    if !path.is_absolute() || !path.is_dir() {
        return Err(format!("The folder {folder} does not exist."));
    }
    Ok(path)
}

fn claude_dir(scope: Scope, project: Option<&str>) -> Result<PathBuf, String> {
    match scope {
        Scope::User => Ok(config_dir()),
        Scope::Project | Scope::Local => Ok(project_root(project)?.join(".claude")),
    }
}

fn settings_file(scope: Scope, project: Option<&str>) -> Result<PathBuf, String> {
    let dir = claude_dir(scope, project)?;
    Ok(dir.join(if scope == Scope::Local { "settings.local.json" } else { "settings.json" }))
}

fn read_json(file: &Path) -> Result<Option<Map<String, Value>>, String> {
    match std::fs::read_to_string(file) {
        Ok(text) if text.trim().is_empty() => Ok(Some(Map::new())),
        Ok(text) => match serde_json::from_str::<Value>(&text) {
            Ok(Value::Object(object)) => Ok(Some(object)),
            Ok(_) => Err(format!("{} does not hold a JSON object.", file.display())),
            Err(error) => Err(format!("{} is not valid JSON: {error}", file.display())),
        },
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(format!("{} could not be read: {error}", file.display())),
    }
}

fn backup_once(file: &Path) -> Result<(), String> {
    if !file.is_file() {
        return Ok(());
    }
    let name = file.file_name().map(|name| name.to_string_lossy().to_string()).unwrap_or_default();
    let backup = file.with_file_name(format!("{name}.{BACKUP_SUFFIX}"));
    if backup.exists() {
        return Ok(());
    }
    std::fs::copy(file, &backup).map(|_| ()).map_err(|error| format!("{} could not be backed up: {error}", file.display()))
}

fn write_atomic(file: &Path, text: &str) -> Result<(), String> {
    if let Some(parent) = file.parent() {
        std::fs::create_dir_all(parent).map_err(|error| format!("{} could not be made: {error}", parent.display()))?;
    }
    backup_once(file)?;
    let target = std::fs::canonicalize(file).unwrap_or_else(|_| file.to_path_buf());
    let name = target.file_name().map(|name| name.to_string_lossy().to_string()).unwrap_or_default();
    let partial = target.with_file_name(format!(".{name}.{}.tmp", std::process::id()));
    write_like(&target, &partial, text).and_then(|()| std::fs::rename(&partial, &target)).map_err(|error| {
        let _ = std::fs::remove_file(&partial);
        format!("{} could not be saved: {error}", file.display())
    })
}

fn write_like(model: &Path, file: &Path, text: &str) -> std::io::Result<()> {
    let mut output = std::fs::File::create(file)?;
    #[cfg(unix)]
    if let Ok(metadata) = std::fs::metadata(model) {
        output.set_permissions(metadata.permissions())?;
    }
    #[cfg(not(unix))]
    let _ = model;
    std::io::Write::write_all(&mut output, text.as_bytes())
}

fn edit_settings(scope: Scope, project: Option<&str>, change: impl FnOnce(&mut Map<String, Value>) -> Result<(), String>) -> Result<(), String> {
    let file = settings_file(scope, project)?;
    let mut settings = read_json(&file)?.unwrap_or_default();
    change(&mut settings)?;
    let text = serde_json::to_string_pretty(&Value::Object(settings)).map_err(|error| error.to_string())?;
    write_atomic(&file, &format!("{text}\n"))
}

fn scopes_for(project: Option<&str>) -> Vec<Scope> {
    if project_root(project).is_ok() { vec![Scope::User, Scope::Project, Scope::Local] } else { vec![Scope::User] }
}

fn hooks_of(scope: Scope, file: &Path, settings: &Map<String, Value>) -> Vec<Value> {
    let mut out = Vec::new();
    let Some(events) = settings.get("hooks").and_then(Value::as_object) else { return out };
    for (event, groups) in events {
        let Some(groups) = groups.as_array() else { continue };
        for (group_index, group) in groups.iter().enumerate() {
            let matcher = group.get("matcher").and_then(Value::as_str).unwrap_or("");
            let Some(handlers) = group.get("hooks").and_then(Value::as_array) else { continue };
            for (hook_index, hook) in handlers.iter().enumerate() {
                let kind = hook.get("type").and_then(Value::as_str).unwrap_or("command");
                let command = hook_command(hook);
                out.push(json!({
                    "scope": scope.as_str(),
                    "file": file.display().to_string(),
                    "event": event,
                    "groupIndex": group_index,
                    "hookIndex": hook_index,
                    "matcher": matcher,
                    "type": kind,
                    "command": command,
                    "timeout": hook.get("timeout").and_then(Value::as_f64),
                }));
            }
        }
    }
    out
}

fn hook_command(hook: &Value) -> &str {
    hook.get("command").or_else(|| hook.get("prompt")).or_else(|| hook.get("url")).and_then(Value::as_str).unwrap_or("")
}

fn frontmatter(text: &str) -> Map<String, Value> {
    let mut out = Map::new();
    let mut lines = text.lines();
    if lines.next().map(str::trim) != Some("---") {
        return out;
    }
    for line in lines {
        if line.trim() == "---" {
            break;
        }
        if line.starts_with(' ') || line.starts_with('\t') {
            continue;
        }
        if let Some((key, value)) = line.split_once(':') {
            let value = value.trim().trim_matches('"').trim_matches('\'');
            out.insert(key.trim().to_string(), json!(value));
        }
    }
    out
}

fn markdown_files(scope: Scope, project: Option<&str>, kind: FileKind) -> Vec<Value> {
    let Ok(dir) = claude_dir(scope, project).map(|dir| dir.join(kind.folder())) else { return Vec::new() };
    let Ok(entries) = std::fs::read_dir(&dir) else { return Vec::new() };
    let mut files: Vec<Value> = entries
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|path| path.is_file() && path.extension().is_some_and(|ext| ext == "md"))
        .filter_map(|path| {
            let content = std::fs::read_to_string(&path).ok()?;
            let name = path.file_stem()?.to_string_lossy().to_string();
            let meta = frontmatter(&content);
            Some(json!({
                "scope": scope.as_str(),
                "name": name,
                "path": path.display().to_string(),
                "title": meta.get("name").cloned().unwrap_or(Value::Null),
                "description": meta.get("description").cloned().unwrap_or(Value::Null),
                "model": meta.get("model").cloned().unwrap_or(Value::Null),
                "tools": meta.get("tools").cloned().unwrap_or(Value::Null),
                "content": content,
            }))
        })
        .collect();
    files.sort_by(|a, b| a["name"].as_str().cmp(&b["name"].as_str()));
    files
}

pub fn overview(project: Option<&str>) -> Value {
    let mut scopes = Vec::new();
    let mut hooks = Vec::new();
    let mut enabled_plugins = Vec::new();
    let mut agents = Vec::new();
    let mut output_styles = Vec::new();
    for scope in scopes_for(project) {
        let Ok(file) = settings_file(scope, project) else { continue };
        let (settings, error) = match read_json(&file) {
            Ok(settings) => (settings, None),
            Err(error) => (None, Some(error)),
        };
        let values = settings.clone().unwrap_or_default();
        hooks.extend(hooks_of(scope, &file, &values));
        if let Some(plugins) = values.get("enabledPlugins").and_then(Value::as_object) {
            for (id, enabled) in plugins {
                enabled_plugins.push(json!({ "scope": scope.as_str(), "id": id, "enabled": enabled.as_bool() == Some(true) }));
            }
        }
        scopes.push(json!({
            "scope": scope.as_str(),
            "file": file.display().to_string(),
            "exists": settings.is_some(),
            "error": error,
            "disableAllHooks": values.get("disableAllHooks").and_then(Value::as_bool).unwrap_or(false),
            "outputStyle": values.get("outputStyle").and_then(Value::as_str),
        }));
        if scope != Scope::Local {
            agents.extend(markdown_files(scope, project, FileKind::Agent));
            output_styles.extend(markdown_files(scope, project, FileKind::OutputStyle));
        }
    }
    json!({
        "configDir": config_dir().display().to_string(),
        "projectFolder": project_root(project).ok().map(|root| root.display().to_string()),
        "scopes": scopes,
        "hooks": hooks,
        "enabledPlugins": enabled_plugins,
        "agents": agents,
        "outputStyles": output_styles,
        "hookEvents": HOOK_EVENTS,
    })
}

fn bounded(value: &Value, key: &str, limit: usize) -> Result<String, String> {
    let text = value.get(key).and_then(Value::as_str).unwrap_or("").trim().to_string();
    if text.chars().count() > limit {
        return Err(format!("{key} is too long."));
    }
    Ok(text)
}

pub fn save_hook(input: &Value) -> Result<(), String> {
    let project = input.get("projectFolder").and_then(Value::as_str);
    let scope = Scope::parse(input.get("scope").and_then(Value::as_str).unwrap_or(""))?;
    let event = bounded(input, "event", 64)?;
    if !HOOK_EVENTS.contains(&event.as_str()) {
        return Err(format!("Unknown hook event: {event}."));
    }
    let matcher = bounded(input, "matcher", MATCHER_LIMIT)?;
    let command = bounded(input, "command", COMMAND_LIMIT)?;
    if command.is_empty() {
        return Err("Write the command of the hook.".into());
    }
    let timeout = input.get("timeout").and_then(Value::as_f64).filter(|timeout| *timeout > 0.0 && *timeout <= 86_400.0);
    let at = match (input.get("groupIndex").and_then(Value::as_u64), input.get("hookIndex").and_then(Value::as_u64)) {
        (Some(group), Some(hook)) => Some((group as usize, hook as usize, bounded(input, "previousEvent", 64)?)),
        _ => None,
    };
    let expected = input.get("expectedCommand").and_then(Value::as_str);
    edit_settings(scope, project, |settings| {
        if let Some((group, hook, previous)) = &at {
            let previous = if previous.is_empty() { event.as_str() } else { previous.as_str() };
            let old = take_hook(settings, previous, *group, *hook, expected)?;
            let mut handler = old.as_object().cloned().unwrap_or_default();
            handler.insert("type".into(), json!("command"));
            handler.insert("command".into(), json!(command));
            match timeout {
                Some(timeout) => handler.insert("timeout".into(), json!(timeout)),
                None => handler.remove("timeout"),
            };
            insert_hook(settings, &event, &matcher, Value::Object(handler));
        } else {
            let mut handler = Map::new();
            handler.insert("type".into(), json!("command"));
            handler.insert("command".into(), json!(command));
            if let Some(timeout) = timeout {
                handler.insert("timeout".into(), json!(timeout));
            }
            insert_hook(settings, &event, &matcher, Value::Object(handler));
        }
        Ok(())
    })
}

fn take_hook(
    settings: &mut Map<String, Value>,
    event: &str,
    group: usize,
    hook: usize,
    expected: Option<&str>,
) -> Result<Value, String> {
    let missing = || "The hook was changed outside the app. Reload and try again.".to_string();
    let events = settings.get_mut("hooks").and_then(Value::as_object_mut).ok_or_else(missing)?;
    let groups = events.get_mut(event).and_then(Value::as_array_mut).ok_or_else(missing)?;
    let entry = groups.get_mut(group).ok_or_else(missing)?;
    let handlers = entry.get_mut("hooks").and_then(Value::as_array_mut).ok_or_else(missing)?;
    let found = handlers.get(hook).ok_or_else(missing)?;
    if expected.is_some_and(|expected| expected != hook_command(found)) {
        return Err(missing());
    }
    let removed = handlers.remove(hook);
    if handlers.is_empty() {
        groups.remove(group);
    }
    if groups.is_empty() {
        events.remove(event);
    }
    if events.is_empty() {
        settings.remove("hooks");
    }
    Ok(removed)
}

fn insert_hook(settings: &mut Map<String, Value>, event: &str, matcher: &str, handler: Value) {
    let events = settings.entry("hooks").or_insert_with(|| json!({}));
    if !events.is_object() {
        *events = json!({});
    }
    let Some(events) = events.as_object_mut() else { return };
    let groups = events.entry(event.to_string()).or_insert_with(|| json!([]));
    if !groups.is_array() {
        *groups = json!([]);
    }
    let Some(groups) = groups.as_array_mut() else { return };
    let same = groups.iter_mut().find(|group| group.get("matcher").and_then(Value::as_str).unwrap_or("") == matcher);
    if let Some(handlers) = same.and_then(|group| group.get_mut("hooks")).and_then(Value::as_array_mut) {
        handlers.push(handler);
        return;
    }
    let mut group = Map::new();
    if !matcher.is_empty() {
        group.insert("matcher".into(), json!(matcher));
    }
    group.insert("hooks".into(), json!([handler]));
    groups.push(Value::Object(group));
}

pub fn remove_hook(input: &Value) -> Result<(), String> {
    let project = input.get("projectFolder").and_then(Value::as_str);
    let scope = Scope::parse(input.get("scope").and_then(Value::as_str).unwrap_or(""))?;
    let event = bounded(input, "event", 64)?;
    let group = input.get("groupIndex").and_then(Value::as_u64).ok_or("groupIndex is missing.")? as usize;
    let hook = input.get("hookIndex").and_then(Value::as_u64).ok_or("hookIndex is missing.")? as usize;
    let expected = input.get("expectedCommand").and_then(Value::as_str);
    edit_settings(scope, project, |settings| take_hook(settings, &event, group, hook, expected).map(|_| ()))
}

pub fn set_value(input: &Value) -> Result<(), String> {
    let project = input.get("projectFolder").and_then(Value::as_str);
    let scope = Scope::parse(input.get("scope").and_then(Value::as_str).unwrap_or(""))?;
    let key = input.get("key").and_then(Value::as_str).unwrap_or("");
    let value = input.get("value").cloned().unwrap_or(Value::Null);
    match key {
        "disableAllHooks" => edit_settings(scope, project, |settings| {
            if value.as_bool() == Some(true) {
                settings.insert(key.into(), json!(true));
            } else {
                settings.remove(key);
            }
            Ok(())
        }),
        "outputStyle" => {
            let style = value.as_str().map(str::trim).filter(|style| !style.is_empty()).map(str::to_string);
            if style.as_ref().is_some_and(|style| style.chars().count() > NAME_LIMIT) {
                return Err("The output style name is too long.".into());
            }
            edit_settings(scope, project, |settings| {
                match style {
                    Some(style) => settings.insert(key.into(), json!(style)),
                    None => settings.remove(key),
                };
                Ok(())
            })
        }
        other => Err(format!("The setting {other} cannot be changed here.")),
    }
}

pub fn set_plugin_enabled(input: &Value) -> Result<(), String> {
    let project = input.get("projectFolder").and_then(Value::as_str);
    let scope = Scope::parse(input.get("scope").and_then(Value::as_str).unwrap_or(""))?;
    let id = bounded(input, "id", TARGET_LIMIT)?;
    if id.is_empty() || id.chars().any(char::is_whitespace) {
        return Err("The plugin id is not valid.".into());
    }
    let enabled = input.get("enabled").and_then(Value::as_bool).unwrap_or(false);
    edit_settings(scope, project, |settings| {
        let plugins = settings.entry("enabledPlugins").or_insert_with(|| json!({}));
        if !plugins.is_object() {
            *plugins = json!({});
        }
        if let Some(plugins) = plugins.as_object_mut() {
            plugins.insert(id, json!(enabled));
        }
        Ok(())
    })
}

fn valid_name(name: &str) -> bool {
    let mut chars = name.chars();
    name.chars().count() <= NAME_LIMIT
        && chars.next().is_some_and(|first| first.is_ascii_alphanumeric())
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_' || c == '.')
        && !name.contains("..")
}

fn markdown_path(scope: Scope, project: Option<&str>, kind: FileKind, name: &str) -> Result<PathBuf, String> {
    if scope == Scope::Local {
        return Err("Subagents and output styles have no local scope.".into());
    }
    if !valid_name(name) {
        return Err("Use only letters, digits, '-', '_' and '.' in the name (at most 64).".into());
    }
    Ok(claude_dir(scope, project)?.join(kind.folder()).join(format!("{name}.md")))
}

pub fn save_file(input: &Value) -> Result<(), String> {
    let project = input.get("projectFolder").and_then(Value::as_str);
    let scope = Scope::parse(input.get("scope").and_then(Value::as_str).unwrap_or(""))?;
    let kind = FileKind::parse(input.get("kind").and_then(Value::as_str).unwrap_or(""))?;
    let name = bounded(input, "name", NAME_LIMIT)?;
    let content = input.get("content").and_then(Value::as_str).unwrap_or("");
    if content.len() > CONTENT_LIMIT {
        return Err("The file is too long.".into());
    }
    let file = markdown_path(scope, project, kind, &name)?;
    let previous = input.get("previousName").and_then(Value::as_str).map(str::trim).filter(|previous| !previous.is_empty());
    match previous {
        Some(previous) if previous != name => {
            if file.exists() {
                return Err(format!("{} already exists.", file.display()));
            }
            let old = markdown_path(scope, project, kind, previous)?;
            write_atomic(&file, content)?;
            backup_once(&old)?;
            if old.exists() {
                std::fs::remove_file(&old).map_err(|error| format!("{} could not be removed: {error}", old.display()))?;
            }
            Ok(())
        }
        Some(_) => write_atomic(&file, content),
        None => {
            if file.exists() {
                return Err(format!("{} already exists.", file.display()));
            }
            write_atomic(&file, content)
        }
    }
}

pub fn delete_file(input: &Value) -> Result<(), String> {
    let project = input.get("projectFolder").and_then(Value::as_str);
    let scope = Scope::parse(input.get("scope").and_then(Value::as_str).unwrap_or(""))?;
    let kind = FileKind::parse(input.get("kind").and_then(Value::as_str).unwrap_or(""))?;
    let name = bounded(input, "name", NAME_LIMIT)?;
    let file = markdown_path(scope, project, kind, &name)?;
    backup_once(&file)?;
    match std::fs::remove_file(&file) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(format!("{} could not be removed: {error}", file.display())),
    }
}

async fn claude_cli() -> Result<crate::providers::cli::CliInfo, String> {
    crate::providers::cli::resolve_cli("claude", None, None).await.map_err(|error| error.message)
}

struct Output {
    ok: bool,
    stdout: String,
    stderr: String,
}

async fn run_cli(args: &[String], cwd: Option<&Path>, timeout: Duration) -> Result<Output, String> {
    let cli = claude_cli().await?;
    let mut command = tokio::process::Command::new(&cli.executable);
    command.args(args).stdin(std::process::Stdio::null()).kill_on_drop(true);
    for (key, value) in crate::providers::cli::cli_path_environment(&cli) {
        command.env(key, value);
    }
    command.env("CI", "1");
    codebot_bridge::process::hide_console(command.as_std_mut());
    if let Some(cwd) = cwd {
        command.current_dir(cwd);
    }
    let output = tokio::time::timeout(timeout, command.output())
        .await
        .map_err(|_| "Claude Code did not finish in time.".to_string())?
        .map_err(|error| format!("Claude Code could not start: {error}"))?;
    Ok(Output {
        ok: output.status.success(),
        stdout: String::from_utf8_lossy(&output.stdout).to_string(),
        stderr: String::from_utf8_lossy(&output.stderr).to_string(),
    })
}

fn last_json_line(text: &str) -> Option<Value> {
    text.lines().rev().map(str::trim).filter(|line| !line.is_empty()).find_map(|line| serde_json::from_str::<Value>(line).ok())
}

pub async fn plugins(project: Option<&str>) -> Value {
    let cwd = project_root(project).ok();
    let list = run_cli(&["plugin".into(), "list".into(), "--json".into()], cwd.as_deref(), LIST_TIMEOUT).await;
    let markets = run_cli(&["plugin".into(), "marketplace".into(), "list".into(), "--json".into()], cwd.as_deref(), LIST_TIMEOUT).await;
    let parse = |result: Result<Output, String>| -> (Value, Option<String>) {
        match result {
            Ok(output) => match serde_json::from_str::<Value>(output.stdout.trim()) {
                Ok(value @ Value::Array(_)) => (value, None),
                Ok(Value::Object(object)) => (object.get("installed").cloned().unwrap_or(json!([])), None),
                _ => {
                    let detail = if output.stderr.trim().is_empty() { output.stdout } else { output.stderr };
                    (json!([]), Some(detail.trim().chars().take(600).collect()))
                }
            },
            Err(error) => (json!([]), Some(error)),
        }
    };
    let (installed, list_error) = parse(list);
    let (marketplaces, market_error) = parse(markets);
    json!({
        "installed": installed,
        "marketplaces": marketplaces,
        "error": list_error.or(market_error),
    })
}

pub async fn plugin_command(input: &Value) -> Result<Value, String> {
    let project = input.get("projectFolder").and_then(Value::as_str);
    let action = input.get("action").and_then(Value::as_str).unwrap_or("");
    let target = bounded(input, "target", TARGET_LIMIT)?;
    if target.is_empty() || target.starts_with('-') || target.chars().any(char::is_control) {
        return Err("The plugin or marketplace is not valid.".into());
    }
    let scope = input.get("scope").and_then(Value::as_str).map(Scope::parse).transpose()?;
    let mut args: Vec<String> = vec!["plugin".into()];
    match action {
        "install" => args.extend(["install".into(), target]),
        "uninstall" => args.extend(["uninstall".into(), target]),
        "update" => args.extend(["update".into(), target]),
        "marketplace-add" => args.extend(["marketplace".into(), "add".into(), target]),
        "marketplace-remove" => args.extend(["marketplace".into(), "remove".into(), target]),
        "marketplace-update" => args.extend(["marketplace".into(), "update".into(), target]),
        other => return Err(format!("Unknown plugin action: {other}.")),
    }
    if let Some(scope) = scope {
        if scope != Scope::User {
            project_root(project)?;
        }
        args.extend(["--scope".into(), scope.as_str().into()]);
    }
    let cwd = project_root(project).ok();
    let output = run_cli(&args, cwd.as_deref(), CLI_TIMEOUT).await?;
    let message = [output.stdout.trim(), output.stderr.trim()]
        .into_iter()
        .filter(|text| !text.is_empty())
        .collect::<Vec<_>>()
        .join("\n");
    let reported = last_json_line(&output.stdout);
    let ok = reported
        .as_ref()
        .and_then(|value| value.get("outcome"))
        .and_then(Value::as_str)
        .map_or(output.ok, |outcome| outcome == "ok");
    Ok(json!({ "ok": ok, "message": message.chars().take(4_000).collect::<String>() }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hooks_keep_unknown_keys_and_round_trip() {
        let mut settings: Map<String, Value> = serde_json::from_value(json!({
            "model": "opus",
            "hooks": { "PreToolUse": [{ "matcher": "Bash", "hooks": [{ "type": "command", "command": "a", "extra": 1 }] }] }
        }))
        .unwrap();
        insert_hook(&mut settings, "PreToolUse", "Bash", json!({ "type": "command", "command": "b" }));
        insert_hook(&mut settings, "Stop", "", json!({ "type": "command", "command": "c" }));
        assert_eq!(settings["hooks"]["PreToolUse"][0]["hooks"].as_array().unwrap().len(), 2);
        let removed = take_hook(&mut settings, "Stop", 0, 0, None).unwrap();
        assert_eq!(removed["command"], "c");
        assert!(settings["hooks"].get("Stop").is_none());
        assert_eq!(settings["model"], "opus");
        assert_eq!(settings["hooks"]["PreToolUse"][0]["hooks"][0]["extra"], 1);
    }

    #[test]
    fn only_the_expected_hook_is_removed() {
        let mut settings: Map<String, Value> = serde_json::from_value(json!({
            "hooks": { "Stop": [{ "hooks": [{ "type": "command", "command": "a" }, { "type": "command", "command": "b" }] }] }
        }))
        .unwrap();
        take_hook(&mut settings, "Stop", 0, 0, Some("a")).unwrap();
        assert!(take_hook(&mut settings, "Stop", 0, 0, Some("a")).is_err());
        assert_eq!(settings["hooks"]["Stop"][0]["hooks"], json!([{ "type": "command", "command": "b" }]));
    }

    #[cfg(unix)]
    #[test]
    fn a_save_keeps_the_link_and_the_permissions() {
        use std::os::unix::fs::PermissionsExt;
        let folder = tempfile::tempdir().unwrap();
        let real = folder.path().join("dotfiles.json");
        let link = folder.path().join("settings.json");
        std::fs::write(&real, "{}").unwrap();
        std::fs::set_permissions(&real, std::fs::Permissions::from_mode(0o600)).unwrap();
        std::os::unix::fs::symlink(&real, &link).unwrap();
        write_atomic(&link, "{\"a\":1}").unwrap();
        assert!(std::fs::symlink_metadata(&link).unwrap().is_symlink());
        assert_eq!(std::fs::read_to_string(&real).unwrap(), "{\"a\":1}");
        assert_eq!(std::fs::metadata(&real).unwrap().permissions().mode() & 0o777, 0o600);
    }

    #[test]
    fn names_stay_inside_the_folder() {
        assert!(valid_name("code-reviewer"));
        assert!(!valid_name("../x"));
        assert!(!valid_name("a/b"));
        assert!(!valid_name(""));
    }
}
