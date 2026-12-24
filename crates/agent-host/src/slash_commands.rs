//! The slash commands of the agents (`src/backend/slash-commands/slash-commands.ts`, `slash-command-catalog.ts`,
//! `slash-command-entries.ts`, `slash-command-screens.ts`): the list behind the composer's `/` menu.
//!
//! - `listSlashCommands(input)`: the live list of the chat's provider session when it has one, else the saved list of
//!   the engine (`slash-commands.json` in the data folder), with the Claude project and user commands and skills read
//!   from their folders.
//! - A provider session reports its commands with `codebot/slashCommands/updated` (Claude and the ACP providers). The
//!   live list of the chat changes, the saved list of the engine follows a newer engine, and the renderer gets
//!   `slash-commands:changed` (the service event `slashCommandsChanged`).
//! - A new Claude Code version (the provider status) runs `codebot/slashCommands/probe` once, so the saved built-in
//!   commands follow each CLI update before a session starts.
//!
//! Owner: RT-WIRE3.
use crate::error::{AgentError, AgentResult};
use crate::host::AgentHost;
use crate::ports::SharedClient;
use codebot_runtime::agent_client::Notification;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet, VecDeque};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

/// `SLASH_COMMAND_CATALOG_FILE`.
pub const CATALOG_FILE: &str = "slash-commands.json";
/// The service event that the core sends to the renderer as `slash-commands:changed`.
pub const CHANGED_EVENT: &str = "slashCommandsChanged";
const UPDATED_METHOD: &str = "codebot/slashCommands/updated";
const PROBE_METHOD: &str = "codebot/slashCommands/probe";
const CUSTOM_METHOD: &str = "codebot/slashCommands/custom";
const CLAUDE_ENGINE: &str = "claude";
const CODEX_ENGINE: &str = "codex";
const CODEX_SKILLS_TIMEOUT: Duration = Duration::from_secs(5);
const CUSTOM_LISTING_TIMEOUT: Duration = Duration::from_secs(5);
const PROBE_TIMEOUT: Duration = Duration::from_secs(60);
const PENDING_REPORT_LIMIT: usize = 50;
const HOST_RESUME_COMMAND: &str = "resume";
const MCP_PREFIX: &str = "mcp__";
const HIDDEN_PREFIX: &str = "__";
/// `CLAUDE_PROJECT_PLUGIN`, `CLAUDE_USER_PLUGIN`.
const CLAUDE_PROJECT_PLUGIN: &str = "project";
const CLAUDE_USER_PLUGIN: &str = "user";
/// `SLASH_COMMAND_LIMITS`.
const LIMIT_NAME: usize = 200;
const LIMIT_DESCRIPTION: usize = 2_000;
const LIMIT_ARGUMENT_HINT: usize = 400;
const LIMIT_ALIASES: usize = 16;
const LIMIT_COMMANDS: usize = 2_000;

/// `EngineSlashCommand`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Row {
    pub name: String,
    pub description: String,
    pub argument_hint: String,
    pub aliases: Vec<String>,
    pub builtin: bool,
    pub terminal_only: bool,
    pub skill: bool,
}

/// `SavedEngineCommands`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct SavedEngine {
    engine: String,
    cli_version: Option<String>,
    engine_version: Option<String>,
    origin: String,
    saved_at: String,
    commands: Vec<Row>,
}

#[derive(Debug, Deserialize)]
struct StoredCatalog {
    version: u32,
    #[serde(default)]
    engines: Vec<SavedEngine>,
}

#[derive(Debug, Clone, Copy, PartialEq, Default, Deserialize)]
struct HostPlugins {
    #[serde(default)]
    project: bool,
    #[serde(default)]
    user: bool,
}

/// `LiveSlashCommands`.
#[derive(Debug, Clone, PartialEq)]
struct Live {
    engine: String,
    engine_version: Option<String>,
    commands: Vec<Row>,
    plugins: Vec<String>,
    host_plugins: HostPlugins,
}

/// `SlashCommandSessionReport`.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Report {
    thread_id: String,
    engine_version: Option<String>,
    commands: Vec<Row>,
    flags: bool,
    #[serde(default)]
    plugins: Vec<String>,
    #[serde(default)]
    host_plugins: HostPlugins,
}

/// `ClaudeCustomCommand` and `ClaudeCustomListing`.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
struct CustomCommand {
    name: String,
    description: String,
    argument_hint: String,
    aliases: Vec<String>,
    kind: String,
    source: String,
}

#[derive(Debug, Clone, Copy, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct CustomNaming {
    project_plugin: bool,
    user_plugin: bool,
}

#[derive(Debug, Clone, Default, Deserialize)]
struct CustomListing {
    custom: Vec<CustomCommand>,
    naming: CustomNaming,
}

