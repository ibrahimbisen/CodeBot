//! The renderer's agent data channels, answered by the core in an app without a TypeScript main process (the Tauri
//! shell): `agentMemories`, `channelMemories` and `sharedTables`. Each channel takes the Electron payload
//! (`{ serverId, payload }`), checks it with the rules and texts of `src/main/ipc/agent-inputs.ts`, does on `codebot.db`
//! and the data folders what the TypeScript service does (`AgentMemories`, `ChannelService`, `AgentTables`), and
//! sends the same `agent:event` events (`{ serverId: "local", event }`, `ScopedAgentEvent`). Errors keep Electron's
//! text and reference (`withReference` in `src/main/trusted-ipc.ts`).
//!
//! A call for another server goes to its team API ([`remote`], the `remote` branches of the handlers) when the groups
//! have the app's services ([`AgentGroups::with_services`], the channel groups of the app); without them it fails
//! with the shell's text (the replay tests).
//!
//! Parity: `tests/agent_groups_parity.rs` replays what `src/main/rust-bridge/agent-groups-parity.test.ts` recorded from
//! the TypeScript handlers (results, errors, events and table dumps).
use codebot_bridge::protocol::{RpcError, code};
use codebot_bridge::server::{Call, Registry};
use codebot_db::endpoints::MainDb;
use codebot_db::schema::DbError;
use codebot_db::store::CodeBotDb;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::sync::Arc;

mod channel_memories;
pub mod attachments;
pub mod chat_visual;
pub mod claude_mcp;
pub mod inputs;
pub mod mcp_access;
pub mod mcp_owners;
pub mod mcp_inputs;
pub mod mcp_servers;
mod memories;
pub mod preview_pages;
pub mod reference;
pub mod remote;
pub mod remote_routines;
pub mod routine_inputs;
pub mod routines;
mod tables;
pub mod texts;

/// The channels of this module (the requests of the channel groups `agentMemories`, `channelMemories`, `sharedTables`).
pub const METHODS: &[&str] = &[
    "agent:get-memory-selection",
    "agent:set-memory-inclusion",
    "agent:list-memories",
    "agent:create-memory",
    "agent:update-memory",
    "agent:delete-memory",
    "agent:clear-memories",
    "agent:channel-memories:list",
    "agent:channel-memories:create",
    "agent:channel-memories:update",
    "agent:channel-memories:delete",
    "agent:channel-memories:clear",
    "shared:list-tables",
    "shared:delete-table",
];

/// `IPC_ENDPOINTS.agent.scopedEvent`: the agent events of every server (`ScopedAgentEvent`).
pub const AGENT_EVENT: &str = "agent:event";
pub const EVENTS: &[&str] = &[AGENT_EVENT];

/// The text of a call for another server (`text::REMOTE_SERVER_NOT_FOUND` of the Tauri shell).
pub const REMOTE_SERVER_NOT_FOUND: &str = "Remote server not found.";

/// A failed channel: the message the renderer reads, and the reference Electron's `withReference` would carry
/// (`errorReference` of packages/user-errors; the Tauri shell reads it from `data.reference`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Failure {
    pub message: String,
    pub reference: Option<String>,
}

impl Failure {
    /// `new Error(message)`: the reference comes from the message alone.
    pub fn plain(message: impl Into<String>) -> Self {
        let message = message.into();
        Self { reference: reference::error_reference(&message, None, None), message }
    }

    /// An Effect tagged error (`AgentTablesError`): the message rules, else `error/<tag>`.
    pub fn tagged(message: impl Into<String>, tag: &str) -> Self {
        let message = message.into();
        Self { reference: reference::error_reference(&message, None, Some(tag)), message }
    }

    /// An error with a `code` field.
    fn coded(message: String, code: &str) -> Self {
        Self { reference: reference::error_reference(&message, Some(code), None), message }
    }

    /// A database error as the TypeScript stores throw it: a selection error is an `AgentMemorySelectionError` with
    /// its code (`code/<code>`), a SQLite error node:sqlite's error with code `ERR_SQLITE_ERROR`, a text a plain error.
    pub fn from_db(error: DbError) -> Self {
        match error {
            DbError::Memory { code, message } => Self::coded(message, code),
            DbError::Sqlite(error) => Self::coded(sqlite_message(&error), "ERR_SQLITE_ERROR"),
            other => Self::plain(other.to_string()),
        }
    }
}

/// node:sqlite's message: SQLite's text of the error.
fn sqlite_message(error: &rusqlite::Error) -> String {
    match error {
        rusqlite::Error::SqliteFailure(e, None) => e.to_string(),
        rusqlite::Error::SqliteFailure(_, Some(message)) => message.clone(),
        other => other.to_string(),
    }
}

impl From<Failure> for RpcError {
    fn from(failure: Failure) -> Self {
        let mut error = RpcError::new(code::INTERNAL, failure.message);
        if let Some(reference) = failure.reference {
            error.data = Some(json!({ "reference": reference }));
        }
        error
    }
}

