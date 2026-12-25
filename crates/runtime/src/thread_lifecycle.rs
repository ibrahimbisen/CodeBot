//! Thread lifecycle (`src/backend/agent/thread-lifecycle.ts`): the provider sessions of the agents' threads. It starts
//! them (`ensureThread`, `startProviderThread`, `startRoutineThread`, with the parameters of `#startParams` and
//! `threadParams`: model, sandbox, MCP servers, developer instructions, instruction file, skills, Codex configuration),
//! resumes them (`resumeThread`, `requestWithArchivedThreadRecovery`, `loadSessionForCompaction`), checks that a session
//! still has the tools it started with (the tool manifests), rotates, retires and releases them, applies runtime
//! refreshes, writes the history handoff of a new session and keeps the work-step and archive-retry files.
//!
//! Like the turn loop, everything outside this state goes through [`TurnPorts::call`], named `dep.method` as the recorder
//! (`tools/record-thread-start.ts`) logs it; the file system is the ports `fs.readFile`, `fs.writeFile`, `fs.mkdir`,
//! `fs.rm`, `fs.readdir` and `fs.rename` with the `node:fs/promises` arguments. Failures and defects are kept apart as in
//! the Effect code (see [`ctx`]). [`ports`] maps the `threads.*` port calls onto the methods. The history packet itself is
//! in [`handoff_history`].
//!
//! While an operation waits for a dependency ([`ctx::effect`]), others may run, as at a `yield*`: the start of one agent
//! holds back no other. So every handle of a lifecycle shares its [`State`], which is locked for one access only and never
//! across a port call. What must not run twice at a time has a [`Section`].
pub mod archive;
pub mod ctx;
pub mod decode;
pub mod handoff_history;
pub mod mcp;
pub mod params;
pub mod ports;
pub mod provider;
mod rewind;
mod sessions;
mod start;

pub use ctx::{Client, Res};
pub use ports::port_params;

use crate::turn_lifecycle::{PortError, TurnPorts};
use ctx::{arr, gs, sha256_hex, sync};
use handoff_history::{HistoryDatabase, Names};
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};

/// The values that the TS lifecycle reads from its store and options at construction.
#[derive(Debug, Clone, PartialEq)]
pub struct Config {
    /// `store.database.userDataPath`: the folder of the handoff, tool-manifest, work-step and archive-retry files.
    pub user_data_path: String,
    /// `store.sharedRoot`.
    pub shared_root: String,
    /// The `node:path` flavour (`process.platform === "win32"`).
    pub windows_paths: bool,
    /// `CODEX_DIRECT_ONLY_NAMESPACES`: the namespaces of `visibleDynamicTools("codex")` when the module loaded, then
    /// `image_gen`.
    pub codex_direct_only_namespaces: Vec<String>,
    pub server_host: bool,
    pub agent_cursor_drawn: bool,
    pub computer_use_on_wayland: bool,
    pub computer_use_foreground_input: bool,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            user_data_path: String::new(),
            shared_root: String::new(),
            windows_paths: cfg!(windows),
            codex_direct_only_namespaces: vec!["codebot".into(), "codebot_browser".into(), "image_gen".into()],
            server_host: false,
            agent_cursor_drawn: false,
            computer_use_on_wayland: false,
            computer_use_foreground_input: false,
        }
    }
}

impl Config {
    /// From `{userDataPath, sharedRoot, platform, codexDirectOnlyNamespaces, serverHost, agentCursorDrawn,
    /// computerUseOnWayland, computerUseForegroundInput}`; a missing key keeps the default.
    pub fn from_json(value: &Value) -> Self {
        let mut config = Self::default();
        config.update(value);
        config
    }