#[derive(Default)]
struct State {
    loaded: bool,
    /// A newer app wrote the file: it stays unchanged.
    read_only: bool,
    saved: Vec<SavedEngine>,
    live: HashMap<String, Live>,
    probed: HashSet<String>,
    probing: bool,
    queued: Option<String>,
    pending: VecDeque<(String, SharedClient, Notification)>,
    codex_version: Option<String>,
}

/// The slash commands of one agent host.
#[derive(Default)]
pub struct SlashCommands {
    state: Mutex<State>,
}

fn lock(state: &Mutex<State>) -> MutexGuard<'_, State> {
    state.lock().unwrap_or_else(PoisonError::into_inner)
}

fn catalog_path(host: &AgentHost) -> PathBuf {
    host.user_data().join(CATALOG_FILE)
}

fn now_iso() -> String {
    codebot_db::schema::iso_from_millis(codebot_db::schema::now_millis())
}

/// `SlashCommandCatalog.load`.
fn load(host: &AgentHost, state: &mut State) {
    if state.loaded {
        return;
    }
    state.loaded = true;
    let path = catalog_path(host);
    let text = match std::fs::read_to_string(&path) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return,
        Err(_) => {
            tracing::warn!("Could not read the saved slash command lists.");
            return;
        }
    };
    let version = serde_json::from_str::<Value>(&text)
        .ok()
        .and_then(|value| value.get("version").and_then(Value::as_u64));
    if version.is_some_and(|version| version > 1) {
        state.read_only = true;
        tracing::warn!("A newer version wrote the slash command lists file. It stays unchanged.");
        return;
    }
    match serde_json::from_str::<StoredCatalog>(&text) {
        Ok(stored) if stored.version == 1 => state.saved = stored.engines,
        _ => tracing::warn!(
            "The saved slash command lists are damaged. CodeBot reads them from the engines again."
        ),
    }
}

/// `SlashCommandCatalog.save`.
fn save(host: &AgentHost, state: &mut State, entry: SavedEngine) {
    match state
        .saved
        .iter_mut()
        .find(|saved| saved.engine == entry.engine)
    {
        Some(saved) => *saved = entry,
        None => state.saved.push(entry),
    }
    if state.read_only {
        return;
    }
    let stored = json!({ "version": 1, "engines": state.saved });
    if let Err(error) = crate::files::write_json_atomically(&catalog_path(host), &stored, true) {
        tracing::warn!(%error, "Could not save the slash command lists.");
    }
}

fn saved<'a>(state: &'a State, engine: &str) -> Option<&'a SavedEngine> {
    state.saved.iter().find(|saved| saved.engine == engine)
}

fn chat_key(agent_id: &str, task_id: Option<&str>) -> String {
    match task_id {
        None => agent_id.to_string(),
        Some(task) => format!("{agent_id}\u{0}{task}"),
    }
}

fn text<'a>(value: &'a Value, key: &str) -> Option<&'a str> {
    value.get(key).and_then(Value::as_str)
}

fn changed(host: &Arc<AgentHost>, agent_id: Option<&str>, task_id: Option<&str>) {
    let change = json!({ "agentId": agent_id, "taskId": task_id });
    host.services()
        .agent_events()
        .publish(CHANGED_EVENT, &json!([change]));
}

// ---------- entries (`slash-command-entries.ts`, `slash-command-screens.ts`) ----------

fn provider_lists_sessions(provider: &str) -> bool {
    provider == "claude"
}

/// `slashCommandScreen(provider, name)`.
fn screen(provider: &str, name: &str) -> Option<&'static str> {
    match name {
        "model" | "models" => Some("model"),
        "effort" | "thinking" | "reasoning" => Some("effort"),
        "resume" | "sessions" if provider_lists_sessions(provider) => Some("resume"),
        _ => None,
    }
}

struct Attribution {
    source: &'static str,
    plugin: Option<String>,
    description: String,
}

fn without_marker(description: &str, marker: &str) -> Option<String> {
    if let Some(rest) = description.strip_suffix(&format!(" ({marker})")) {
        return Some(rest.to_string());
    }
    if let Some(rest) = description.strip_prefix(&format!("({marker}) ")) {
        return Some(rest.to_string());
    }
    (description == format!("({marker})")).then(String::new)
}

fn host_plugin_source(prefix: &str, host_plugins: HostPlugins) -> Option<&'static str> {
    if prefix == CLAUDE_PROJECT_PLUGIN && host_plugins.project {
        return Some("project");
    }
    if prefix == CLAUDE_USER_PLUGIN && host_plugins.user {
        return Some("user");
    }
    None
}

fn custom_source(source: &str) -> &'static str {
    if source == "project" {
        "project"
    } else {
        "user"
    }
}

