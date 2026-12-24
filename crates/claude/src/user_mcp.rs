use serde_json::{Map, Value, json};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

const MAX_PROJECTS: usize = 200;
const MASK: &str = "••••";
const APP_RESERVED_NAMES: [&str; 3] = ["codebot", "codebot_browser", "computer_use"];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Scope {
    Local,
    Project,
    User,
    Plugin,
}

impl Scope {
    pub fn as_str(self) -> &'static str {
        match self {
            Scope::Local => "local",
            Scope::Project => "project",
            Scope::User => "user",
            Scope::Plugin => "plugin",
        }
    }
}

#[derive(Debug, Clone)]
pub struct UserMcpServer {
    pub key: String,
    pub name: String,
    pub scope: Scope,
    pub project: Option<String>,
    pub plugin: Option<String>,
    pub config: Map<String, Value>,
    pub approved: bool,
}

impl UserMcpServer {
    pub fn transport(&self) -> &str {
        match self.config.get("type").and_then(Value::as_str) {
            Some(kind) if !kind.is_empty() => kind,
            _ if self.config.contains_key("url") => "http",
            _ => "stdio",
        }
    }

    pub fn default_enabled(&self) -> bool {
        self.approved
    }
}

#[derive(Debug, Clone, Default)]
pub struct UserMcpChoice {
    pub switches: HashMap<String, bool>,
    pub app_names: Vec<String>,
    pub locations: Option<Locations>,
}

impl UserMcpChoice {
    pub fn enabled(&self, server: &UserMcpServer) -> bool {
        self.switches.get(&server.key).copied().unwrap_or_else(|| server.default_enabled())
    }

    pub fn app_has(&self, name: &str) -> bool {
        let wanted = name.trim().to_lowercase();
        APP_RESERVED_NAMES.contains(&wanted.as_str())
            || self.app_names.iter().any(|known| known.trim().to_lowercase() == wanted)
    }
}

#[derive(Debug, Clone)]
pub struct Locations {
    pub claude_json: PathBuf,
    pub config_directory: PathBuf,
}

impl Locations {
    pub fn new(home: &Path, config_directory_variable: Option<&str>) -> Self {
        match config_directory_variable.filter(|value| !value.is_empty()) {
            Some(folder) => {
                let folder = PathBuf::from(folder);
                Self { claude_json: folder.join(".claude.json"), config_directory: folder }
            }
            None => Self { claude_json: home.join(".claude.json"), config_directory: home.join(".claude") },
        }
    }
}

fn read_object(path: &Path) -> Map<String, Value> {
    let Ok(text) = std::fs::read_to_string(path) else { return Map::new() };
    match serde_json::from_str::<Value>(&text) {
        Ok(Value::Object(map)) => map,
        _ => Map::new(),
    }
}

fn server_map(value: Option<&Value>) -> Vec<(String, Map<String, Value>)> {
    let Some(Value::Object(servers)) = value else { return Vec::new() };
    servers
        .iter()
        .filter_map(|(name, config)| match config {
            Value::Object(config) if !name.trim().is_empty() => Some((name.clone(), config.clone())),
            _ => None,
        })
        .collect()
}

fn mcp_json_servers(path: &Path) -> Vec<(String, Map<String, Value>)> {
    let file = read_object(path);
    if file.contains_key("mcpServers") {
        return server_map(file.get("mcpServers"));
    }
    server_map(Some(&Value::Object(file)))
}

fn strings(value: Option<&Value>) -> Vec<String> {
    value.and_then(Value::as_array).map(|list| list.iter().filter_map(Value::as_str).map(str::to_string).collect()).unwrap_or_default()
}

struct Approval {
    all: bool,
    enabled: Vec<String>,
    disabled: Vec<String>,
}

impl Approval {
    fn read(sources: &[&Map<String, Value>]) -> Self {
        let mut approval = Self { all: false, enabled: Vec::new(), disabled: Vec::new() };
        for source in sources {
            if source.get("enableAllProjectMcpServers").and_then(Value::as_bool) == Some(true) {
                approval.all = true;
            }
            approval.enabled.extend(strings(source.get("enabledMcpjsonServers")));
            approval.disabled.extend(strings(source.get("disabledMcpjsonServers")));
        }
        approval
    }

    fn allows(&self, name: &str) -> bool {
        !self.disabled.iter().any(|known| known == name) && (self.all || self.enabled.iter().any(|known| known == name))
    }
}