/// A result as JSON (`serde_json::to_value`).
fn json_value(value: serde_json::Result<Value>) -> Result<Value, Failure> {
    value.map_err(|error| Failure::plain(error.to_string()))
}

/// What a channel gives back: its result and the events it sent (in order, before the result).
#[derive(Debug, Clone, PartialEq)]
pub struct Answer {
    pub value: Value,
    pub events: Vec<(&'static str, Value)>,
}

impl Answer {
    pub fn value(value: Value) -> Self {
        Self { value, events: Vec::new() }
    }

    fn agent_event(&mut self, event: Value) {
        self.events.push((AGENT_EVENT, json!({ "serverId": inputs::LOCAL_SERVER_ID, "event": event })));
    }
}

pub type Outcome = Result<Answer, Failure>;

/// Where the data of the groups lives.
pub struct Folders {
    /// The app database (`codebot.db` of the data folder).
    pub db: Arc<MainDb>,
    /// `<codebot root>/Shared` (`AgentStore.sharedRoot`; the root is `~/CodeBot`): the shared tables are in
    /// `Data/agent-data.db` there.
    pub shared_root: PathBuf,
}

pub struct AgentGroups {
    db: Arc<MainDb>,
    /// The agent service's event hub (`service.on("event", ...)` in Electron): a change is published there as
    /// `("event", [event])` before the renderer hears of it, so the other services (the agent host) see it too.
    agent_events: Option<Arc<codebot_app_services::Events>>,
    /// The agent memory limit (`AgentMemoryLimitPreferenceStore`); `None`: the default, 256.
    memory_limit: Option<Arc<crate::app_prefs::Preference>>,
    tables: tables::SharedTables,
    /// The calls for other servers (`None`: they are refused).
    remote: Option<remote::RemoteGroups>,
}

impl AgentGroups {
    pub fn new(folders: Folders, memory_limit: Option<Arc<crate::app_prefs::Preference>>) -> Self {
        Self {
            db: folders.db,
            agent_events: None,
            memory_limit,
            tables: tables::SharedTables::new(&folders.shared_root),
            remote: None,
        }
    }

    /// Sends the calls for other servers to their team API through `services.servers()`.
    pub fn with_services(mut self, services: codebot_app_services::AppServices) -> Self {
        self.remote = Some(remote::RemoteGroups::new(services));
        self
    }

    /// Publishes the agent events of these channels on `events` as well (see [`AgentGroups::agent_events`]).
    pub fn with_agent_events(mut self, events: Arc<codebot_app_services::Events>) -> Self {
        self.agent_events = Some(events);
        self
    }

    /// Opens `codebot.db` now (Electron main opens it at its start), so the first call does not wait for the
    /// migrations. `app_version` names the backup made before an upgrade. A failure is logged; each call then tries
    /// again and reports it.
    pub fn open(&self, app_version: Option<&str>) {
        open_db(&self.db, app_version);
    }

    /// Runs `work` on the open app database.
    fn with_db<T>(&self, work: impl FnOnce(&CodeBotDb) -> Result<T, Failure>) -> Result<T, Failure> {
        self.db.call("db:init", &json!({})).map_err(|error| Failure::plain(error.message))?;
        self.db.with_db(work).unwrap_or_else(|| Err(Failure::plain("The database is not open.")))
    }

    /// `AgentMemoryLimitPreferenceStore.get().limit`.
    fn memory_limit(&self) -> Result<usize, Failure> {
        let Some(preference) = &self.memory_limit else { return Ok(codebot_db::memory::DEFAULT_AGENT_MEMORY_LIMIT) };
        let value = preference.get().map_err(Failure::plain)?;
        Ok(value.get("limit").and_then(Value::as_u64).map_or(codebot_db::memory::DEFAULT_AGENT_MEMORY_LIMIT, |l| l as usize))
    }

    /// One channel, blocking (database and file work). Unknown names are not answered (`None`).
    pub fn answer(&self, method: &str, params: &Value) -> Option<Outcome> {
        Some(match method {
            "agent:get-memory-selection"
            | "agent:set-memory-inclusion"
            | "agent:list-memories"
            | "agent:create-memory"
            | "agent:update-memory"
            | "agent:delete-memory"
            | "agent:clear-memories" => memories::answer(self, method, params),
            "agent:channel-memories:list"
            | "agent:channel-memories:create"
            | "agent:channel-memories:update"
            | "agent:channel-memories:delete"
            | "agent:channel-memories:clear" => channel_memories::answer(self, method, params),
            "shared:list-tables" | "shared:delete-table" => tables::answer(self, method, params),
            _ => return None,
        })
    }

