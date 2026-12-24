//! The agent store (`AgentStore` of `src/backend/agent-store.ts`): the agent profiles of this computer's server.
//!
//! The app database is the source of truth: the roster is `projection_agents` (one `JSON.stringify(agent)` per row),
//! and every change is an `agents` event of `replaceAgents` (`agent.created`, `agent.updated`, ...). The legacy
//! `bots.json` is read once, when the database has no roster (`agents.legacy-imported`). The workspaces are in
//! `<CodeBot>/Agents/<id>`, the uploaded pictures in `<userData>/avatars/agents/<id>/<version>.<ext>`.
//!
//! Owner: AGENT-STORE. The store lives on the agent thread ([`crate::agent_thread`]), as the TypeScript store lives
//! on the Electron event loop: its synchronous methods (memory and database, as better-sqlite3 is) run there. A change
//! and its database write happen in one step, and a failed write puts the profile back, as in TypeScript. The async
//! methods (create, `getOrCreate`, duplicate, delete) wait for one another where TypeScript does (`creationQueue`) and
//! move large file work (workspace copies and removals) to blocking threads, so other calls run meanwhile.
pub mod agent;
mod duplicate;
pub mod fsx;
mod paths;
mod startup;

pub use agent::Agent;
pub use duplicate::duplicate_agent_name;

use crate::contracts as c;
use crate::error::{AgentError, AgentResult};
use crate::texts::{self, Param};
use agent::{delete, id as agent_id_of, set, text};
use codebot_db::endpoints::MainDb;
use codebot_db::roster::AgentRoster;
use codebot_db::schema::{DbError, now_iso};
use codebot_db::store::{CodeBotDb, DispatchOutcome, EventInput};
use codebot_db::thread_misc::ProviderSessions;
use codebot_runtime::conversation_runtime::AgentThreadInfo;
use codebot_runtime::js_text::{js_trim, utf16_len};
use serde_json::{Map, Value, json};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

/// `tokio::task::spawn_blocking(work).await` for store work.
async fn blocking<T: Send + 'static>(work: impl FnOnce() -> AgentResult<T> + Send + 'static) -> AgentResult<T> {
    tokio::task::spawn_blocking(work).await.map_err(|error| AgentError::new(error.to_string()))?
}

const LEGACY_AGENTS_STATE_FILE: &str = "bots.json";

/// What the store needs from its app.
pub struct StoreConfig {
    /// `app.getPath("userData")`.
    pub user_data: PathBuf,
    /// The CodeBot folder (`<home>/CodeBot`, or a local server's own folder).
    pub codebot_root: PathBuf,
    /// `app.getVersion()`, for the database's first open.
    pub app_version: String,
    /// The app database (shared with the core and the runtime).
    pub db: Arc<MainDb>,
}

/// The store's folders and files.
#[derive(Debug, Clone)]
pub struct StorePaths {
    pub state_path: PathBuf,
    pub agents_root: PathBuf,
    pub legacy_agents_root: PathBuf,
    pub shared_root: PathBuf,
    pub downloads_root: PathBuf,
    pub avatars_root: PathBuf,
    pub channel_images_root: PathBuf,
    pub duplications_root: PathBuf,
    pub automation_root: PathBuf,
    pub profile_creations_root: PathBuf,
    pub legacy_backup_root: PathBuf,
}

impl StorePaths {
    fn new(user_data: &Path, codebot_root: &Path) -> Self {
        Self {
            state_path: user_data.join(LEGACY_AGENTS_STATE_FILE),
            agents_root: codebot_root.join("Agents"),
            legacy_agents_root: codebot_root.join("Bots"),
            shared_root: codebot_root.join("Shared"),
            downloads_root: codebot_root.join("Downloads"),
            avatars_root: user_data.join("avatars").join("agents"),
            channel_images_root: user_data.join("avatars").join("channels"),
            duplications_root: user_data.join("agent-duplications"),
            automation_root: user_data.join("automation"),
            profile_creations_root: user_data.join("agent-profile-creations"),
            legacy_backup_root: user_data.join("legacy-backup-v1"),
        }
    }
}

/// The app database, opened (`db:init`) on first use.
pub struct StoreDb {
    main: Arc<MainDb>,
    init: Value,
}

impl StoreDb {
    pub fn new(main: Arc<MainDb>, user_data: &Path, app_version: &str) -> Self {
        Self { main, init: json!({ "userData": user_data.display().to_string(), "appVersion": app_version }) }
    }

    /// Runs `work` on the open database (`CodeBotDatabase.initialize` first). Do not call it inside `work`: the
    /// database lock is held.
    pub fn with<T>(&self, work: impl FnOnce(&CodeBotDb) -> Result<T, DbError>) -> AgentResult<T> {
        self.main.call("db:init", &self.init).map_err(|error| AgentError::new(error.message))?;
        match self.main.with_db(work) {
            Some(result) => result.map_err(db_failure),
            None => Err(AgentError::new("The database is not open.")),
        }
    }
}

/// A database error as `CodeBotDatabase` throws it: a SQLite error is node:sqlite's error (`ERR_SQLITE_ERROR`), any
/// other a plain `Error` with the same text.
pub fn db_failure(error: DbError) -> AgentError {
    match error {
        DbError::Sqlite(error) => AgentError::new(error.to_string()).with_reference("errno/ERR_SQLITE_ERROR"),
        other => AgentError::new(other.to_string()),
    }
}

/// `stableThreadId(agentId)`.
pub fn stable_thread_id(agent_id: &str) -> String {
    format!("codebot-thread-{agent_id}")
}

/// `NewAgentInput` (`CreateAgentInput` without the first message, with an optional project).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct NewAgentInput {
    pub name: String,
    pub description: String,
    /// The JSON value (it is checked here).
    pub avatar_seed: Value,
    /// A hue or null (`undefined` is refused, as in TypeScript).
    pub avatar_hue: Option<Value>,
    /// `undefined` (None), null or a color.
    pub avatar_color: Option<Value>,
    pub project_id: Option<String>,
}

/// An uploaded agent picture (`resolveAvatar`).
#[derive(Debug, Clone, PartialEq)]
pub struct ResolvedAvatar {
    pub path: PathBuf,
    pub mime_type: String,
    pub version: String,
}

/// The profile change of a model switch that another agent asked for (`AgentModelChange`).
fn model_change(initiating: &str, target: &str, previous: &Agent, next: &Agent) -> Value {
    let runtime = |agent: &Agent| {
        let mut runtime = Map::new();
        for key in ["provider", "model", "reasoningEffort"] {
            if let Some(value) = agent.get(key) {
                runtime.insert(key.to_string(), value.clone());
            }
        }
        Value::Object(runtime)
    };
    json!({ "initiatingAgentId": initiating, "targetAgentId": target, "previous": runtime(previous), "next": runtime(next) })
}