fn substitute(value: &Value, from: &str, to: &str) -> Value {
    match value {
        Value::String(text) => Value::String(text.replace(from, to)),
        Value::Array(list) => Value::Array(list.iter().map(|item| substitute(item, from, to)).collect()),
        Value::Object(map) => Value::Object(map.iter().map(|(key, item)| (key.clone(), substitute(item, from, to))).collect()),
        other => other.clone(),
    }
}

fn safe_name(text: &str) -> String {
    text.chars().map(|c| if c.is_ascii_alphanumeric() || c == '-' || c == '_' { c } else { '_' }).collect()
}

fn plugin_servers(locations: &Locations, user_settings: &Map<String, Value>) -> Vec<UserMcpServer> {
    let enabled = user_settings.get("enabledPlugins").and_then(Value::as_object).cloned().unwrap_or_default();
    let installed = read_object(&locations.config_directory.join("plugins").join("installed_plugins.json"));
    let Some(Value::Object(plugins)) = installed.get("plugins") else { return Vec::new() };
    let mut out = Vec::new();
    for (id, entries) in plugins {
        if enabled.get(id).and_then(Value::as_bool) != Some(true) {
            continue;
        }
        let entries: Vec<&Value> = match entries {
            Value::Array(list) => list.iter().collect(),
            single @ Value::Object(_) => vec![single],
            _ => continue,
        };
        let Some(install) = entries.iter().find(|entry| {
            entry.get("scope").and_then(Value::as_str).is_none_or(|scope| scope == "user")
        }) else {
            continue;
        };
        let Some(install_path) = install.get("installPath").and_then(Value::as_str) else { continue };
        let root = PathBuf::from(install_path);
        let plugin = id.split('@').next().unwrap_or(id).to_string();
        let mut servers = mcp_json_servers(&root.join(".mcp.json"));
        if servers.is_empty() {
            let manifest = read_object(&root.join(".claude-plugin").join("plugin.json"));
            servers = match manifest.get("mcpServers") {
                Some(Value::String(relative)) => mcp_json_servers(&root.join(relative)),
                other => server_map(other),
            };
        }
        for (name, config) in servers {
            let config = match substitute(&Value::Object(config), "${CLAUDE_PLUGIN_ROOT}", install_path) {
                Value::Object(map) => map,
                _ => continue,
            };
            out.push(UserMcpServer {
                key: format!("plugin:{plugin}:{name}"),
                name: format!("plugin_{}_{}", safe_name(&plugin), safe_name(&name)),
                scope: Scope::Plugin,
                project: None,
                plugin: Some(plugin.clone()),
                config,
                approved: true,
            });
        }
    }
    out
}

fn project_servers(project: &str, entry: Option<&Map<String, Value>>, user_settings: &Map<String, Value>) -> Vec<UserMcpServer> {
    let folder = Path::new(project);
    let shared = read_object(&folder.join(".claude").join("settings.json"));
    let local = read_object(&folder.join(".claude").join("settings.local.json"));
    let empty = Map::new();
    let approval = Approval::read(&[user_settings, &shared, &local, entry.unwrap_or(&empty)]);
    mcp_json_servers(&folder.join(".mcp.json"))
        .into_iter()
        .map(|(name, config)| UserMcpServer {
            key: format!("project:{project}:{name}"),
            approved: approval.allows(&name),
            name,
            scope: Scope::Project,
            project: Some(project.to_string()),
            plugin: None,
            config,
        })
        .collect()
}

fn local_servers(project: &str, entry: &Map<String, Value>) -> Vec<UserMcpServer> {
    server_map(entry.get("mcpServers"))
        .into_iter()
        .map(|(name, config)| UserMcpServer {
            key: format!("local:{project}:{name}"),
            name,
            scope: Scope::Local,
            project: Some(project.to_string()),
            plugin: None,
            config,
            approved: true,
        })
        .collect()
}

fn user_servers(claude_json: &Map<String, Value>) -> Vec<UserMcpServer> {
    server_map(claude_json.get("mcpServers"))
        .into_iter()
        .map(|(name, config)| UserMcpServer {
            key: format!("user:{name}"),
            name,
            scope: Scope::User,
            project: None,
            plugin: None,
            config,
            approved: true,
        })
        .collect()
}

pub fn all(locations: &Locations) -> Vec<UserMcpServer> {
    let claude_json = read_object(&locations.claude_json);
    let user_settings = read_object(&locations.config_directory.join("settings.json"));
    let mut out = user_servers(&claude_json);
    if let Some(Value::Object(projects)) = claude_json.get("projects") {
        for (project, entry) in projects.iter().take(MAX_PROJECTS) {
            let Value::Object(entry) = entry else { continue };
            out.extend(local_servers(project, entry));
            out.extend(project_servers(project, Some(entry), &user_settings));
        }
    }
    out.extend(plugin_servers(locations, &user_settings));
    out
}

