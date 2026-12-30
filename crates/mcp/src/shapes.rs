//! The server lookup of `src/backend/mcp-provider-shapes.ts`: `usableMcpServers` / `usableMcpServer` (the command on
//! the machine, the catalog runner, the endpoint of a web server), `mcpEnvironment`, `mcpLaunchEnvironment`,
//! `needsManagedRuntime` and the command cache (`clearMcpCommandCache`).
//!
//! The provider handoffs of the same file (`claudeMcpServers`, `acpMcpServers`, `codexMcpServers`, ...) are ported in
//! `codebot_runtime::thread_lifecycle::mcp` and `codebot_providers::acp_mcp`; they take [`UsableMcpServer::to_json`].
use crate::js::{self, JsRecord};
use crate::texts::text_with;
use crate::{BoxFuture, Failure};
use codebot_runtime::tools::net::mcp::{McpServerConfig, is_reserved_mcp_server_name};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock, PoisonError};
use std::time::Duration;
use tokio::sync::OnceCell;

/// `COMMAND_FILE_CHECK_MS`.
const COMMAND_FILE_CHECK: Duration = Duration::from_millis(2_000);

/// What `catalogCommand(config)` answers for a catalog app (`null` is `None`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CatalogCommand {
    /// The app's runner is not on the machine yet (`"pending"`).
    Pending,
    Command {
        command: String,
        args: Vec<String>,
    },
}

/// `McpToolRuntimes.catalogCommand`.
pub type CatalogCommandSource = Arc<dyn Fn(&McpServerConfig) -> Option<CatalogCommand> + Send + Sync>;

/// `McpToolRuntimes`: the folders of the app's own tool runtimes, the command aliases (`npx` -> the app's `bunx`), and
/// the runner of catalog apps.
#[derive(Clone, Default)]
pub struct McpToolRuntimes {
    pub bin_directories: Vec<String>,
    pub command_aliases: JsRecord,
    pub catalog_command: Option<CatalogCommandSource>,
}

impl std::fmt::Debug for McpToolRuntimes {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("McpToolRuntimes")
            .field("bin_directories", &self.bin_directories)
            .field("command_aliases", &self.command_aliases)
            .field("catalog_command", &self.catalog_command.is_some())
            .finish()
    }
}

impl McpToolRuntimes {
    /// `NO_MCP_TOOL_RUNTIMES`.
    pub fn none() -> Self {
        Self::default()
    }

    /// The JSON that the runtime engine reads (`options.mcpToolRuntimes`): `{binDirectories, commandAliases}`, and
    /// `catalogCommand: true` when the port `toolRuntimes.catalogCommand` answers.
    pub fn shown(&self) -> Value {
        let mut value =
            json!({ "binDirectories": self.bin_directories, "commandAliases": self.command_aliases.to_json() });
        if self.catalog_command.is_some() {
            value["catalogCommand"] = Value::Bool(true);
        }
        value
    }

    /// `tools.catalogCommand?.(config) ?? null`.
    pub fn catalog_command(&self, config: &McpServerConfig) -> Option<CatalogCommand> {
        self.catalog_command.as_ref().and_then(|source| source(config))
    }

    /// `catalogCommand` as JSON (`{command, args}`, `"pending"` or `null`).
    pub fn catalog_command_json(&self, config: &McpServerConfig) -> Value {
        match self.catalog_command(config) {
            None => Value::Null,
            Some(CatalogCommand::Pending) => json!("pending"),
            Some(CatalogCommand::Command { command, args }) => json!({ "command": command, "args": args }),
        }
    }
}

/// The machine facts that the lookup reads: the home folder (`os.homedir()`) and the login shell's search path
/// (`agentLaunchPath()` of `cli.ts`, which the host keeps).
#[derive(Clone)]
pub struct Platform {
    pub home: String,
    pub launch_path: LaunchPathSource,
}

impl std::fmt::Debug for Platform {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Platform").field("home", &self.home).finish_non_exhaustive()
    }
}

type LaunchPathSource = Arc<dyn Fn() -> BoxFuture<'static, Option<String>> + Send + Sync>;

fn process_launch_path() -> &'static Mutex<Option<LaunchPathSource>> {
    static SOURCE: OnceLock<Mutex<Option<LaunchPathSource>>> = OnceLock::new();
    SOURCE.get_or_init(Mutex::default)
}

/// Sets the process's `agentLaunchPath()` (the agent host gives the login shell lookup of `cli.ts` when it starts).
pub fn set_process_launch_path(source: LaunchPathSource) {
    *process_launch_path().lock().unwrap_or_else(PoisonError::into_inner) = Some(source);
}