    /// Takes the keys that `value` has.
    pub fn update(&mut self, value: &Value) {
        if let Some(path) = gs(value, "userDataPath") {
            self.user_data_path = path.into();
        }
        if let Some(root) = gs(value, "sharedRoot") {
            self.shared_root = root.into();
        }
        if let Some(platform) = gs(value, "platform") {
            self.windows_paths = platform == "win32";
        }
        if let Some(list) = value.get("codexDirectOnlyNamespaces").and_then(Value::as_array) {
            self.codex_direct_only_namespaces = list.iter().filter_map(Value::as_str).map(str::to_string).collect();
        }
        let flag = |key: &str, slot: &mut bool| {
            if let Some(on) = value.get(key).and_then(Value::as_bool) {
                *slot = on;
            }
        };
        flag("serverHost", &mut self.server_host);
        flag("agentCursorDrawn", &mut self.agent_cursor_drawn);
        flag("computerUseOnWayland", &mut self.computer_use_on_wayland);
        flag("computerUseForegroundInput", &mut self.computer_use_foreground_input);
    }
}

/// A `holdRuntimeRefresh` (`pendingStarts`, and `pendingMainStarts` outside side threads) until it is released.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RefreshHold {
    agent_id: String,
    side_thread: bool,
    released: bool,
}

/// `#handoffWrites`: one change of the pending handoffs and their files at a time.
const HANDOFF_WRITES: &str = "handoff writes";
/// `#writes` of `CodexArchiveRetries`.
const ARCHIVE_WRITES: &str = "archive writes";

/// The section of one entry of `#idleReleases`: a resume of the session waits for its end.
fn idle_release(external_thread_id: &str) -> String {
    format!("idle release {external_thread_id}")
}

/// What the lifecycle keeps between its port calls.
#[derive(Default)]
struct State {
    pending_handoffs: HashMap<String, String>,
    pending_rewinds: HashMap<String, Value>,
    given_turn_context: HashMap<String, String>,
    given_rules: HashMap<String, String>,
    pending_runtime_refreshes: HashSet<String>,
    mcp_runtime_refreshes: HashSet<String>,
    pending_starts: HashMap<String, u32>,
    pending_main_starts: HashMap<String, u32>,
    /// The holds that callers of [`ports`] keep by handle.
    holds: HashMap<String, RefreshHold>,
    next_hold: u64,
    /// `#pending` of `CodexArchiveRetries` (see [`archive`]).
    archives: Option<Vec<(String, Value)>>,
    /// The last answer of `options.sharedWithLimited` for each agent: a short error does not change the choice.
    shared_answers: HashMap<String, bool>,
    /// The sections that operations are in.
    sections: HashSet<String>,
}

#[derive(Default)]
struct Shared {
    state: Mutex<State>,
    /// An operation left its section.
    left: Condvar,
}

impl Shared {
    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// A part of an operation that no other operation enters until this is dropped (`Semaphore.withPermit`).
struct Section {
    shared: Arc<Shared>,
    name: String,
}

impl Drop for Section {
    fn drop(&mut self) {
        self.shared.state().sections.remove(&self.name);
        self.shared.left.notify_all();
    }
}

/// The provider sessions of the agents' threads. A clone is the same lifecycle.
#[derive(Default, Clone)]
pub struct ThreadLifecycle {
    config: Config,
    shared: Arc<Shared>,
}

/// The history database of the handoff code: the `store.database.readAgentHistory` port. A throw there is a defect
/// (the TS code calls it in the body of an `Effect.fn`).
struct PortDatabase<'a> {
    ports: &'a mut dyn TurnPorts,
}

impl HistoryDatabase for PortDatabase<'_> {
    fn read_agent_history(&mut self, agent_id: &str, thread_id: &str, selection: &Value) -> Result<Value, PortError> {
        sync(self.ports, "store.database.readAgentHistory", &[json!(agent_id), json!(thread_id), selection.clone()]).map_err(|e| PortError(ctx::error_text(&e)))
    }
}

impl ThreadLifecycle {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn with_config(config: Config) -> Self {
        Self { config, ..Self::default() }
    }