    /// One channel through the bridge: the work on a blocking thread, then the events, then the result.
    pub async fn call(self: Arc<Self>, call: Call) -> Result<Value, RpcError> {
        let Call { method, params, events, .. } = call;
        if let Some(remote) = &self.remote
            && let Some(answer) = remote.call(&method, &params).await
        {
            return answer.map_err(RpcError::from);
        }
        let groups = Arc::clone(&self);
        let outcome = tokio::task::spawn_blocking(move || groups.answer(&method, &params))
            .await
            .map_err(|error| RpcError::internal(format!("The agent data task failed: {error}")))?
            .ok_or_else(|| RpcError::new(code::METHOD_NOT_FOUND, "Unknown agent data channel."))?;
        let answer = outcome.map_err(RpcError::from)?;
        for (event, payload) in answer.events {
            if let (Some(hub), Some(agent_event)) = (&self.agent_events, payload.get("event")) {
                hub.publish("event", &Value::Array(vec![agent_event.clone()]));
            }
            events.emit(event, payload).await;
        }
        Ok(answer.value)
    }
}

/// Opens `codebot.db` (see [`AgentGroups::open`]); a failure is logged.
pub fn open_db(db: &MainDb, app_version: Option<&str>) {
    let init = match app_version {
        Some(version) => json!({ "appVersion": version }),
        None => json!({}),
    };
    if let Err(error) = db.call("db:init", &init) {
        tracing::warn!(error = %error.message, "the app database did not open");
    }
}

/// `os.homedir()`, the folder of `~/CodeBot`, and whether it is the account's own. A development run (not packaged:
/// a test, a QA run of the shell) whose `HOME` is the account's own keeps its agent folder in the data folder
/// (`<userData>/home`) and starts no provider by itself, so it never writes the user's `~/CodeBot` nor starts the
/// user's own CLIs. Such a run sets `HOME` (and `CODEX_HOME`, `CODEBOT_CODEX_PATH`) to test folders, as
/// `e2e/harness/tauri-session.ts` does. The packaged app uses the home of Electron.
pub fn agent_home(user_data: &Path, packaged: bool) -> (PathBuf, bool) {
    let home = PathBuf::from(codebot_workspace_app::folders::home_dir());
    if !packaged && codebot_agent_host::startup::is_account_home(&home) {
        return (user_data.join("home"), true);
    }
    (home, false)
}

pub fn codebot_root(user_data: &Path, packaged: bool) -> PathBuf {
    agent_home(user_data, packaged).0.join("CodeBot")
}

/// The local server only (see the module text). `parse` is the payload check of the channel.
pub(crate) fn local<T>(params: &Value, parse: impl FnOnce(&Value) -> inputs::Checked<T>) -> Result<T, Failure> {
    let (server, payload) = inputs::agent_request(params, parse).map_err(Failure::plain)?;
    if server != inputs::LOCAL_SERVER_ID {
        return Err(Failure::plain(REMOTE_SERVER_NOT_FOUND));
    }
    Ok(payload)
}

/// `scopedQueryHandler`: only the server is read.
pub(crate) fn local_query(params: &Value) -> Result<(), Failure> {
    let server = inputs::agent_scope(params).map_err(Failure::plain)?;
    if server != inputs::LOCAL_SERVER_ID {
        return Err(Failure::plain(REMOTE_SERVER_NOT_FOUND));
    }
    Ok(())
}

/// `ConversationRuntime.requireKnownAgent`: the agent is in the agent list (`projection_agents`).
fn require_known_agent(db: &CodeBotDb, agent_id: &str) -> Result<(), Failure> {
    let found = db
        .connection()
        .prepare_cached("SELECT 1 FROM projection_agents WHERE agent_id = ?")
        .and_then(|mut statement| statement.exists([agent_id]))
        .map_err(|error| Failure::from_db(DbError::Sqlite(error)))?;
    if found { Ok(()) } else { Err(Failure::plain(texts::unknown_agent(agent_id))) }
}

/// Registers [`METHODS`] for `groups`.
pub fn register(registry: &mut Registry, groups: &Arc<AgentGroups>) {
    for method in METHODS {
        let groups = Arc::clone(groups);
        registry.register(method, move |call: Call| Arc::clone(&groups).call(call));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn failures_keep_the_electron_reference() {
        let selection = Failure::from_db(DbError::Memory { code: "conflict", message: "changed".into() });
        assert_eq!(selection.reference.as_deref(), Some("code/conflict"));
        let error: RpcError = selection.into();
        assert_eq!(error.data, Some(json!({"reference": "code/conflict"})));
        let plain: RpcError = Failure::plain("x").into();
        assert_eq!(plain.data, None);
        assert_eq!(Failure::tagged("There is no table called t.", "AgentTablesError").reference.as_deref(), Some("error/AgentTablesError"));
    }

    #[test]
    fn another_server_is_refused() {
        let params = json!({"serverId": "other", "payload": "a1"});
        assert_eq!(local(&params, inputs::agent_id), Err(Failure::plain(REMOTE_SERVER_NOT_FOUND)));
        assert_eq!(local_query(&json!({"serverId": "other"})), Err(Failure::plain(REMOTE_SERVER_NOT_FOUND)));
        assert_eq!(local(&json!({"serverId": "local", "payload": ""}), inputs::agent_id), Err(Failure::plain("agentId is required.")));
    }
}