/// `attribution(row, context)` of a Claude session row.
fn attribution(row: &Row, plugins: &[String], host_plugins: HostPlugins) -> Attribution {
    if row.builtin {
        return Attribution {
            source: "builtin",
            plugin: None,
            description: row.description.clone(),
        };
    }
    let prefix = row
        .name
        .find(':')
        .filter(|index| *index > 0)
        .map(|index| &row.name[..index]);
    if let Some(source) = prefix.and_then(|prefix| host_plugin_source(prefix, host_plugins)) {
        let description =
            without_marker(&row.description, source).unwrap_or_else(|| row.description.clone());
        return Attribution {
            source,
            plugin: None,
            description,
        };
    }
    if let Some(rest) = row.name.strip_prefix(MCP_PREFIX) {
        let server = rest
            .split("__")
            .next()
            .filter(|server| !server.is_empty())
            .map(str::to_string);
        let description =
            without_marker(&row.description, "MCP").unwrap_or_else(|| row.description.clone());
        return Attribution {
            source: "mcp",
            plugin: server,
            description,
        };
    }
    if let Some(prefix) = prefix
        && plugins.iter().any(|plugin| plugin == prefix)
    {
        let description =
            without_marker(&row.description, prefix).unwrap_or_else(|| row.description.clone());
        return Attribution {
            source: "plugin",
            plugin: Some(prefix.to_string()),
            description,
        };
    }
    for source in ["project", "user"] {
        if let Some(description) = without_marker(&row.description, source) {
            return Attribution {
                source: custom_source(source),
                plugin: None,
                description,
            };
        }
    }
    Attribution {
        source: "unknown",
        plugin: None,
        description: row.description.clone(),
    }
}

fn cut_utf16(text: &str, limit: usize) -> String {
    let mut units = 0;
    let mut end = text.len();
    for (index, character) in text.char_indices() {
        units += character.len_utf16();
        if units > limit {
            end = index;
            break;
        }
    }
    text[..end].to_string()
}

fn utf16_len(text: &str) -> usize {
    text.encode_utf16().count()
}

/// `entry(provider, row, attributed, custom)`: a `SlashCommandEntry`.
fn entry(provider: &str, row: &Row, attributed: Attribution, custom: bool) -> Value {
    let screen = if custom {
        None
    } else {
        std::iter::once(&row.name)
            .chain(row.aliases.iter())
            .find_map(|name| screen(provider, name))
    };
    json!({
        "name": row.name,
        "description": cut_utf16(&attributed.description, LIMIT_DESCRIPTION),
        "argumentHint": row.argument_hint,
        "aliases": row.aliases,
        "source": attributed.source,
        "plugin": attributed.plugin,
        "kind": if row.skill { "skill" } else { "command" },
        "terminalOnly": row.terminal_only,
        "screen": screen,
    })
}

/// `/btw` is the app's side question (BTW): the composer asks it, so the provider's own `/btw` (which does not
/// run outside its terminal) never shows in the list and never goes to the provider.
const APP_SIDE_QUESTION_COMMAND: &str = "btw";

fn visible(row: &Row) -> bool {
    !row.name.starts_with(HIDDEN_PREFIX)
        && !row.name.eq_ignore_ascii_case(APP_SIDE_QUESTION_COMMAND)
}

/// `/plan` of a Claude chat is the app's plan mode: the composer turns it on or off (`/plan <text>` also sends the
/// text), so Claude's own `/plan` (which does not run outside its terminal) never shows in the list.
const APP_PLAN_COMMAND: &str = "plan";

fn claude_visible(row: &Row) -> bool {
    visible(row) && !row.name.eq_ignore_ascii_case(APP_PLAN_COMMAND)
}

/// `withHostCommands(provider, entries)`: `/resume` of the app for a provider whose saved chats the app lists.
fn with_host_commands(provider: &str, mut entries: Vec<Value>) -> Vec<Value> {
    if !provider_lists_sessions(provider) || entries.iter().any(|entry| entry["screen"] == "resume")
    {
        return entries;
    }
    let taken = entries.iter().any(|entry| {
        entry["name"] == HOST_RESUME_COMMAND
            || entry["aliases"]
                .as_array()
                .is_some_and(|aliases| aliases.iter().any(|alias| alias == HOST_RESUME_COMMAND))
    });
    if !taken {
        entries.push(json!({
            "name": HOST_RESUME_COMMAND, "description": "", "argumentHint": "", "aliases": [], "source": "host",
            "plugin": null, "kind": "command", "terminalOnly": false, "screen": "resume",
        }));
    }
    entries
}