/// `#persist(eventType, modelChange)` on an open database: `replaceAgents("agents:<event>:<uuid>", agents, event)`.
fn persist_with(db: &CodeBotDb, agents: &[Agent], event_type: &str, model_change: Option<&Value>) -> Result<(), DbError> {
    let texts: Vec<String> = agents.iter().map(|agent| Value::Object(agent.clone()).to_string()).collect();
    let mut payload = format!("{{\"agents\":[{}]", texts.join(","));
    if let Some(change) = model_change {
        payload.push_str(&format!(",\"modelChange\":{change}"));
    }
    payload.push('}');
    let command = format!("agents:{event_type}:{}", uuid::Uuid::new_v4());
    AgentRoster::new(db).replace_agents(&command, &texts, event_type, &payload)
}

/// `hardDeleteAgent(commandId, agentId, threadId, remainingAgents)`.
fn hard_delete_with(db: &CodeBotDb, command: &str, id: &str, thread_id: Option<&str>, remaining: &[Agent]) -> Result<(), DbError> {
    let payload = json!({ "agents": remaining.iter().map(|agent| Value::Object(agent.clone())).collect::<Vec<_>>() });
    AgentRoster::new(db).hard_delete_agent(command, id, thread_id, &payload.to_string())
}

/// `bindProviderSession({ threadId, provider, externalSessionId, model, effort })` of `CodeBotDatabase`.
fn bind_session_with(
    db: &CodeBotDb,
    thread_id: &str,
    provider: &str,
    external_session_id: &str,
    model: &Value,
    effort: &Value,
) -> Result<Value, DbError> {
    if !c::is_agent_provider(Some(&json!(provider))) {
        return Err(DbError::Message("Unknown provider for a provider session.".into()));
    }
    let now = now_iso();
    let session = json!({
        "id": uuid::Uuid::new_v4().to_string(),
        "threadId": thread_id,
        "provider": provider,
        "externalSessionId": external_session_id,
        "model": model,
        "effort": effort,
        "state": "active",
        "createdAt": now,
        "updatedAt": now,
        "resumeCursor": external_session_id,
    });
    ProviderSessions::new(db).bind(&session, &session.to_string())
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// `requiredText(value, label, maxLength)`.
fn required_text(value: &str, label: &str, max_length: usize) -> AgentResult<String> {
    let trimmed = js_trim(value);
    if trimmed.is_empty() {
        return Err(AgentError::new(format!("{label} is required.")));
    }
    if utf16_len(trimmed) > max_length {
        return Err(AgentError::new(format!("{label} is too long.")));
    }
    Ok(trimmed.to_string())
}

/// `limitedText(value, label, maxLength)`.
fn limited_text(value: &str, label: &str, max_length: usize) -> AgentResult<String> {
    let trimmed = js_trim(value);
    if utf16_len(trimmed) > max_length {
        return Err(AgentError::new(format!("{label} is too long.")));
    }
    Ok(trimmed.to_string())
}

/// A text field of an update: the string (a value of another type is not a name).
fn input_text<'a>(input: &'a Map<String, Value>, key: &str) -> &'a str {
    input.get(key).and_then(Value::as_str).unwrap_or_default()
}

/// `validateAgentId(id)`.
fn validate_agent_id(id: &str) -> AgentResult<()> {
    if agent::is_valid_agent_id(id) { Ok(()) } else { Err(AgentError::new("Invalid agent id.")) }
}

fn host_limit() -> AgentError {
    AgentError::new(texts::text_with("error.agent.hostLimit", &[("limit", Param::from(c::AGENTS_LIMIT))]))
}

fn unknown_agent(id: &str) -> AgentError {
    AgentError::new(texts::text_with("error.agent.unknown", &[("id", Param::Text(id))]))
}

/// JavaScript's `===` for two field values (`undefined` is None): primitives by value, numbers as numbers.
fn same(left: Option<&Value>, right: Option<&Value>) -> bool {
    match (left, right) {
        (None, None) => true,
        (Some(Value::Number(a)), Some(Value::Number(b))) => a.as_f64() == b.as_f64(),
        (Some(a @ (Value::String(_) | Value::Bool(_) | Value::Null)), Some(b)) => a == b,
        _ => false,
    }
}

/// JavaScript truthiness of a field.
fn truthy(value: Option<&Value>) -> bool {
    match value {
        None | Some(Value::Null) => false,
        Some(Value::Bool(flag)) => *flag,
        Some(Value::Number(number)) => number.as_f64().is_some_and(|n| n != 0.0 && !n.is_nan()),
        Some(Value::String(text)) => !text.is_empty(),
        Some(_) => true,
    }
}

/// The keys that `updateAgent` deletes from the profile when the new profile has none.
const OPTIONAL_UPDATE_KEYS: &[&str] = &[
    "busyMessageMode",
    "taskLimit",
    "providerAccountId",
    "backupModels",
    "additionalFolders",
    "excludedFolders",
    "usageLimitReturn",
    "pendingRuntime",
    "pinnedAccountId",
    "browserProfileId",
    "allowAutomation",
    "allowNewChat",
    "quickAcknowledgement",
    "memory",
    "ultrafast",
    "avatarColor",
    "chatColor",
];

pub struct AgentStore {
    paths: StorePaths,
    db: StoreDb,
    /// The outcome of [`AgentStore::initialize`], run once by [`AgentStore::ready`].
    ready: std::sync::OnceLock<AgentResult<()>>,
    agents: Mutex<Vec<Agent>>,
    /// `#creationQueue`: create, duplicate and `getOrCreate` run one at a time.
    creation: tokio::sync::Mutex<()>,
    /// `#agentDefaults`: the agent defaults of the app (the core's agent defaults preference); until it is set,
    /// [`default_agent_defaults`] (`DEFAULT_AGENT_DEFAULTS`, the TypeScript constructor's default).
    agent_defaults: std::sync::RwLock<Option<AgentDefaultsSource>>,
}

/// The source of `agentDefaults()`: the `AgentDefaults` JSON now.
pub type AgentDefaultsSource = Arc<dyn Fn() -> Value + Send + Sync>;

/// `DEFAULT_AGENT_DEFAULTS` (`packages/contracts/src/ipc-agents.ts`).
pub fn default_agent_defaults() -> Value {
    json!({
        "allowAutomation": false,
        "allowNewChat": false,
        "quickAcknowledgement": false,
        "planStartAfterMs": 10_000,
        "automationRunsPerHour": 30,
        "commitCoAuthor": true,
    })
}