    /// Sets the construction values (the host does this once, before the first call).
    pub fn configure(&mut self, config: Config) {
        self.config = config;
    }

    pub fn config(&self) -> &Config {
        &self.config
    }

    /// The state for one access: never keep it across a port call.
    fn state(&self) -> MutexGuard<'_, State> {
        self.shared.state()
    }

    /// Enters a section, after the operation that is in it.
    fn enter(&self, ports: &mut dyn TurnPorts, name: &str) -> Section {
        while !self.state().sections.insert(name.to_string()) {
            self.wait_for_section(ports, name);
        }
        Section { shared: Arc::clone(&self.shared), name: name.to_string() }
    }

    /// Waits while an operation is in the section.
    fn wait_for_section(&self, ports: &mut dyn TurnPorts, name: &str) {
        if !self.state().sections.contains(name) {
            return;
        }
        ports.wait_for_others(&mut || {
            let state = self.state();
            drop(self.shared.left.wait_while(state, |state| state.sections.contains(name)));
        });
    }

    // ------------------------------------------------------------------ paths

    fn path(&self, parts: &[&str]) -> String {
        ctx::join(self.config.windows_paths, parts)
    }

    fn handoff_directory(&self) -> String {
        self.path(&[&self.config.user_data_path, "provider-handoffs"])
    }

    fn handoff_path(&self, session_id: &str) -> String {
        self.path(&[&self.config.user_data_path, "provider-handoffs", &sha256_hex(session_id)])
    }

    fn work_steps_directory(&self) -> String {
        self.path(&[&self.config.user_data_path, "provider-work-steps", "v2"])
    }

    fn work_steps_path(&self, session_id: &str) -> String {
        self.path(&[&self.config.user_data_path, "provider-work-steps", "v2", &sha256_hex(session_id)])
    }

    fn legacy_work_steps_path(&self, external_session_id: &str) -> String {
        self.path(&[&self.config.user_data_path, "provider-work-steps", &sha256_hex(external_session_id)])
    }

    fn tool_manifest_directory(&self) -> String {
        self.path(&[&self.config.user_data_path, "provider-toolsets"])
    }

    fn tool_manifest_path(&self, session_id: &str) -> String {
        let directory = self.tool_manifest_directory();
        self.path(&[&directory, &sha256_hex(session_id)])
    }

    fn archive_path(&self) -> String {
        self.path(&[&self.config.user_data_path, "provider-archive-retries.json"])
    }

    // ------------------------------------------------------------------ shared lookups

    /// `this.#store.list().find((candidate) => candidate.id === agentId)`.
    fn agent_of(ports: &mut dyn TurnPorts, agent_id: &str) -> Res<Option<Value>> {
        let agents = sync(ports, "store.list", &[])?;
        Ok(arr(&agents).iter().find(|a| gs(a, "id") == Some(agent_id)).cloned())
    }

    /// `agentNamesById(this.#store.list())`.
    fn agent_names(ports: &mut dyn TurnPorts) -> Res<Names> {
        let agents = sync(ports, "store.list", &[])?;
        Ok(arr(&agents).iter().filter_map(|a| Some((gs(a, "id")?.to_string(), gs(a, "name")?.to_string()))).collect())
    }

    /// `this.#conversation.openClientFor(externalThreadId)`.
    fn open_client_for(ports: &mut dyn TurnPorts, external_thread_id: &str) -> Res<Option<Client>> {
        let answer = sync(ports, "conversation.openClientFor", &[json!(external_thread_id)])?;
        ctx::resolve_client(ports, &answer)
    }

    /// `this.#conversation.publicThreadId(agentId, externalThreadId)`.
    fn public_thread_id(ports: &mut dyn TurnPorts, agent_id: &Value, external_thread_id: &str) -> Res<String> {
        let public = sync(ports, "conversation.publicThreadId", &[agent_id.clone(), json!(external_thread_id)])?;
        Ok(ctx::text_of(Some(&public)))
    }
}