impl Platform {
    /// The process's platform: `os.homedir()` (`HOME`) and the launch path that [`set_process_launch_path`] set
    /// (none before that: the app's own `PATH` is used).
    pub fn current() -> Self {
        let home = std::env::home_dir()
            .filter(|home| !home.as_os_str().is_empty())
            .map_or_else(|| "/".to_owned(), |home| home.to_string_lossy().into_owned());
        let source = process_launch_path().lock().unwrap_or_else(PoisonError::into_inner).clone();
        Self { home, launch_path: source.unwrap_or_else(|| Arc::new(|| Box::pin(async { None }))) }
    }

    /// A platform with a fixed search path (tests, and a host without a login shell).
    pub fn fixed(home: &str, launch_path: Option<String>) -> Self {
        Self {
            home: home.to_owned(),
            launch_path: Arc::new(move || {
                let path = launch_path.clone();
                Box::pin(async move { path })
            }),
        }
    }
}

/// `McpEndpoint`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct McpEndpoint {
    pub url: String,
    pub authorization: Option<String>,
    pub proxied: bool,
}

/// `McpEndpoint | McpEndpointRefusal`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EndpointAnswer {
    Endpoint(McpEndpoint),
    Refused(String),
}

/// `McpEndpointSource`: the address and the token of a web server for an agent.
pub trait EndpointSource: Send + Sync {
    fn endpoint<'a>(
        &'a self,
        config: &'a McpServerConfig,
        agent_id: Option<&'a str>,
    ) -> BoxFuture<'a, Result<EndpointAnswer, Failure>>;
}

/// The `reason` of an unusable server.
pub const COMMAND_NOT_FOUND: &str = "command_not_found";
pub const UNUSABLE: &str = "unusable";

/// `ResolvedMcpServer`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedMcpServer {
    pub config: McpServerConfig,
    pub command: String,
    pub args: Vec<String>,
    pub working_directory: String,
    pub path: Option<String>,
    pub url: String,
    pub authorization: Option<String>,
    pub proxied: bool,
}

/// `UsableMcpServer`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UsableMcpServer {
    Resolved(ResolvedMcpServer),
    Unusable { config: McpServerConfig, error: String, reason: &'static str },
}

impl UsableMcpServer {
    pub fn config(&self) -> &McpServerConfig {
        match self {
            UsableMcpServer::Resolved(server) => &server.config,
            UsableMcpServer::Unusable { config, .. } => config,
        }
    }

    /// The TS object; a resolved stdio server also has `environment` (`mcpLaunchEnvironment(server)`), which the
    /// runtime engine reads.
    pub fn to_json(&self) -> Value {
        match self {
            UsableMcpServer::Unusable { config, error, reason } => {
                json!({ "config": config.to_json(), "error": error, "reason": reason })
            }
            UsableMcpServer::Resolved(server) => {
                let mut value = json!({
                    "config": server.config.to_json(),
                    "command": server.command,
                    "args": server.args,
                    "workingDirectory": server.working_directory,
                    "path": server.path,
                    "url": server.url,
                    "authorization": server.authorization,
                    "proxied": server.proxied,
                });
                if server.config.transport == "stdio" {
                    value["environment"] = mcp_launch_environment(server).to_json();
                }
                value
            }
        }
    }
}

/// `process.env[name]` (lossy for a value that is not UTF-8, as Node).
pub fn env_value(name: &str) -> Option<String> {
    if name.is_empty() || name.contains('=') || name.contains('\0') {
        return None;
    }
    std::env::var_os(name).map(|value| value.to_string_lossy().into_owned())
}

/// `mcpEnvironment(config)`: the passed-through variables that are set, then the server's own variables.
pub fn mcp_environment(config: &McpServerConfig) -> JsRecord {
    let mut environment = JsRecord::new();
    for name in &config.env_passthrough {
        if let Some(value) = env_value(name) {
            environment.set(name, &value);
        }
    }
    for pair in &config.env {
        environment.set(&pair.key, &pair.value);
    }
    environment
}

/// `mcpLaunchEnvironment(server)`: [`mcp_environment`] with `PATH` set to the search path of the lookup.
pub fn mcp_launch_environment(server: &ResolvedMcpServer) -> JsRecord {
    let mut environment = mcp_environment(&server.config);
    if let Some(path) = server.path.as_deref().filter(|path| !path.is_empty()) {
        environment.set("PATH", path);
    }
    environment
}