impl AgentStore {
    pub fn new(config: StoreConfig) -> Self {
        Self {
            paths: StorePaths::new(&config.user_data, &config.codebot_root),
            db: StoreDb::new(config.db, &config.user_data, &config.app_version),
            ready: std::sync::OnceLock::new(),
            agents: Mutex::new(Vec::new()),
            creation: tokio::sync::Mutex::new(()),
            agent_defaults: std::sync::RwLock::default(),
        }
    }

    /// Sets the source of [`AgentStore::agent_defaults`] (the core, from its agent defaults preference).
    pub fn set_agent_defaults_source(&self, source: AgentDefaultsSource) {
        *self.agent_defaults.write().unwrap_or_else(PoisonError::into_inner) = Some(source);
    }

    /// `agentDefaults()`.
    pub fn agent_defaults(&self) -> Value {
        let source = self.agent_defaults.read().unwrap_or_else(PoisonError::into_inner).clone();
        source.map_or_else(default_agent_defaults, |source| source())
    }

    /// The store, started: [`AgentStore::initialize`] runs at the first call (on the agent thread) and its outcome
    /// stays, as the app's start does with the TypeScript store.
    pub fn ready(&self) -> AgentResult<()> {
        self.ready.get_or_init(|| self.initialize()).clone()
    }

    pub fn paths(&self) -> &StorePaths {
        &self.paths
    }

    pub fn shared_root(&self) -> &Path {
        &self.paths.shared_root
    }

    pub fn downloads_root(&self) -> &Path {
        &self.paths.downloads_root
    }

    pub fn automation_root(&self) -> &Path {
        &self.paths.automation_root
    }

    pub fn channel_images_root(&self) -> &Path {
        &self.paths.channel_images_root
    }

    /// The database handle of the store (`store.database`).
    pub fn database(&self) -> &StoreDb {
        &self.db
    }

    fn persist(&self, agents: &[Agent], event_type: &str, model_change: Option<&Value>) -> AgentResult<()> {
        self.db.with(|db| persist_with(db, agents, event_type, model_change))
    }