/// `claudeSessionEntries(rows, context)`.
fn claude_session_entries(live: &Live) -> Vec<Value> {
    let entries = live
        .commands
        .iter()
        .filter(|row| claude_visible(row))
        .map(|row| {
            let attributed = attribution(row, &live.plugins, live.host_plugins);
            let custom = attributed.source != "builtin";
            entry("claude", row, attributed, custom)
        })
        .collect();
    with_host_commands("claude", entries)
}

/// `customRow(command, naming)`.
fn custom_row(command: &CustomCommand, naming: CustomNaming) -> Row {
    let project = command.source == "project";
    let via_plugin = if project {
        naming.project_plugin
    } else {
        naming.user_plugin
    };
    let prefix = if project {
        CLAUDE_PROJECT_PLUGIN
    } else {
        CLAUDE_USER_PLUGIN
    };
    let skill = command.kind == "skill";
    let aliases = if via_plugin && skill {
        std::iter::once(command.name.clone())
            .chain(
                command
                    .aliases
                    .iter()
                    .map(|alias| format!("{prefix}:{alias}")),
            )
            .collect()
    } else {
        command.aliases.clone()
    };
    Row {
        name: if via_plugin {
            format!("{prefix}:{}", command.name)
        } else {
            command.name.clone()
        },
        description: cut_utf16(&command.description, LIMIT_DESCRIPTION),
        argument_hint: cut_utf16(&command.argument_hint, LIMIT_ARGUMENT_HINT),
        aliases,
        builtin: false,
        terminal_only: false,
        skill,
    }
}

/// `claudeSavedEntries(saved, custom, naming)`.
fn claude_saved_entries(saved: &[Row], listing: &CustomListing) -> Vec<Value> {
    let builtin: Vec<Value> = saved
        .iter()
        .filter(|row| claude_visible(row))
        .map(|row| {
            entry(
                "claude",
                row,
                Attribution {
                    source: "builtin",
                    plugin: None,
                    description: row.description.clone(),
                },
                false,
            )
        })
        .collect();
    let mut names: HashSet<String> = builtin
        .iter()
        .filter_map(|entry| entry["name"].as_str().map(str::to_string))
        .collect();
    let mut own = Vec::new();
    for command in &listing.custom {
        let row = custom_row(command, listing.naming);
        if names.contains(&row.name) || utf16_len(&row.name) > LIMIT_NAME {
            continue;
        }
        names.insert(row.name.clone());
        let description = row.description.clone();
        own.push(entry(
            "claude",
            &row,
            Attribution {
                source: custom_source(&command.source),
                plugin: None,
                description,
            },
            true,
        ));
    }
    own.extend(builtin);
    with_host_commands("claude", own)
}

/// `providerEntries(provider, rows)`.
fn provider_entries(provider: &str, rows: &[Row]) -> Vec<Value> {
    let entries = rows
        .iter()
        .filter(|row| visible(row))
        .map(|row| {
            entry(
                provider,
                row,
                Attribution {
                    source: "unknown",
                    plugin: None,
                    description: row.description.clone(),
                },
                false,
            )
        })
        .collect();
    with_host_commands(provider, entries)
}

// ---------- rows ----------

fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && !name.starts_with('/')
        && name.trim() == name
        && utf16_len(name) <= LIMIT_NAME
        && !name
            .chars()
            .any(|c| c.is_control() || c == '\u{2028}' || c == '\u{2029}')
}

/// `isEngineSlashCommand`.
fn valid_row(row: &Row) -> bool {
    valid_name(&row.name)
        && utf16_len(&row.description) <= LIMIT_DESCRIPTION
        && utf16_len(&row.argument_hint) <= LIMIT_ARGUMENT_HINT
        && row.aliases.len() <= LIMIT_ALIASES
        && row.aliases.iter().all(|alias| valid_name(alias))
}

fn with_known_flags(rows: &[Row], known: &[Row]) -> Vec<Row> {
    rows.iter()
        .map(
            |row| match known.iter().find(|flagged| flagged.name == row.name) {
                Some(flagged) => Row {
                    terminal_only: flagged.terminal_only,
                    skill: flagged.skill,
                    ..row.clone()
                },
                None => row.clone(),
            },
        )
        .collect()
}

/// `olderVersion(installed, target)` for plain `x.y.z` versions.
pub(crate) fn older_version(installed: &str, target: &str) -> bool {
    fn parts(version: &str) -> Option<Vec<u64>> {
        let release = version.split(['-', '+', ' ']).next()?;
        release.split('.').map(|part| part.parse().ok()).collect()
    }
    match (parts(installed), parts(target)) {
        (Some(installed), Some(target)) => installed < target,
        _ => false,
    }
}