pub fn for_folder(locations: &Locations, cwd: &str) -> Vec<UserMcpServer> {
    let claude_json = read_object(&locations.claude_json);
    let user_settings = read_object(&locations.config_directory.join("settings.json"));
    let projects = claude_json.get("projects").and_then(Value::as_object);
    let entry = projects.and_then(|projects| projects.get(cwd)).and_then(Value::as_object);
    let mut ordered: Vec<UserMcpServer> = Vec::new();
    if let Some(entry) = entry {
        ordered.extend(local_servers(cwd, entry));
    }
    let mut folder = Some(Path::new(cwd));
    while let Some(current) = folder {
        let key = current.to_string_lossy().into_owned();
        let own = projects.and_then(|projects| projects.get(&key)).and_then(Value::as_object);
        let found = project_servers(&key, entry.or(own), &user_settings);
        ordered.extend(found);
        folder = current.parent();
    }
    ordered.extend(user_servers(&claude_json));
    ordered.extend(plugin_servers(locations, &user_settings));
    ordered
}

pub fn shadowed_by_scope(servers: &[UserMcpServer]) -> HashSet<String> {
    let mut seen: HashSet<(Option<String>, String)> = HashSet::new();
    let mut shadowed = HashSet::new();
    for server in servers {
        if !seen.insert((server.project.clone(), server.name.clone())) {
            shadowed.insert(server.key.clone());
        }
    }
    shadowed
}

pub fn launch_servers(servers: &[UserMcpServer], choice: &UserMcpChoice, taken: &[String]) -> Map<String, Value> {
    let mut out = Map::new();
    for server in servers {
        if !choice.enabled(server) || choice.app_has(&server.name) || taken.iter().any(|name| name == &server.name) {
            continue;
        }
        if out.contains_key(&server.name) {
            continue;
        }
        out.insert(server.name.clone(), Value::Object(server.config.clone()));
    }
    out
}

fn masked_pairs(value: Option<&Value>) -> Vec<Value> {
    value
        .and_then(Value::as_object)
        .map(|pairs| pairs.keys().map(|key| json!({ "key": key, "value": MASK })).collect())
        .unwrap_or_default()
}

fn display_url(raw: &str) -> String {
    let Some((scheme, rest)) = raw.split_once("://") else { return MASK.to_string() };
    let rest = rest.split(['?', '#']).next().unwrap_or("");
    let (authority, path) = match rest.find('/') {
        Some(index) => rest.split_at(index),
        None => (rest, ""),
    };
    let host = authority.rsplit('@').next().unwrap_or("");
    format!("{scheme}://{host}{path}")
}

fn target(server: &UserMcpServer) -> String {
    if let Some(url) = server.config.get("url").and_then(Value::as_str) {
        return display_url(url);
    }
    server.config.get("command").and_then(Value::as_str).unwrap_or("").to_string()
}

pub fn summary(server: &UserMcpServer, choice: &UserMcpChoice, shadowed: &HashSet<String>) -> Value {
    let env = masked_pairs(server.config.get("env"));
    let headers = masked_pairs(server.config.get("headers"));
    let args = server.config.get("args").and_then(Value::as_array).map_or(0, Vec::len);
    json!({
        "key": server.key,
        "name": server.name,
        "scope": server.scope.as_str(),
        "project": server.project,
        "plugin": server.plugin,
        "transport": server.transport(),
        "target": target(server),
        "argCount": args,
        "env": env,
        "headers": headers,
        "enabled": choice.enabled(server),
        "approved": server.approved,
        "appServerWins": choice.app_has(&server.name),
        "shadowed": shadowed.contains(&server.key),
        "importable": importable(server),
    })
}

pub fn importable(server: &UserMcpServer) -> bool {
    matches!(server.transport(), "stdio" | "http")
}

fn expand(text: &str, environment: &dyn Fn(&str) -> Option<String>) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(start) = rest.find("${") {
        let Some(length) = rest[start + 2..].find('}') else { break };
        let inner = &rest[start + 2..start + 2 + length];
        let (name, fallback) = match inner.split_once(":-") {
            Some((name, fallback)) => (name, Some(fallback)),
            None => (inner, None),
        };
        let valid = !name.is_empty() && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_');
        out.push_str(&rest[..start]);
        match (valid, environment(name).or_else(|| fallback.map(str::to_string))) {
            (true, Some(value)) => out.push_str(&value),
            _ => out.push_str(&rest[start..start + 3 + length]),
        }
        rest = &rest[start + 3 + length..];
    }
    out.push_str(rest);
    out
}