    fn require<'a>(agents: &'a mut [Agent], id: &str) -> AgentResult<&'a mut Agent> {
        agents.iter_mut().find(|agent| agent_id_of(agent) == id).ok_or_else(|| unknown_agent(id))
    }

    fn create_record(&self, id: &str, name: &str, title: &str, description: &str) -> AgentResult<Agent> {
        validate_agent_id(id)?;
        let mut record = Agent::new();
        for (key, value) in [
            ("id", json!(id)),
            ("name", json!(name)),
            ("title", json!(title)),
            ("description", json!(description)),
            ("notifications", json!(true)),
            ("provider", json!(agent::DEFAULT_AGENT_PROVIDER)),
            ("model", json!(agent::DEFAULT_AGENT_MODEL)),
            ("reasoningEffort", json!(agent::DEFAULT_REASONING_EFFORT)),
            ("access", json!(c::DEFAULT_AGENT_ACCESS)),
            ("computerUse", json!(true)),
            ("threadId", Value::Null),
            ("workspacePath", json!(self.paths.agents_root.join(id).display().to_string())),
            ("preview", json!(agent::NEW_AGENT_PREVIEW)),
            ("updatedAt", Value::Null),
            ("avatarSeed", json!(id)),
            ("avatarHue", Value::Null),
            ("avatarUrl", Value::Null),
        ] {
            record.insert(key.to_string(), value);
        }
        Ok(record)
    }

    // ---------- reads ----------

    /// `list()`: copies of the profiles, newest first.
    pub fn list(&self) -> Vec<Agent> {
        lock(&self.agents).clone()
    }

    pub fn get(&self, id: &str) -> Option<Agent> {
        lock(&self.agents).iter().find(|agent| agent_id_of(agent) == id).cloned()
    }

    pub fn has(&self, id: &str) -> bool {
        lock(&self.agents).iter().any(|agent| agent_id_of(agent) == id)
    }

    pub fn is_hidden(&self, id: &str) -> bool {
        lock(&self.agents).iter().any(|agent| agent_id_of(agent) == id && agent.contains_key("hiddenAt"))
    }

    pub fn provider_of(&self, id: &str) -> Option<String> {
        self.get(id).and_then(|agent| text(&agent, "provider").map(str::to_string))
    }

    pub fn owns_thread(&self, thread_id: &str) -> bool {
        lock(&self.agents).iter().any(|agent| text(agent, "threadId") == Some(thread_id))
    }

    pub fn main_thread_agent_id(&self, thread_id: &str) -> Option<String> {
        lock(&self.agents).iter().find(|agent| text(agent, "threadId") == Some(thread_id)).map(|agent| agent_id_of(agent).to_string())
    }

    // ---------- create ----------

    /// `createAgent(input, profileOperationId)`.
    pub async fn create_agent(&self, input: &NewAgentInput, profile_operation_id: Option<&str>) -> AgentResult<Agent> {
        let _creation = self.creation.lock().await;
        let mut agents = lock(&self.agents);
        if agents.len() >= c::AGENTS_LIMIT {
            return Err(host_limit());
        }
        let name = required_text(&input.name, "Agent name", c::AGENT_NAME_LIMIT)?;
        let description = limited_text(&input.description, "Agent description", c::AGENT_DESCRIPTION_LIMIT)?;
        if !c::is_avatar_seed(Some(&input.avatar_seed)) {
            return Err(AgentError::new("Invalid avatar seed."));
        }
        let hue = input.avatar_hue.clone();
        if hue != Some(Value::Null) && !c::is_avatar_hue(hue.as_ref()) {
            return Err(AgentError::new("Invalid avatar hue."));
        }
        if matches!(&input.avatar_color, Some(color) if !color.is_null()) && !c::is_avatar_color(input.avatar_color.as_ref()) {
            return Err(AgentError::new("Invalid avatar color."));
        }
        let id = format!("agent-{}", uuid::Uuid::new_v4());
        let mut record = self.create_record(&id, &name, "", &description)?;
        set(&mut record, "avatarSeed", input.avatar_seed.clone());
        let hue = hue.unwrap_or(Value::Null);
        set(&mut record, "avatarHue", hue.clone());
        agent::apply_avatar_color(&mut record, &hue, input.avatar_color.as_ref(), true);
        if let Some(project) = &input.project_id {
            set(&mut record, "projectId", json!(project));
        }
        if let Some(operation) = profile_operation_id.filter(|operation| !operation.is_empty()) {
            startup::begin_profile_creation(&self.paths, &id, operation)?;
        }
        let workspace = PathBuf::from(text(&record, "workspacePath").unwrap_or_default());
        fsx::mkdir(&workspace)?;
        agents.insert(0, record.clone());
        if let Err(error) = self.persist(&agents, "agent.created", None) {
            agents.retain(|candidate| agent_id_of(candidate) != id);
            fsx::rm_all(&workspace)?;
            return Err(error);
        }
        Ok(record)
    }

    /// `existing(id)`: the profile, with its workspace folder made.
    pub fn existing(&self, id: &str) -> AgentResult<Agent> {
        let agent = self.get(id).ok_or_else(|| unknown_agent(id))?;
        fsx::mkdir(Path::new(text(&agent, "workspacePath").unwrap_or_default()))?;
        Ok(agent)
    }

    /// `getOrCreate(id, name, title)`: the profile (its workspace made), or a new one with this id.
    pub async fn get_or_create(&self, id: &str, name: Option<&str>, title: Option<&str>) -> AgentResult<Agent> {
        validate_agent_id(id)?;
        if let Some(existing) = self.get(id) {
            fsx::mkdir(Path::new(text(&existing, "workspacePath").unwrap_or_default()))?;
            return Ok(existing);
        }
        let _creation = self.creation.lock().await;
        let mut agents = lock(&self.agents);
        if let Some(existing) = agents.iter().find(|agent| agent_id_of(agent) == id) {
            fsx::mkdir(Path::new(text(existing, "workspacePath").unwrap_or_default()))?;
            return Ok(existing.clone());
        }
        if agents.len() >= c::AGENTS_LIMIT {
            return Err(host_limit());
        }
        let name = name.map_or_else(|| agent::title_from_id(id), str::to_string);
        let record = self.create_record(id, &name, title.unwrap_or("Local teammate"), "")?;
        agents.push(record.clone());
        fsx::mkdir(Path::new(text(&record, "workspacePath").unwrap_or_default()))?;
        self.persist(&agents, "agent.created", None)?;
        Ok(record)
    }

    // ---------- profile changes ----------

    /// `saveReviewedProfile(agentId, draft)`.
    pub fn save_reviewed_profile(&self, agent_id: &str, draft: &Value) -> AgentResult<Agent> {
        let mut agents = lock(&self.agents);
        self.save_reviewed_profile_in(&mut agents, agent_id, draft, None)
    }

    fn save_reviewed_profile_in(
        &self,
        agents: &mut [Agent],
        agent_id: &str,
        draft: &Value,
        db: Option<&CodeBotDb>,
    ) -> AgentResult<Agent> {
        let draft = c::decode_agent_profile_draft(Some(draft)).map_err(AgentError::new)?;
        let index = agents.iter().position(|agent| agent_id_of(agent) == agent_id).ok_or_else(|| unknown_agent(agent_id))?;
        let previous = agents[index].clone();
        {
            let agent = &mut agents[index];
            set(agent, "name", json!(draft.name));
            set(agent, "title", json!(draft.title));
            set(agent, "description", json!(draft.description));
            set(agent, "avatarSeed", json!(draft.avatar_seed));
            set(agent, "avatarHue", draft.avatar_hue.clone());
            set(agent, "avatarUrl", Value::Null);
            set(agent, "updatedAt", json!(now_iso()));
            if !same(Some(&draft.avatar_hue), previous.get("avatarHue")) {
                delete(agent, "avatarColor");
            }
        }
        let written = match db {
            Some(db) => persist_with(db, agents, "agent.updated", None).map_err(db_failure),
            None => self.persist(agents, "agent.updated", None),
        };
        if let Err(error) = written {
            agent::assign(&mut agents[index], &previous);
            return Err(error);
        }
        Ok(agents[index].clone())
    }

    /// `commitReviewedProfile(agentId, draft, commandId, layout)`: the profile change and its `agent-profile.saved`
    /// receipt in one transaction; a repeated command gives the stored result.
    pub fn commit_reviewed_profile(&self, agent_id: &str, draft: &Value, command_id: &str, layout: &Value) -> AgentResult<Value> {
        let mut agents = lock(&self.agents);
        let index = agents.iter().position(|agent| agent_id_of(agent) == agent_id).ok_or_else(|| unknown_agent(agent_id))?;
        let previous = agents[index].clone();
        let mut inner: Option<AgentError> = None;
        let outcome = self.db.with(|db| {
            let event = EventInput {
                aggregate_type: "agent-profiles".into(),
                aggregate_id: agent_id.into(),
                event_type: "agent-profile.saved".into(),
                payload_json: json!({ "agentId": agent_id }).to_string(),
                occurred_at: None,
            };
            db.dispatch(command_id, &[event], |db, _| {
                match self.save_reviewed_profile_in(&mut agents, agent_id, draft, Some(db)) {
                    Ok(agent) => Ok(json!({ "agent": Value::Object(agent), "layout": layout })),
                    Err(error) => {
                        let message = error.message.clone();
                        inner = Some(error);
                        Err(DbError::Message(message))
                    }
                }
            })
        });
        let result = match outcome {
            Ok(DispatchOutcome::Done(value) | DispatchOutcome::Replayed(value)) => {
                c::decode_save_agent_profile_result(Some(&value)).map_err(AgentError::new)
            }
            Err(error) => Err(inner.take().unwrap_or(error)),
        };
        if result.is_err()
            && let Some(agent) = agents.iter_mut().find(|agent| agent_id_of(agent) == agent_id)
        {
            agent::assign(agent, &previous);
        }
        result
    }

    /// `setSessionSettingOverrides(agentId, overrides, resetIdentity)`.
    pub fn set_session_setting_overrides(&self, agent_id: &str, overrides: &Value, reset_identity: Option<&str>) -> AgentResult<Agent> {
        if !c::is_agent_session_setting_overrides(Some(overrides)) {
            return Err(AgentError::text("error.provider.sessionSettingInvalid"));
        }
        let mut agents = lock(&self.agents);
        let agent = Self::require(&mut agents, agent_id)?;
        let previous = agent.get("sessionSettingOverrides").cloned();
        let previous_resets = agent.get("sessionSettingResets").cloned();
        if let Some(identity) = reset_identity.filter(|identity| !identity.is_empty()) {
            // `[...new Set([...(previousResets ?? []), resetIdentity])]`.
            let mut resets: Vec<Value> = Vec::new();
            let listed = previous_resets.as_ref().and_then(Value::as_array).cloned().unwrap_or_default();
            for value in listed.into_iter().chain([json!(identity)]) {
                if !resets.contains(&value) {
                    resets.push(value);
                }
            }
            set(agent, "sessionSettingResets", Value::Array(resets));
        }
        set(agent, "sessionSettingOverrides", agent::js_value(overrides.clone()));
        let updated = agent.clone();
        if let Err(error) = self.persist(&agents, "agent.updated", None) {
            let agent = Self::require(&mut agents, agent_id)?;
            match previous {
                None => delete(agent, "sessionSettingOverrides"),
                Some(value) => set(agent, "sessionSettingOverrides", value),
            }
            match previous_resets {
                None => delete(agent, "sessionSettingResets"),
                Some(value) => set(agent, "sessionSettingResets", value),
            }
            return Err(error);
        }
        Ok(updated)
    }

    /// `clearSessionSettingReset(agentId, identity)`.
    pub fn clear_session_setting_reset(&self, agent_id: &str, identity: &str) -> AgentResult<()> {
        let mut agents = lock(&self.agents);
        let agent = Self::require(&mut agents, agent_id)?;
        let Some(previous) = agent.get("sessionSettingResets").and_then(Value::as_array).cloned() else { return Ok(()) };
        if !previous.iter().any(|value| value.as_str() == Some(identity)) {
            return Ok(());
        }
        let kept: Vec<Value> = previous.iter().filter(|value| value.as_str() != Some(identity)).cloned().collect();
        set(agent, "sessionSettingResets", Value::Array(kept));
        if let Err(error) = self.persist(&agents, "agent.updated", None) {
            set(Self::require(&mut agents, agent_id)?, "sessionSettingResets", Value::Array(previous));
            return Err(error);
        }
        Ok(())
    }

    /// `updateAgent(input, initiatingAgentId)`: `input` is the `UpdateAgentInput` object (a missing key is
    /// `undefined`, a null value clears the field where the TypeScript store allows it).
    pub fn update_agent(&self, input: &Map<String, Value>, initiating_agent_id: Option<&str>) -> AgentResult<Agent> {
        let agent_id = input_text(input, "agentId").to_string();
        let mut agents = lock(&self.agents);
        let agent = Self::require(&mut agents, &agent_id)?;
        let next = update_next(agent, input)?;
        let previous = agent.clone();
        let model_changed = ["provider", "model", "reasoningEffort"].iter().any(|key| !same(next.get(*key), previous.get(*key)));
        let change = initiating_agent_id.filter(|_| model_changed).map(|initiating| model_change(initiating, &agent_id, &previous, &next));
        agent::assign(agent, &next);
        for key in OPTIONAL_UPDATE_KEYS {
            if !next.contains_key(*key) {
                delete(agent, key);
            }
        }
        let updated = agent.clone();
        let event = if change.is_some() { "agent.model-changed" } else { "agent.updated" };
        if let Err(error) = self.persist(&agents, event, change.as_ref()) {
            let agent = Self::require(&mut agents, &agent_id)?;
            agent::assign(agent, &previous);
            for key in OPTIONAL_UPDATE_KEYS {
                if !previous.contains_key(*key) {
                    delete(agent, key);
                }
            }
            return Err(error);
        }
        Ok(updated)
    }

    /// `setHidden(agentId, hiddenAt)`.
    pub fn set_hidden(&self, agent_id: &str, hidden_at: Option<&str>) -> AgentResult<Agent> {
        let mut agents = lock(&self.agents);
        let agent = Self::require(&mut agents, agent_id)?;
        let previous = agent.get("hiddenAt").cloned();
        if hidden_at.is_none() == previous.is_none() {
            return Ok(agent.clone());
        }
        if let Some(hidden) = hidden_at
            && !c::is_hidden_at(Some(&json!(hidden)))
        {
            return Err(AgentError::new("Invalid hidden agent time."));
        }
        match hidden_at {
            None => delete(agent, "hiddenAt"),
            Some(hidden) => set(agent, "hiddenAt", json!(hidden)),
        }
        let updated = agent.clone();
        let event = if hidden_at.is_none() { "agent.restored" } else { "agent.hidden" };
        if let Err(error) = self.persist(&agents, event, None) {
            let agent = Self::require(&mut agents, agent_id)?;
            match previous {
                None => delete(agent, "hiddenAt"),
                Some(value) => set(agent, "hiddenAt", value),
            }
            return Err(error);
        }
        Ok(updated)
    }

    /// `setMarketplaceSource(agentId, source)` (no rollback, as in TypeScript).
    pub fn set_marketplace_source(&self, agent_id: &str, source: &Value) -> AgentResult<Agent> {
        let mut agents = lock(&self.agents);
        let agent = Self::require(&mut agents, agent_id)?;
        set(agent, "marketplaceSource", agent::js_value(source.clone()));
        set(agent, "updatedAt", json!(now_iso()));
        let updated = agent.clone();
        self.persist(&agents, "agent.marketplace-source-updated", None)?;
        Ok(updated)
    }

    // ---------- the uploaded picture ----------

    /// `resolveAvatar(agentId)`: the uploaded picture of the profile, when its URL is one of this agent's.
    pub fn resolve_avatar(&self, agent_id: &str) -> AgentResult<Option<ResolvedAvatar>> {
        let agent = self.get(agent_id).ok_or_else(|| unknown_agent(agent_id))?;
        Ok(self.resolve_avatar_of(&agent))
    }

    fn resolve_avatar_of(&self, agent: &Agent) -> Option<ResolvedAvatar> {
        let url = text(agent, "avatarUrl").filter(|url| !url.is_empty())?;
        let id = agent_id_of(agent);
        let (version, mime_type) = agent::parse_avatar_url(url, id)?;
        let file = format!("{version}.{}", c::avatar_file_extension(&mime_type));
        Some(ResolvedAvatar { path: self.paths.avatars_root.join(id).join(file), mime_type, version })
    }

    /// `setAvatar(agentId, image)`: the new picture (`mime_type`, bytes) or None to remove it. The new file is
    /// written before the profile; the old file is removed after it.
    pub fn set_avatar(&self, agent_id: &str, image: Option<(&str, &[u8])>) -> AgentResult<Agent> {
        let mut agents = lock(&self.agents);
        let agent = Self::require(&mut agents, agent_id)?;
        let previous = self.resolve_avatar_of(agent);
        let previous_url = agent.get("avatarUrl").cloned().unwrap_or(Value::Null);
        let previous_updated = agent.get("updatedAt").cloned().unwrap_or(Value::Null);
        let Some((mime_type, bytes)) = image else {
            set(agent, "avatarUrl", Value::Null);
            set(agent, "updatedAt", json!(now_iso()));
            let updated = agent.clone();
            if let Err(error) = self.persist(&agents, "agent.avatar-removed", None) {
                let agent = Self::require(&mut agents, agent_id)?;
                set(agent, "avatarUrl", previous_url);
                set(agent, "updatedAt", previous_updated);
                return Err(error);
            }
            if let Some(previous) = previous {
                let _ = fsx::rm_file(&previous.path);
            }
            return Ok(updated);
        };
        if !c::is_valid_avatar_image(mime_type, bytes) {
            return Err(AgentError::text("error.team.logoInvalid"));
        }
        let version = uuid::Uuid::new_v4().to_string();
        let directory = self.paths.avatars_root.join(agent_id_of(agent));
        let target = directory.join(format!("{version}.{}", c::avatar_file_extension(mime_type)));
        fsx::mkdir(&directory)?;
        crate::files::write_file_atomically(&target, bytes, false).map_err(crate::files::io_failure)?;
        let id = agent_id_of(agent).to_string();
        set(agent, "avatarUrl", json!(agent::avatar_url(&id, &version, mime_type)));
        set(agent, "updatedAt", json!(now_iso()));
        let updated = agent.clone();
        if let Err(error) = self.persist(&agents, "agent.avatar-updated", None) {
            let agent = Self::require(&mut agents, agent_id)?;
            set(agent, "avatarUrl", previous_url);
            set(agent, "updatedAt", previous_updated);
            fsx::rm_file(&target)?;
            return Err(error);
        }
        if let Some(previous) = previous {
            let _ = fsx::rm_file(&previous.path);
        }
        Ok(updated)
    }

    // ---------- delete ----------

    /// `deleteAgent(id)`: the agent's folders, picture, duplication marker and legacy folders (on a blocking thread),
    /// then its profile and everything in the database that hangs off it. Gives the deleted profile (None when there
    /// was none).
    pub async fn delete_agent(self: &Arc<Self>, id: &str) -> AgentResult<Option<Agent>> {
        validate_agent_id(id)?;
        let found = self.get(id);
        let paths = self.agent_file_paths(id);
        let marker = self.duplication_marker_path(id);
        blocking(move || {
            for path in &paths {
                fsx::rm_agent_files(path)?;
            }
            fsx::rm_file(&marker)
        })
        .await?;
        let legacy_paths = self.legacy_file_paths(&lock(&self.agents), id);
        blocking(move || legacy_paths.iter().try_for_each(|path| fsx::rm_agent_files(path))).await?;
        let mut agents = lock(&self.agents);
        let agent = agents.iter().find(|candidate| agent_id_of(candidate) == id).cloned().or(found);
        self.hard_delete_in(&mut agents, id, agent.as_ref())?;
        Ok(agent)
    }

    /// [`AgentStore::delete_agent`] without leaving the thread (the start-up recovery).
    fn delete_in(&self, agents: &mut Vec<Agent>, id: &str) -> AgentResult<Option<Agent>> {
        validate_agent_id(id)?;
        let agent = agents.iter().find(|candidate| agent_id_of(candidate) == id).cloned();
        for path in self.agent_file_paths(id) {
            fsx::rm_agent_files(&path)?;
        }
        fsx::rm_file(&self.duplication_marker_path(id))?;
        for path in self.legacy_file_paths(agents, id) {
            fsx::rm_agent_files(&path)?;
        }
        self.hard_delete_in(agents, id, agent.as_ref())?;
        Ok(agent)
    }

    fn agent_file_paths(&self, id: &str) -> [PathBuf; 4] {
        let avatar = self.paths.avatars_root.join(id);
        let workspace = self.paths.agents_root.join(id);
        [avatar.clone(), staged(&avatar), workspace.clone(), staged(&workspace)]
    }

    fn legacy_file_paths(&self, agents: &[Agent], id: &str) -> Vec<PathBuf> {
        let mut legacy_paths = vec![self.paths.legacy_agents_root.join(id)];
        if let Some(legacy) = unclaimed_legacy_id(agents, id) {
            legacy_paths.push(self.paths.avatars_root.join(&legacy));
            legacy_paths.push(self.paths.legacy_agents_root.join(&legacy));
        }
        legacy_paths
    }

    /// `hardDeleteAgent("agents:hard-delete:<uuid>", id, threadId, remaining)`, then the roster without the agent.
    fn hard_delete_in(&self, agents: &mut Vec<Agent>, id: &str, agent: Option<&Agent>) -> AgentResult<()> {
        let remaining: Vec<Agent> = agents.iter().filter(|candidate| agent_id_of(candidate) != id).cloned().collect();
        let thread = agent.and_then(|agent| text(agent, "threadId")).map(str::to_string);
        let command = format!("agents:hard-delete:{}", uuid::Uuid::new_v4());
        self.db.with(|db| hard_delete_with(db, &command, id, thread.as_deref(), &remaining))?;
        *agents = remaining;
        Ok(())
    }

    fn duplication_marker_path(&self, id: &str) -> PathBuf {
        self.paths.duplications_root.join(format!("{id}.pending"))
    }

    // ---------- threads and sessions ----------

    /// `ensureThreadId(id)` (`ensureThreadIdNow`): the agent's main thread id, made (`codebot-thread-<id>`) and
    /// stored the first time.
    pub fn ensure_thread_id(&self, id: &str) -> AgentResult<String> {
        let mut agents = lock(&self.agents);
        let agent = Self::require(&mut agents, id)?;
        if let Some(thread) = text(agent, "threadId").filter(|thread| !thread.is_empty()) {
            return Ok(thread.to_string());
        }
        let thread = stable_thread_id(id);
        set(agent, "threadId", json!(thread));
        set(agent, "updatedAt", json!(now_iso()));
        self.persist(&agents, "thread.created", None)?;
        Ok(thread)
    }

    /// `restoreThreadIdentity(id, threadId, updatedAt)` (memory only).
    pub fn restore_thread_identity(&self, id: &str, thread_id: Option<&str>, updated_at: Option<&str>) -> AgentResult<()> {
        let mut agents = lock(&self.agents);
        let agent = Self::require(&mut agents, id)?;
        set(agent, "threadId", thread_id.map_or(Value::Null, |thread| json!(thread)));
        set(agent, "updatedAt", updated_at.map_or(Value::Null, |updated| json!(updated)));
        Ok(())
    }

    /// `activeProviderSession(id)`: the active session of the agent's main thread with its provider.
    pub fn active_provider_session(&self, id: &str) -> AgentResult<Option<Value>> {
        let agent = self.get(id).ok_or_else(|| unknown_agent(id))?;
        let Some(thread) = text(&agent, "threadId").filter(|thread| !thread.is_empty()).map(str::to_string) else {
            return Ok(None);
        };
        let provider = text(&agent, "provider").unwrap_or_default().to_string();
        self.db.with(|db| ProviderSessions::new(db).active(&thread, &provider))
    }

    /// `bindProviderSession(id, provider, externalSessionId)`.
    pub fn bind_provider_session(&self, id: &str, provider: &str, external_session_id: &str) -> AgentResult<Value> {
        let agent = self.get(id).ok_or_else(|| unknown_agent(id))?;
        let Some(thread) = text(&agent, "threadId").filter(|thread| !thread.is_empty()).map(str::to_string) else {
            return Err(AgentError::new(format!("Agent {id} does not have a CodeBot thread.")));
        };
        let model = agent.get("model").cloned().unwrap_or(Value::Null);
        let effort = agent.get("reasoningEffort").cloned().unwrap_or(Value::Null);
        self.db.with(|db| bind_session_with(db, &thread, provider, external_session_id, &model, &effort))
    }

    // ---------- previews ----------

    /// `updatePreview(id, preview)`: the first 180 UTF-16 units.
    pub fn update_preview(&self, id: &str, preview: &str) -> AgentResult<()> {
        let mut agents = lock(&self.agents);
        let agent = Self::require(&mut agents, id)?;
        set(agent, "preview", json!(utf16_head(preview, agent::AGENT_PREVIEW_MAX_LENGTH)));
        set(agent, "updatedAt", json!(now_iso()));
        self.persist(&agents, "agent.preview-updated", None)
    }

    /// `clearPreview(id)`.
    pub fn clear_preview(&self, id: &str) -> AgentResult<()> {
        let mut agents = lock(&self.agents);
        set(Self::require(&mut agents, id)?, "preview", json!(""));
        self.persist(&agents, "agent.preview-updated", None)
    }
}