fn claude_saved_from_session(saved: Option<&SavedEngine>, report: &Report) -> Option<SavedEngine> {
    let builtin: Vec<Row> = report
        .commands
        .iter()
        .filter(|row| row.builtin)
        .cloned()
        .collect();
    if builtin.is_empty() {
        return None;
    }
    let newer = match saved {
        None => true,
        Some(saved) => match (&saved.engine_version, &report.engine_version) {
            (Some(known), Some(reported)) => older_version(known, reported),
            _ => false,
        },
    };
    if newer {
        let commands = if report.flags {
            builtin
        } else {
            with_known_flags(
                &builtin,
                saved
                    .map(|saved| saved.commands.as_slice())
                    .unwrap_or_default(),
            )
        };
        return Some(SavedEngine {
            engine: CLAUDE_ENGINE.into(),
            cli_version: saved.and_then(|saved| saved.cli_version.clone()),
            engine_version: report.engine_version.clone(),
            origin: "session".into(),
            saved_at: now_iso(),
            commands,
        });
    }
    let saved = saved?;
    if !report.flags || saved.engine_version != report.engine_version {
        return None;
    }
    let flagged = with_known_flags(&saved.commands, &builtin);
    (flagged != saved.commands).then(|| SavedEngine {
        commands: flagged,
        saved_at: now_iso(),
        ..saved.clone()
    })
}

fn provider_saved_from_session(
    engine: &str,
    saved: Option<&SavedEngine>,
    report: &Report,
) -> Option<SavedEngine> {
    let same = match saved {
        Some(saved) => saved.commands == report.commands,
        None => report.commands.is_empty(),
    };
    (!same).then(|| SavedEngine {
        engine: engine.to_string(),
        cli_version: saved.and_then(|saved| saved.cli_version.clone()),
        engine_version: report.engine_version.clone(),
        origin: "session".into(),
        saved_at: now_iso(),
        commands: report.commands.clone(),
    })
}

// ---------- the service ----------

fn stored_agent(host: &AgentHost, agent_id: &str) -> Option<Value> {
    host.store().ok()?.get(agent_id).map(Value::Object)
}

/// `#slashCommandChat(externalThreadId)`: the chat (agent and task) of a provider thread.
fn chat_of_thread(
    host: &Arc<AgentHost>,
    external_thread_id: &str,
) -> Option<(String, Option<String>)> {
    let agent_id = crate::conversation::agent_for_thread(host, external_thread_id)?;
    let agent = stored_agent(host, &agent_id)?;
    let thread_id = host
        .conversation()
        .with(host, |runtime| {
            runtime.public_thread_id(&agent_id, external_thread_id)
        })
        .unwrap_or_else(|_| external_thread_id.to_string());
    if text(&agent, "threadId") == Some(thread_id.as_str()) {
        return Some((agent_id, None));
    }
    let task = crate::threads::tasks::task_for_thread(host, &thread_id).ok()??;
    Some((agent_id, Some(task)))
}

/// `#claudeCustom(agent)`: the project and user commands of a Claude agent (none when the client does not run).
async fn claude_custom(host: &Arc<AgentHost>, agent: &Value) -> CustomListing {
    let providers = host.providers();
    let Some(shared) = providers
        .client_for_agent(agent)
        .or_else(|| providers.current_client(CLAUDE_ENGINE))
    else {
        return CustomListing::default();
    };
    let Some(client) = providers
        .runtime_client(&shared)
        .filter(|client| client.running())
    else {
        return CustomListing::default();
    };
    let cwd = crate::engine_routes::workspace::agent_working_directory(host, agent);
    let Some(cwd) = cwd
        .as_str()
        .filter(|cwd| !cwd.is_empty())
        .map(str::to_string)
    else {
        return CustomListing::default();
    };
    let workspace_only = crate::engine_routes::workspace::workspace_access_enforced(agent);
    let params = json!({ "cwd": cwd, "workspaceOnly": workspace_only });
    match client
        .request(CUSTOM_METHOD, params, Some(CUSTOM_LISTING_TIMEOUT))
        .await
    {
        Ok(answer) => serde_json::from_value(answer).unwrap_or_default(),
        Err(_) => CustomListing::default(),
    }
}

fn codex_running_client(host: &Arc<AgentHost>, agent: &Value) -> Option<Arc<dyn crate::providers::client::RuntimeClient>> {
    let providers = host.providers();
    providers
        .client_for_agent(agent)
        .or_else(|| providers.current_client(CODEX_ENGINE))
        .and_then(|shared| providers.runtime_client(&shared))
}

fn codex_row(name: &str, description: &str, argument_hint: &str, aliases: Vec<String>, terminal_only: bool, skill: bool) -> Row {
    Row {
        name: name.to_string(),
        description: cut_utf16(description, LIMIT_DESCRIPTION),
        argument_hint: cut_utf16(argument_hint, LIMIT_ARGUMENT_HINT),
        aliases,
        builtin: true,
        terminal_only,
        skill,
    }
}