fn self_reference(key: &str, value: &str) -> bool {
    value == format!("${{{key}}}") || value == format!("${key}")
}

fn pairs(value: Option<&Value>, environment: &dyn Fn(&str) -> Option<String>) -> Vec<Value> {
    value
        .and_then(Value::as_object)
        .map(|pairs| {
            pairs
                .iter()
                .filter(|(key, _)| !key.trim().is_empty())
                .map(|(key, value)| {
                    let text = value.as_str().map_or_else(|| value.to_string(), str::to_string);
                    json!({ "key": key, "value": expand(&text, environment) })
                })
                .collect()
        })
        .unwrap_or_default()
}

pub fn app_config(server: &UserMcpServer, id: &str) -> Option<Value> {
    app_config_with(server, id, &|name| std::env::var(name).ok())
}

pub fn app_config_with(
    server: &UserMcpServer,
    id: &str,
    environment: &dyn Fn(&str) -> Option<String>,
) -> Option<Value> {
    if !importable(server) {
        return None;
    }
    let text = |key: &str| expand(server.config.get(key).and_then(Value::as_str).unwrap_or(""), environment);
    let stdio = server.transport() == "stdio";
    if !stdio {
        return Some(json!({
            "id": id,
            "name": server.name,
            "transport": "http",
            "enabled": true,
            "command": "",
            "args": [],
            "env": [],
            "envPassthrough": [],
            "workingDirectory": "",
            "url": text("url"),
            "headers": pairs(server.config.get("headers"), environment),
        }));
    }
    let mut env = Vec::new();
    let mut passthrough = Vec::new();
    if let Some(entries) = server.config.get("env").and_then(Value::as_object) {
        for (key, value) in entries {
            if key.trim().is_empty() {
                continue;
            }
            match value.as_str() {
                Some(value) if self_reference(key, value) => passthrough.push(key.clone()),
                Some(value) => env.push(json!({ "key": key, "value": expand(value, environment) })),
                None => env.push(json!({ "key": key, "value": value.to_string() })),
            }
        }
    }
    let args: Vec<String> = strings(server.config.get("args")).iter().map(|arg| expand(arg, environment)).collect();
    let working_directory = match text("cwd") {
        cwd if !cwd.is_empty() => cwd,
        _ if matches!(server.scope, Scope::Local | Scope::Project) => server.project.clone().unwrap_or_default(),
        _ => String::new(),
    };
    Some(json!({
        "id": id,
        "name": server.name,
        "transport": "stdio",
        "enabled": true,
        "command": text("command"),
        "args": args,
        "env": env,
        "envPassthrough": passthrough,
        "workingDirectory": working_directory,
        "url": "",
        "headers": [],
    }))
}