/// `usableMcpServers(configs, tools, endpoint, agentId)`: the enabled servers that are not reserved, looked up at the
/// same time, in the order of `configs`.
pub async fn usable_mcp_servers(
    configs: &[McpServerConfig],
    tools: &McpToolRuntimes,
    endpoint: Option<&dyn EndpointSource>,
    agent_id: Option<&str>,
    platform: &Platform,
) -> Result<Vec<UsableMcpServer>, Failure> {
    let candidates = configs.iter().filter(|config| config.enabled && !is_reserved_mcp_server_name(&config.name));
    let lookups = candidates.map(|config| usable_mcp_server(config, tools, endpoint, agent_id, platform));
    let found = futures_util::future::join_all(lookups).await;
    found.into_iter().collect()
}

/// `usableMcpServer(config, tools, endpoint, agentId)`.
pub async fn usable_mcp_server(
    config: &McpServerConfig,
    tools: &McpToolRuntimes,
    endpoint: Option<&dyn EndpointSource>,
    agent_id: Option<&str>,
    platform: &Platform,
) -> Result<UsableMcpServer, Failure> {
    if config.transport != "stdio" {
        let resolved = match endpoint {
            Some(source) => source.endpoint(config, agent_id).await?,
            None => {
                EndpointAnswer::Endpoint(McpEndpoint { url: config.url.clone(), authorization: None, proxied: false })
            }
        };
        return Ok(match resolved {
            EndpointAnswer::Refused(error) => {
                UsableMcpServer::Unusable { config: config.clone(), error, reason: UNUSABLE }
            }
            EndpointAnswer::Endpoint(found) => UsableMcpServer::Resolved(ResolvedMcpServer {
                config: config.clone(),
                command: String::new(),
                args: Vec::new(),
                working_directory: String::new(),
                path: None,
                url: found.url,
                authorization: found.authorization,
                proxied: found.proxied,
            }),
        });
    }
    let configured = mcp_environment(config).get("PATH").map(str::to_owned);
    let base = match configured {
        Some(path) => Some(path),
        None => (platform.launch_path)().await,
    };
    let path = append_tool_runtimes(base, &tools.bin_directories);
    let resolved = |command: String, args: Vec<String>| {
        UsableMcpServer::Resolved(ResolvedMcpServer {
            config: config.clone(),
            command,
            args,
            working_directory: expand_home_path(&config.working_directory, &platform.home),
            path: path.clone(),
            url: String::new(),
            authorization: None,
            proxied: false,
        })
    };
    if let Some(CatalogCommand::Command { command, args }) = tools.catalog_command(config) {
        let mut all = args;
        all.extend(config.args.iter().cloned());
        return Ok(resolved(command, all));
    }
    let found = match resolve_mcp_command(&config.command, path.as_deref(), &platform.home).await {
        Some(command) => Some(command),
        None => tools.command_aliases.get(codebot_runtime::js_text::js_trim(&config.command)).map(str::to_owned),
    };
    Ok(match found.filter(|command| !command.is_empty()) {
        Some(command) => resolved(command, config.args.clone()),
        None => UsableMcpServer::Unusable {
            config: config.clone(),
            error: text_with("error.backend.mcpCommandNotFound", &[("command", config.command.as_str().into())]),
            reason: COMMAND_NOT_FOUND,
        },
    })
}

/// `appendToolRuntimes(path, binDirectories)`.
fn append_tool_runtimes(path: Option<String>, bin_directories: &[String]) -> Option<String> {
    if bin_directories.is_empty() {
        return path;
    }
    let base = path.or_else(|| env_value("PATH")).unwrap_or_default();
    let mut entries: Vec<String> =
        base.split(js::DELIMITER).filter(|entry| !entry.is_empty()).map(str::to_owned).collect();
    for directory in bin_directories {
        if !entries.contains(directory) {
            entries.push(directory.clone());
        }
    }
    Some(entries.join(js::DELIMITER))
}

/// `expandHomePath(value)`: `~` and `~/...` start at the home folder; anything else is only trimmed.
pub fn expand_home_path(value: &str, home: &str) -> String {
    let trimmed = codebot_runtime::js_text::js_trim(value);
    if trimmed != "~" && !trimmed.starts_with("~/") && !(cfg!(windows) && trimmed.starts_with("~\\")) {
        return trimmed.to_owned();
    }
    let rest = trimmed.get(2..).unwrap_or("");
    if rest.is_empty() { js::normalize(home) } else { js::join(&[home, rest]) }
}

type CommandCell = Arc<OnceCell<Option<String>>>;

fn resolved_commands() -> &'static Mutex<HashMap<String, CommandCell>> {
    static COMMANDS: OnceLock<Mutex<HashMap<String, CommandCell>>> = OnceLock::new();
    COMMANDS.get_or_init(Mutex::default)
}