async fn codex_entries(host: &Arc<AgentHost>, agent: &Value) -> Vec<Value> {
    use crate::codex_commands::{BUILTINS, PROMPT_PREFIX, PROMPTS_METHOD, SKILLS_METHOD};
    let cwd = crate::engine_routes::workspace::agent_working_directory(host, agent)
        .as_str()
        .filter(|cwd| !cwd.is_empty())
        .map(str::to_string);
    let client = codex_running_client(host, agent);
    let prompts = match &client {
        Some(client) => client
            .request(PROMPTS_METHOD, json!({ "cwd": cwd }), Some(CUSTOM_LISTING_TIMEOUT))
            .await
            .unwrap_or(Value::Null),
        None => {
            let home = codebot_providers::cli_env::process_codex_home_directory();
            let cwd = cwd.clone();
            tokio::task::spawn_blocking(move || crate::codex_commands::prompt_rows(&home, cwd.as_deref()))
                .await
                .unwrap_or(Value::Null)
        }
    };
    let skills = match client.as_ref().filter(|client| client.running()) {
        Some(client) => {
            let request = json!({ "cwds": cwd.iter().collect::<Vec<_>>() });
            match client.request(SKILLS_METHOD, request, Some(CODEX_SKILLS_TIMEOUT)).await {
                Ok(answer) => crate::codex_commands::skill_rows(&answer),
                Err(_) => Vec::new(),
            }
        }
        None => Vec::new(),
    };
    let mut names: HashSet<String> = HashSet::new();
    let mut entries = Vec::new();
    let builtin_names: HashSet<&str> =
        BUILTINS.iter().flat_map(|builtin| std::iter::once(builtin.name).chain(builtin.aliases.iter().copied())).collect();
    for prompt in prompts.as_array().into_iter().flatten() {
        let Some(name) = prompt.get("name").and_then(Value::as_str) else { continue };
        let full = format!("{PROMPT_PREFIX}{name}");
        if !valid_name(&full) || !names.insert(full.clone()) {
            continue;
        }
        let aliases = if builtin_names.contains(name) || names.contains(name) { Vec::new() } else { vec![name.to_string()] };
        let row = codex_row(
            &full,
            text(prompt, "description").unwrap_or_default(),
            text(prompt, "argumentHint").unwrap_or_default(),
            aliases,
            false,
            false,
        );
        let source = custom_source(text(prompt, "source").unwrap_or("user"));
        let description = row.description.clone();
        entries.push(entry(CODEX_ENGINE, &row, Attribution { source, plugin: None, description }, true));
    }
    for (name, description, source) in skills {
        if builtin_names.contains(name.as_str()) || !valid_name(&name) || !names.insert(name.clone()) {
            continue;
        }
        let row = codex_row(&name, &description, "", Vec::new(), false, true);
        let description = row.description.clone();
        entries.push(entry(CODEX_ENGINE, &row, Attribution { source, plugin: None, description }, true));
    }
    for builtin in BUILTINS {
        if !names.insert(builtin.name.to_string()) {
            continue;
        }
        let aliases = builtin.aliases.iter().map(|alias| alias.to_string()).collect();
        let row = codex_row(builtin.name, builtin.description, "", aliases, builtin.terminal_only, false);
        let description = row.description.clone();
        entries.push(entry(CODEX_ENGINE, &row, Attribution { source: "builtin", plugin: None, description }, false));
    }
    entries.truncate(LIMIT_COMMANDS);
    entries
}