/// The thread identity of the conversation runtime. A null `updatedAt` is the empty text both ways
/// ([`AgentThreadInfo::updated_at`] is a text).
impl crate::conversation::ThreadIdentity for AgentStore {
    fn agent_thread(&self, agent_id: &str) -> Option<AgentThreadInfo> {
        self.ready().ok()?;
        let agent = self.get(agent_id)?;
        Some(AgentThreadInfo {
            thread_id: text(&agent, "threadId").map(str::to_string),
            updated_at: text(&agent, "updatedAt").unwrap_or_default().to_string(),
        })
    }

    fn owns_thread(&self, thread_id: &str) -> bool {
        self.ready().is_ok() && AgentStore::owns_thread(self, thread_id)
    }

    fn ensure_thread_id_now(&self, agent_id: &str) -> Result<String, String> {
        self.ready().map_err(|error| error.message)?;
        self.ensure_thread_id(agent_id).map_err(|error| error.message)
    }

    fn restore_thread_identity(&self, agent_id: &str, thread_id: Option<&str>, updated_at: &str) -> Result<(), String> {
        self.ready().map_err(|error| error.message)?;
        let updated_at = (!updated_at.is_empty()).then_some(updated_at);
        AgentStore::restore_thread_identity(self, agent_id, thread_id, updated_at).map_err(|error| error.message)
    }
}