pub fn write_launch_file(folder: &Path, thread_id: &str, servers: &Map<String, Value>) -> std::io::Result<PathBuf> {
    std::fs::create_dir_all(folder)?;
    let path = folder.join(format!("{}.json", safe_name(thread_id)));
    let text = serde_json::to_string(&json!({ "mcpServers": servers })).unwrap_or_default();
    #[cfg(unix)]
    {
        use std::io::Write;
        use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
        let _ = std::fs::set_permissions(folder, std::fs::Permissions::from_mode(0o700));
        let mut file = std::fs::OpenOptions::new().write(true).create(true).truncate(true).mode(0o600).open(&path)?;
        file.write_all(text.as_bytes())?;
    }
    #[cfg(not(unix))]
    std::fs::write(&path, text)?;
    Ok(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write(path: &Path, value: Value) {
        std::fs::create_dir_all(path.parent().expect("parent")).expect("folder");
        std::fs::write(path, value.to_string()).expect("write");
    }

    #[test]
    fn reads_every_scope_and_masks_secrets() {
        let home = tempfile::tempdir().expect("home");
        let project = home.path().join("work");
        let project_key = project.to_string_lossy().into_owned();
        let plugin_root = home.path().join("plugin-root");
        write(&home.path().join(".claude.json"), json!({
            "mcpServers": { "docs": { "type": "http", "url": "https://u:p@example.com/mcp?token=abc", "headers": { "Authorization": "Bearer abc" } } },
            "projects": { project_key.clone(): { "mcpServers": { "db": { "command": "db-mcp", "args": ["--key", "abc"], "env": { "DB_PASSWORD": "abc" } } }, "enabledMcpjsonServers": ["shared"] } }
        }));
        write(&project.join(".mcp.json"), json!({ "mcpServers": { "shared": { "command": "shared-mcp" }, "unapproved": { "command": "x" } } }));
        write(&home.path().join(".claude/settings.json"), json!({ "enabledPlugins": { "gh@market": true } }));
        write(&home.path().join(".claude/plugins/installed_plugins.json"), json!({
            "version": 2, "plugins": { "gh@market": [{ "scope": "user", "installPath": plugin_root.to_string_lossy() }] }
        }));
        write(&plugin_root.join(".mcp.json"), json!({ "gh": { "command": "${CLAUDE_PLUGIN_ROOT}/bin/gh" } }));
        let locations = Locations::new(home.path(), None);
        let servers = all(&locations);
        let keys: Vec<&str> = servers.iter().map(|server| server.key.as_str()).collect();
        assert!(keys.contains(&"user:docs"));
        assert!(keys.contains(&format!("local:{project_key}:db").as_str()));
        assert!(keys.contains(&format!("project:{project_key}:shared").as_str()));
        assert!(keys.contains(&"plugin:gh:gh"));
        let choice = UserMcpChoice::default();
        let shadowed = shadowed_by_scope(&servers);
        let text = servers.iter().map(|server| summary(server, &choice, &shadowed).to_string()).collect::<String>();
        assert!(!text.contains("abc"));
        let unapproved = servers.iter().find(|server| server.name == "unapproved").expect("unapproved");
        assert!(!choice.enabled(unapproved));
        let launch = launch_servers(&for_folder(&locations, &project_key), &choice, &[]);
        assert!(launch.contains_key("db") && launch.contains_key("shared") && launch.contains_key("docs"));
        assert!(!launch.contains_key("unapproved"));
        assert_eq!(launch["plugin_gh_gh"]["command"], json!(format!("{}/bin/gh", plugin_root.display())));
        let mut off = UserMcpChoice { app_names: vec!["Docs".into()], ..UserMcpChoice::default() };
        off.switches.insert(format!("local:{project_key}:db"), false);
        let launch = launch_servers(&for_folder(&locations, &project_key), &off, &[]);
        assert!(!launch.contains_key("db") && !launch.contains_key("docs"));
    }
    #[test]
    fn an_import_keeps_the_env_headers_and_the_project_folder() {
        let home = tempfile::tempdir().expect("home");
        let project = home.path().join("work");
        let project_key = project.to_string_lossy().into_owned();
        write(&home.path().join(".claude.json"), json!({
            "mcpServers": {
                "docs": { "type": "http", "url": "https://example.com/${PATH_PART:-mcp}", "headers": { "Authorization": "Bearer ${DOCS_TOKEN}" } },
                "old": { "type": "sse", "url": "https://example.com/sse" }
            },
            "projects": { project_key.clone(): { "mcpServers": { "db": { "command": "npx", "args": ["db-mcp", "${HOME_DIR}"], "env": { "DB_PASSWORD": "abc", "API_KEY": "${API_KEY}" } } } } }
        }));
        let servers = all(&Locations::new(home.path(), None));
        let environment = |name: &str| match name {
            "DOCS_TOKEN" => Some("t0k".to_string()),
            "HOME_DIR" => Some("/h".to_string()),
            _ => None,
        };
        let docs = servers.iter().find(|server| server.name == "docs").expect("docs");
        let config = app_config_with(docs, "", &environment).expect("http config");
        assert_eq!(config["url"], json!("https://example.com/mcp"));
        assert_eq!(config["headers"], json!([{ "key": "Authorization", "value": "Bearer t0k" }]));
        let db = servers.iter().find(|server| server.name == "db").expect("db");
        let config = app_config_with(db, "", &environment).expect("stdio config");
        assert_eq!(config["command"], json!("npx"));
        assert_eq!(config["args"], json!(["db-mcp", "/h"]));
        assert_eq!(config["env"], json!([{ "key": "DB_PASSWORD", "value": "abc" }]));
        assert_eq!(config["envPassthrough"], json!(["API_KEY"]));
        assert_eq!(config["workingDirectory"], json!(project_key));
        let old = servers.iter().find(|server| server.name == "old").expect("old");
        assert!(app_config_with(old, "", &environment).is_none());
        assert!(importable(db) && importable(docs) && !importable(old));
    }
}