/// `listSlashCommands(input)`: the `SlashCommandList` of a chat.
pub async fn list(host: &Arc<AgentHost>, input: &Value) -> AgentResult<Value> {
    let agent_id = text(input, "agentId").unwrap_or_default().to_string();
    let Some(agent) = stored_agent(host, &agent_id) else {
        return Err(AgentError::text("error.agent.selectedGone"));
    };
    let task_id = text(input, "taskId").map(str::to_string);
    if let Some(task) = &task_id
        && !crate::threads::tasks::has(host, &agent_id, task)?
    {
        return Err(AgentError::text("error.backend.threadNotFound"));
    }
    let provider = text(&agent, "provider").unwrap_or_default().to_string();
    let engine = codebot_runtime::thread_lifecycle::provider::session_settings_identity(&agent);
    if provider == CODEX_ENGINE {
        let version = {
            let state = lock(&host.slash_commands().state);
            state.codex_version.clone()
        };
        let commands = codex_entries(host, &agent).await;
        return Ok(json!({
            "agentId": agent_id, "taskId": task_id, "provider": provider, "origin": "saved",
            "engineVersion": version, "commands": commands,
        }));
    }
    let commands = host.slash_commands();
    let (live, saved) = {
        let mut state = lock(&commands.state);
        load(host, &mut state);
        let live = state
            .live
            .get(&chat_key(&agent_id, task_id.as_deref()))
            .filter(|live| live.engine == engine)
            .cloned();
        (live, saved(&state, &engine).cloned())
    };
    if let Some(live) = live {
        let commands = if provider == CLAUDE_ENGINE {
            claude_session_entries(&live)
        } else {
            provider_entries(&provider, &live.commands)
        };
        return Ok(json!({
            "agentId": agent_id, "taskId": task_id, "provider": provider, "origin": "session",
            "engineVersion": live.engine_version, "commands": commands,
        }));
    }
    let rows = saved
        .as_ref()
        .map(|saved| saved.commands.clone())
        .unwrap_or_default();
    let commands = if provider == CLAUDE_ENGINE {
        let listing = claude_custom(host, &agent).await;
        claude_saved_entries(&rows, &listing)
    } else {
        provider_entries(&provider, &rows)
    };
    Ok(json!({
        "agentId": agent_id, "taskId": task_id, "provider": provider,
        "origin": if saved.is_some() { "saved" } else { "none" },
        "engineVersion": saved.and_then(|saved| saved.engine_version), "commands": commands,
    }))
}

fn decode_report(params: &Value) -> Option<Report> {
    let report: Report = serde_json::from_value(params.clone()).ok()?;
    (report.commands.len() <= LIMIT_COMMANDS && report.commands.iter().all(valid_row))
        .then_some(report)
}

/// `handleNotification(client, notification)`: true when the notification is a slash command report.
pub fn handle_notification(
    host: &Arc<AgentHost>,
    client: &SharedClient,
    notification: &Notification,
) -> bool {
    if notification.method != UPDATED_METHOD {
        return false;
    }
    let Some(report) = decode_report(&notification.params) else {
        return true;
    };
    let chat = chat_of_thread(host, &report.thread_id);
    let agent = chat
        .as_ref()
        .and_then(|(agent_id, _)| stored_agent(host, agent_id));
    let commands = host.slash_commands();
    let (Some((agent_id, task_id)), Some(agent)) = (chat, agent) else {
        let mut state = lock(&commands.state);
        state
            .pending
            .retain(|(thread, _, _)| *thread != report.thread_id);
        state.pending.push_back((
            report.thread_id.clone(),
            SharedClient::clone(client),
            notification.clone(),
        ));
        while state.pending.len() > PENDING_REPORT_LIMIT {
            state.pending.pop_front();
        }
        return true;
    };
    let client_provider = client
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .capabilities()
        .provider
        .clone();
    if text(&agent, "provider") != Some(client_provider.as_str()) {
        return true;
    }
    let engine = codebot_runtime::thread_lifecycle::provider::session_settings_identity(&agent);
    let live = Live {
        engine: engine.clone(),
        engine_version: report.engine_version.clone(),
        commands: report.commands.clone(),
        plugins: report.plugins.clone(),
        host_plugins: report.host_plugins,
    };
    let (live_changed, saved_changed) = {
        let mut state = lock(&commands.state);
        load(host, &mut state);
        let key = chat_key(&agent_id, task_id.as_deref());
        let live_changed = state.live.get(&key) != Some(&live);
        if live_changed {
            state.live.insert(key, live);
        }
        let known = saved(&state, &engine);
        let next = if engine == CLAUDE_ENGINE {
            claude_saved_from_session(known, &report)
        } else {
            provider_saved_from_session(&engine, known, &report)
        };
        let saved_changed = next.is_some();
        if let Some(next) = next {
            save(
                host,
                &mut state,
                SavedEngine {
                    engine: engine.clone(),
                    ..next
                },
            );
        }
        (live_changed, saved_changed)
    };
    if live_changed {
        changed(host, Some(&agent_id), task_id.as_deref());
    }
    if saved_changed {
        changed(host, None, None);
    }
    true
}

/// `threadBound(externalThreadId)`: a report that came before its thread was bound is handled now.
pub fn thread_bound(host: &Arc<AgentHost>, external_thread_id: &str) {
    let pending = {
        let mut state = lock(&host.slash_commands().state);
        let index = state
            .pending
            .iter()
            .position(|(thread, _, _)| thread == external_thread_id);
        index.and_then(|index| state.pending.remove(index))
    };
    if let Some((_, client, notification)) = pending {
        handle_notification(host, &client, &notification);
    }
}