/// `text.slice(0, n)` in UTF-16 units (a cut surrogate pair keeps its first half as U+FFFD, which JSON cannot carry).
fn utf16_head(text: &str, limit: usize) -> String {
    let units: Vec<u16> = text.encode_utf16().take(limit).collect();
    String::from_utf16_lossy(&units)
}

fn staged(path: &Path) -> PathBuf {
    let mut staged = path.as_os_str().to_owned();
    staged.push(".codebot-stage");
    PathBuf::from(staged)
}

/// `#unclaimedLegacyId(id)`: the `bot-` spelling of a generated id when no agent has it (the id itself for another id).
fn unclaimed_legacy_id(agents: &[Agent], id: &str) -> Option<String> {
    let legacy = c::legacy_agent_id(id);
    if legacy == id {
        return Some(legacy);
    }
    (!agents.iter().any(|candidate| agent_id_of(candidate) == legacy)).then_some(legacy)
}

/// The new profile of `updateAgent`, from a copy of the current one (each field checked as TypeScript does).
fn update_next(agent: &Agent, input: &Map<String, Value>) -> AgentResult<Agent> {
    let mut next = agent.clone();
    let field = |key: &str| input.get(key);
    let defined = |key: &str| input.contains_key(key);
    let null = |key: &str| input.get(key) == Some(&Value::Null);
    let fail = |message: &str| Err(AgentError::new(message));
    if defined("name") {
        set(&mut next, "name", json!(required_text(input_text(input, "name"), "Agent name", c::AGENT_NAME_LIMIT)?));
    }
    if defined("title") {
        set(&mut next, "title", json!(limited_text(input_text(input, "title"), "Agent title", c::AGENT_TITLE_LIMIT)?));
    }
    if defined("description") {
        let description = limited_text(input_text(input, "description"), "Agent description", c::AGENT_DESCRIPTION_LIMIT)?;
        set(&mut next, "description", json!(description));
    }
    if let Some(notifications) = field("notifications") {
        set(&mut next, "notifications", notifications.clone());
    }
    if defined("provider") {
        if !c::is_agent_provider(field("provider")) {
            return fail("Invalid agent provider.");
        }
        set(&mut next, "provider", field("provider").cloned().unwrap_or_default());
    }
    if defined("model") {
        if !c::is_agent_model(field("model")) {
            return fail("Invalid agent model.");
        }
        set(&mut next, "model", field("model").cloned().unwrap_or_default());
    }
    if defined("reasoningEffort") {
        if !c::is_reasoning_effort(field("reasoningEffort")) {
            return fail("Invalid reasoning effort.");
        }
        set(&mut next, "reasoningEffort", field("reasoningEffort").cloned().unwrap_or_default());
    }
    if defined("access") {
        if !c::is_agent_access(field("access")) {
            return fail("Invalid agent access.");
        }
        set(&mut next, "access", field("access").cloned().unwrap_or_default());
    }
    for key in ["additionalFolders", "excludedFolders"] {
        if defined(key) {
            if !c::is_agent_additional_folders(field(key)) {
                return fail("Invalid agent folders.");
            }
            let folders = field(key).cloned().unwrap_or_default();
            if folders.as_array().is_some_and(Vec::is_empty) {
                delete(&mut next, key);
            } else {
                set(&mut next, key, folders);
            }
        }
    }
    if defined("computerUse") {
        if !c::is_boolean(field("computerUse")) {
            return fail("Invalid Computer Use value.");
        }
        set(&mut next, "computerUse", field("computerUse").cloned().unwrap_or_default());
    }
    for (key, message) in [("allowAutomation", "Invalid automation value."), ("allowNewChat", "Invalid new chat value.")] {
        if null(key) {
            delete(&mut next, key);
        } else if defined(key) {
            if !c::is_boolean(field(key)) {
                return fail(message);
            }
            set(&mut next, key, field(key).cloned().unwrap_or_default());
        }
    }
    if defined("memory") {
        match field("memory") {
            Some(Value::Bool(true)) => delete(&mut next, "memory"),
            Some(Value::Bool(false)) => set(&mut next, "memory", json!(false)),
            _ => return fail("Invalid memory value."),
        }
    }
    if null("quickAcknowledgement") {
        delete(&mut next, "quickAcknowledgement");
    } else if defined("quickAcknowledgement") {
        if !c::is_boolean(field("quickAcknowledgement")) {
            return fail("Invalid quick acknowledgement value.");
        }
        set(&mut next, "quickAcknowledgement", field("quickAcknowledgement").cloned().unwrap_or_default());
    }
    if defined("ownBrowserSession") {
        if !c::is_boolean(field("ownBrowserSession")) {
            return fail("Invalid browser session value.");
        }
        set(&mut next, "ownBrowserSession", field("ownBrowserSession").cloned().unwrap_or_default());
        delete(&mut next, "browserProfileId");
    }
    if null("browserProfileId") {
        delete(&mut next, "browserProfileId");
    } else if defined("browserProfileId") {
        if !c::is_browser_profile_id(field("browserProfileId")) {
            return fail("Invalid browser profile.");
        }
        set(&mut next, "browserProfileId", field("browserProfileId").cloned().unwrap_or_default());
        set(&mut next, "ownBrowserSession", json!(true));
    }
    let provider_changed = defined("provider") && !same(field("provider"), agent.get("provider"));
    if defined("fastMode") {
        if !c::is_boolean(field("fastMode")) {
            return fail("Invalid fast mode value.");
        }
        set(&mut next, "fastMode", field("fastMode").cloned().unwrap_or_default());
    } else if provider_changed && truthy(next.get("fastMode")) {
        set(&mut next, "fastMode", json!(false));
    }
    if defined("ultrafast") && (!c::is_boolean(field("ultrafast")) || !defined("fastMode")) {
        return fail("Invalid fast mode value.");
    }
    if defined("fastMode") {
        if truthy(field("fastMode")) && truthy(field("ultrafast")) {
            set(&mut next, "ultrafast", json!(true));
        } else {
            delete(&mut next, "ultrafast");
        }
    }
    if !truthy(next.get("fastMode")) {
        delete(&mut next, "ultrafast");
    }
    let account = field("providerAccountId");
    if null("providerAccountId")
        || account.and_then(Value::as_str) == Some(c::DEFAULT_PROVIDER_ACCOUNT_ID)
        || (provider_changed && !defined("providerAccountId"))
    {
        delete(&mut next, "providerAccountId");
    } else if defined("providerAccountId") {
        if !c::is_provider_account_id(account) {
            return fail("Invalid provider account.");
        }
        set(&mut next, "providerAccountId", account.cloned().unwrap_or_default());
    }
    if null("busyMessageMode") {
        delete(&mut next, "busyMessageMode");
    } else if defined("busyMessageMode") {
        if !c::is_busy_message_mode(field("busyMessageMode")) {
            return fail("Invalid busy message mode.");
        }
        set(&mut next, "busyMessageMode", field("busyMessageMode").cloned().unwrap_or_default());
    }
    if null("taskLimit") {
        delete(&mut next, "taskLimit");
    } else if defined("taskLimit") {
        if !c::is_agent_task_limit(field("taskLimit")) {
            return fail("Invalid task limit.");
        }
        set(&mut next, "taskLimit", agent::js_value(field("taskLimit").cloned().unwrap_or_default()));
    }
    if null("backupModels") {
        delete(&mut next, "backupModels");
    } else if defined("backupModels") {
        if !c::is_agent_backup_models(field("backupModels")) {
            return fail("Invalid backup models.");
        }
        set(&mut next, "backupModels", agent::js_value(field("backupModels").cloned().unwrap_or_default()));
    }
    if defined("avatarSeed") {
        if !c::is_avatar_seed(field("avatarSeed")) {
            return fail("Invalid avatar seed.");
        }
        set(&mut next, "avatarSeed", field("avatarSeed").cloned().unwrap_or_default());
    }
    if defined("avatarHue") && !null("avatarHue") && !c::is_avatar_hue(field("avatarHue")) {
        return fail("Invalid avatar hue.");
    }
    if matches!(field("avatarColor"), Some(color) if !color.is_null()) && !c::is_avatar_color(field("avatarColor")) {
        return fail("Invalid avatar color.");
    }
    if defined("avatarHue") || defined("avatarColor") {
        let hue = if defined("avatarHue") {
            agent::js_value(field("avatarHue").cloned().unwrap_or_default())
        } else {
            next.get("avatarHue").cloned().unwrap_or(Value::Null)
        };
        let changed = !same(Some(&hue), next.get("avatarHue"));
        agent::apply_avatar_color(&mut next, &hue, field("avatarColor"), changed);
    }
    if null("chatColor") {
        delete(&mut next, "chatColor");
    } else if defined("chatColor") {
        if !c::is_avatar_color(field("chatColor")) {
            return fail("Invalid chat color.");
        }
        set(&mut next, "chatColor", field("chatColor").cloned().unwrap_or_default());
    }
    let runtime_changed = |next: &Agent, keys: &[&str]| keys.iter().any(|key| !same(next.get(*key), agent.get(*key)));
    if null("usageLimitReturn")
        || (!defined("usageLimitReturn") && runtime_changed(&next, &["provider", "model", "providerAccountId"]))
    {
        delete(&mut next, "usageLimitReturn");
    } else if defined("usageLimitReturn") {
        if !c::is_agent_usage_limit_return(field("usageLimitReturn")) {
            return fail("Invalid usage limit model.");
        }
        set(&mut next, "usageLimitReturn", agent::js_value(field("usageLimitReturn").cloned().unwrap_or_default()));
    }
    let account_changed = runtime_changed(&next, &["provider", "providerAccountId"]);
    if null("pendingRuntime") {
        delete(&mut next, "pendingRuntime");
    } else if defined("pendingRuntime") {
        if !c::is_agent_pending_runtime(field("pendingRuntime")) {
            return fail("Invalid pending runtime.");
        }
        set(&mut next, "pendingRuntime", agent::js_value(field("pendingRuntime").cloned().unwrap_or_default()));
    } else if account_changed {
        delete(&mut next, "pendingRuntime");
    }
    if null("pinnedAccountId") {
        delete(&mut next, "pinnedAccountId");
    } else if defined("pinnedAccountId") {
        if !c::is_provider_account_id(field("pinnedAccountId")) {
            return fail("Invalid pinned account.");
        }
        set(&mut next, "pinnedAccountId", field("pinnedAccountId").cloned().unwrap_or_default());
    } else if account_changed {
        let account = next.get("providerAccountId").cloned().unwrap_or(json!(c::DEFAULT_PROVIDER_ACCOUNT_ID));
        if !same(Some(&account), next.get("pinnedAccountId")) {
            delete(&mut next, "pinnedAccountId");
        }
    }
    set(&mut next, "updatedAt", json!(now_iso()));
    Ok(next)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn javascript_equality() {
        assert!(same(Some(&json!(30)), Some(&json!(30.0))));
        assert!(same(None, None));
        assert!(!same(None, Some(&Value::Null)));
        assert!(!same(Some(&json!({})), Some(&json!({}))));
        assert_eq!(utf16_head("a😀b", 2), "a\u{fffd}");
        assert_eq!(staged(Path::new("/a/b")), PathBuf::from("/a/b.codebot-stage"));
    }
}