/// `clearMcpCommandCache()`.
pub fn clear_mcp_command_cache() {
    resolved_commands().lock().unwrap_or_else(PoisonError::into_inner).clear();
}

/// `resolveMcpCommand(command, path)`: an absolute command that exists, a relative one (`./x`) as it is, or the first
/// executable of that name on the search path. A found name is kept until [`clear_mcp_command_cache`]; lookups of the
/// same name and path at the same time share one.
async fn resolve_mcp_command(command: &str, path: Option<&str>, home: &str) -> Option<String> {
    let trimmed = expand_home_path(command, home);
    if trimmed.is_empty() {
        return None;
    }
    if is_full_path(&trimmed) {
        return if is_missing_command_file(&trimmed).await { None } else { Some(trimmed) };
    }
    if trimmed.starts_with('.') {
        return Some(trimmed);
    }
    let key = format!("{}\u{0}{trimmed}", path.unwrap_or(""));
    let cell = {
        let mut commands = resolved_commands().lock().unwrap_or_else(PoisonError::into_inner);
        Arc::clone(commands.entry(key.clone()).or_default())
    };
    let value = cell.get_or_init(|| look_up_mcp_command(trimmed.clone(), path.map(str::to_owned))).await.clone();
    if value.is_none() {
        let mut commands = resolved_commands().lock().unwrap_or_else(PoisonError::into_inner);
        if commands.get(&key).is_some_and(|kept| Arc::ptr_eq(kept, &cell)) {
            commands.remove(&key);
        }
    }
    value
}

/// `isMissingCommandFile(command)`: `access(command)` fails with ENOENT or ENOTDIR (a check that takes over 2 seconds
/// counts as present).
async fn is_missing_command_file(command: &str) -> bool {
    let path = command.to_owned();
    let check = tokio::task::spawn_blocking(move || match std::fs::symlink_metadata(&path) {
        Ok(_) => std::fs::metadata(&path).err().is_some_and(|error| is_missing(&error)),
        Err(error) => is_missing(&error),
    });
    matches!(tokio::time::timeout(COMMAND_FILE_CHECK, check).await, Ok(Ok(true)))
}

fn is_missing(error: &std::io::Error) -> bool {
    error.kind() == std::io::ErrorKind::NotFound || error.raw_os_error() == Some(nix_enotdir())
}

#[cfg(unix)]
fn nix_enotdir() -> i32 {
    nix::errno::Errno::ENOTDIR as i32
}

#[cfg(not(unix))]
fn nix_enotdir() -> i32 {
    -1
}

/// `lookUpMcpCommand(name, path)`: the first folder of the search path (absolute folders only) where `name` is an
/// executable file. A check that takes over 2 seconds ends the look in that folder.
async fn look_up_mcp_command(name: String, path: Option<String>) -> Option<String> {
    if name.contains('/') || (cfg!(windows) && name.contains('\\')) {
        return None;
    }
    let value = path.or_else(|| env_value("PATH")).unwrap_or_default();
    let names = command_file_names(&name);
    for folder in value.split(js::DELIMITER) {
        if !is_full_path(folder) {
            continue;
        }
        for name in &names {
            let candidate = if cfg!(windows) {
                std::path::Path::new(folder).join(name).to_string_lossy().into_owned()
            } else {
                js::join(&[folder, name])
            };
            let probe = candidate.clone();
            let check = tokio::task::spawn_blocking(move || is_executable(&probe));
            match tokio::time::timeout(COMMAND_FILE_CHECK, check).await {
                Err(_) => break,
                Ok(found) => {
                    if found.unwrap_or(false) {
                        return Some(candidate);
                    }
                }
            }
        }
    }
    None
}

fn is_full_path(path: &str) -> bool {
    js::is_absolute(path) || (cfg!(windows) && std::path::Path::new(path).is_absolute())
}

fn command_file_names(name: &str) -> Vec<String> {
    if !cfg!(windows) {
        return vec![name.to_owned()];
    }
    let extensions = env_value("PATHEXT").unwrap_or_else(|| ".COM;.EXE;.BAT;.CMD".to_owned()).to_ascii_lowercase();
    let extensions: Vec<&str> = extensions.split(';').filter(|extension| !extension.is_empty()).collect();
    let lower = name.to_ascii_lowercase();
    if extensions.iter().any(|extension| lower.ends_with(extension)) {
        return vec![name.to_owned()];
    }
    extensions.iter().map(|extension| format!("{name}{extension}")).collect()
}