/// `providerStatus(status)`: a new Claude Code version reads its command list once.
fn provider_status(host: &Arc<AgentHost>, status: &Value) {
    let claude = status
        .get("providers")
        .and_then(Value::as_array)
        .and_then(|providers| {
            providers
                .iter()
                .find(|provider| text(provider, "id") == Some(CLAUDE_ENGINE))
        });
    codex_status(host, status);
    let Some(claude) = claude.filter(|claude| text(claude, "state") == Some("available")) else {
        return;
    };
    let Some(version) = text(claude, "version").filter(|version| !version.is_empty()) else {
        return;
    };
    probe_claude(host, version.to_string());
}

fn codex_status(host: &Arc<AgentHost>, status: &Value) {
    let version = status
        .get("providers")
        .and_then(Value::as_array)
        .and_then(|providers| providers.iter().find(|provider| text(provider, "id") == Some(CODEX_ENGINE)))
        .filter(|codex| text(codex, "state") == Some("available"))
        .and_then(|codex| text(codex, "version"))
        .filter(|version| !version.is_empty() && version.len() <= 80)
        .map(str::to_string);
    let Some(version) = version else { return };
    let changed_version = {
        let mut state = lock(&host.slash_commands().state);
        let changed_version = state.codex_version.as_deref() != Some(version.as_str());
        state.codex_version = Some(version);
        changed_version
    };
    if changed_version {
        changed(host, None, None);
    }
}

/// `#probeClaude(cliVersion)`.
fn probe_claude(host: &Arc<AgentHost>, cli_version: String) {
    let commands = host.slash_commands();
    {
        let mut state = lock(&commands.state);
        load(host, &mut state);
        if saved(&state, CLAUDE_ENGINE).and_then(|saved| saved.cli_version.as_deref())
            == Some(cli_version.as_str())
            || state.probed.contains(&cli_version)
        {
            return;
        }
        if state.probing {
            state.queued = Some(cli_version);
            return;
        }
        let providers = host.providers();
        let running = providers
            .current_client(CLAUDE_ENGINE)
            .and_then(|shared| providers.runtime_client(&shared))
            .is_some_and(|client| client.running());
        if !running {
            return;
        }
        state.probing = true;
        state.probed.insert(cli_version.clone());
    }
    host.spawn(move |host| async move {
        let providers = host.providers();
        let client = providers
            .current_client(CLAUDE_ENGINE)
            .and_then(|shared| providers.runtime_client(&shared));
        let answer = match client {
            Some(client) => client
                .request(PROBE_METHOD, json!({}), Some(PROBE_TIMEOUT))
                .await
                .map_err(|failure| failure.message()),
            None => Err("Claude Agent SDK is not running.".to_string()),
        };
        let result = answer.and_then(|answer| {
            let engine_version = answer
                .get("engineVersion")
                .and_then(Value::as_str)
                .map(str::to_string);
            let rows: Vec<Row> =
                serde_json::from_value(answer.get("commands").cloned().unwrap_or(Value::Null))
                    .map_err(|error| error.to_string())?;
            if rows.is_empty() {
                return Err("The engine reported no commands.".to_string());
            }
            Ok((engine_version, rows))
        });
        let queued = {
            let commands = host.slash_commands();
            let mut state = lock(&commands.state);
            match &result {
                Ok((engine_version, rows)) => {
                    let known = saved(&state, CLAUDE_ENGINE)
                        .map(|saved| saved.commands.clone())
                        .unwrap_or_default();
                    let entry = SavedEngine {
                        engine: CLAUDE_ENGINE.into(),
                        cli_version: Some(cli_version.clone()),
                        engine_version: engine_version.clone(),
                        origin: "probe".into(),
                        saved_at: now_iso(),
                        commands: with_known_flags(rows, &known),
                    };
                    save(&host, &mut state, entry);
                }
                Err(error) => tracing::warn!(
                    cli_version,
                    error = %codebot_runtime::redaction::redact_text(error),
                    "Could not read the Claude Code command list. CodeBot keeps the saved list."
                ),
            }
            state.probing = false;
            state.queued.take()
        };
        if result.is_ok() {
            tracing::info!(cli_version, "Saved the Claude Code command list.");
            changed(&host, None, None);
        }
        if let Some(queued) = queued {
            probe_claude(&host, queued);
        }
    });
}

/// Sets the hooks: the notification taker of the client readers, `threadBound` of the conversation and the provider
/// status stage (`#providerStatusChanged`).
pub fn install(host: &Arc<AgentHost>) {
    host.client_readers()
        .set_slash_commands(Arc::new(handle_notification));
    host.conversation().set_thread_bound(Arc::new(thread_bound));
    host.observe_events_after(|host, event| {
        if text(event, "type") == Some("status")
            && let Some(status) = event.get("status")
        {
            provider_status(host, status);
        }
    });
}