/// `isExecutable(path)` of `cli.ts`: `access(path, X_OK)` and a regular file.
pub fn is_executable(path: &str) -> bool {
    #[cfg(unix)]
    if nix::unistd::access(path, nix::unistd::AccessFlags::X_OK).is_err() {
        return false;
    }
    std::fs::metadata(path).is_ok_and(|metadata| metadata.is_file())
}

/// `needsManagedRuntime(config, tools)`: a stdio server whose runner is the app's own and not ready yet, or whose
/// command is a bare name that the machine does not have.
pub async fn needs_managed_runtime(
    config: &McpServerConfig,
    tools: &McpToolRuntimes,
    platform: &Platform,
) -> Result<bool, Failure> {
    if config.transport != "stdio" {
        return Ok(false);
    }
    if tools.catalog_command(config) == Some(CatalogCommand::Pending) {
        return Ok(true);
    }
    if is_full_path(&expand_home_path(&config.command, &platform.home)) {
        return Ok(false);
    }
    let resolved = usable_mcp_server(config, tools, None, None, platform).await?;
    Ok(matches!(resolved, UsableMcpServer::Unusable { reason, .. } if reason == COMMAND_NOT_FOUND))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(unix)]
    use std::os::unix::fs::PermissionsExt;

    fn stdio(command: &str) -> McpServerConfig {
        McpServerConfig {
            id: "mcp-1".into(),
            name: "Local".into(),
            transport: "stdio".into(),
            enabled: true,
            command: command.into(),
            args: vec!["--x".into()],
            env: vec![],
            env_passthrough: vec![],
            working_directory: " ~/work ".into(),
            url: String::new(),
            headers: vec![],
        }
    }

    // Unix paths, the `:` separator and the execute bit.
    #[cfg(unix)]
    #[tokio::test]
    async fn finds_commands_on_the_path_and_aliases() {
        let folder = tempfile::tempdir().expect("folder");
        let bin = folder.path().join("bin");
        std::fs::create_dir(&bin).expect("bin");
        let tool = bin.join("tool");
        std::fs::write(&tool, "#!/bin/sh\n").expect("tool");
        std::fs::set_permissions(&tool, std::fs::Permissions::from_mode(0o755)).expect("mode");
        let plain = bin.join("plain");
        std::fs::write(&plain, "").expect("plain");
        let bin_text = bin.display().to_string();
        let platform = Platform::fixed("/home/u", Some(format!("relative:{bin_text}")));
        let tools = McpToolRuntimes::default();
        let UsableMcpServer::Resolved(found) =
            usable_mcp_server(&stdio("tool"), &tools, None, None, &platform).await.expect("lookup")
        else {
            panic!("not found");
        };
        assert_eq!(found.command, format!("{bin_text}/tool"));
        assert_eq!(found.working_directory, "/home/u/work");
        assert_eq!(found.path.as_deref(), Some(format!("relative:{bin_text}").as_str()));
        let missing = usable_mcp_server(&stdio("plain"), &tools, None, None, &platform).await.expect("lookup");
        assert!(matches!(missing, UsableMcpServer::Unusable { reason: COMMAND_NOT_FOUND, .. }));
        let mut aliases = JsRecord::new();
        aliases.set("plain", "/opt/bunx");
        let aliased =
            McpToolRuntimes { bin_directories: vec!["/opt".into()], command_aliases: aliases, catalog_command: None };
        let UsableMcpServer::Resolved(alias) =
            usable_mcp_server(&stdio(" plain "), &aliased, None, None, &platform).await.expect("lookup")
        else {
            panic!("no alias");
        };
        assert_eq!(alias.command, "/opt/bunx");
        assert_eq!(alias.path.as_deref(), Some(format!("relative:{bin_text}:/opt").as_str()));
        assert!(needs_managed_runtime(&stdio("plain"), &tools, &platform).await.expect("check"));
        assert!(!needs_managed_runtime(&stdio("/abs/plain"), &tools, &platform).await.expect("check"));
        let gone = usable_mcp_server(&stdio("/no/such/file"), &tools, None, None, &platform).await.expect("lookup");
        assert!(matches!(gone, UsableMcpServer::Unusable { .. }));
        clear_mcp_command_cache();
    }

    #[test]
    fn the_process_has_the_home_folder_of_the_system() {
        let home = std::env::home_dir().unwrap();
        assert_eq!(Platform::current().home, home.to_string_lossy());
    }

    #[test]
    fn expands_the_home_folder() {
        assert_eq!(expand_home_path("~", "/home/u"), "/home/u");
        assert_eq!(expand_home_path(" ~/a/../b ", "/home/u"), "/home/u/b");
        assert_eq!(expand_home_path("~x/a", "/home/u"), "~x/a");
    }
}
