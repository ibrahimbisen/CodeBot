//! The `db:*` endpoint set: JSON in, JSON out, no transport. `codebot-core` registers every name in
//! `METHODS` and calls `MainDb::call` on a blocking thread; the TypeScript facade
//! (`src/main/rust-bridge/db-main.ts`) sits on the other side.
//!
//! One connection, one writer: `MainDb` holds the only `CodeBotDb` of the process behind a mutex, opened
//! lazily by the first call (or by `db:init`) with the pre-upgrade backup. Agents, payloads and every other
//! value TypeScript needs byte-exact travel as JSON text inside the params (see `roster.rs`).

use crate::memory::{AgentMemoryStore, SelectionChange};
use crate::roster::AgentRoster;
use crate::schema::DbError;
use crate::store::CodeBotDb;
use crate::usage::{AgentUsage, SkillLoadSample};
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Condvar, Mutex, MutexGuard, PoisonError, TryLockError};
use std::thread::ThreadId;
use std::time::{Duration, Instant};

pub const METHODS: &[&str] = &[
    "db:init",
    "db:memory.list",
    "db:memory.get",
    "db:memory.count",
    "db:memory.createManual",
    "db:memory.updateManual",
    "db:memory.saveAutomatic",
    "db:memory.delete",
    "db:memory.clear",
    "db:memory.duplicate",
    "db:memory.listForSites",
    "db:memory.listSelections",
    "db:memory.selectionState",
    "db:memory.setInclusions",
    "db:memory.search",
    "db:memory.listPage",
    "db:memory.getSelection",
    "db:memory.initializeSelection",
    "db:memory.commitRemember",
    "db:roster.list",
    "db:roster.get",
    "db:roster.unclaimedThreads",
    "db:roster.latest",
    "db:roster.replace",
    "db:roster.hardDelete",
    "db:routines.list",
    "db:routines.listRecords",
    "db:routines.get",
    "db:routines.getRecord",
    "db:routines.run",
    "db:routines.runForHandle",
    "db:routines.listRuns",
    "db:routines.activeRuns",
    "db:routines.pendingRuns",
    "db:routines.skippedBefore",
    "db:routines.due",
    "db:routines.nextDueAt",
    "db:routines.create",
    "db:routines.update",
    "db:routines.save",
    "db:routines.importRuns",
    "db:routines.skipMissed",
    "db:routines.receiveWebhook",
    "db:routines.delete",
    "db:routines.advanceTrigger",
    "db:routines.completeTrigger",
    "db:routines.markPausedByRun",
    "db:routines.createRun",
    "db:routines.attachHandle",
    "db:routines.updateRunStatus",
    "db:routines.skipOccurrences",
    "db:routines.recordMissed",
    "db:routines.queuedRuns",
    "db:routines.openRuns",
    "db:routines.failedRunsForHandles",
    "db:routines.ownersWithOpenRuns",
    "db:routines.pauseHiddenAgents",
    "db:routines.deleteChannel",
    "db:routines.routeFind",
    "db:routines.routeList",
    "db:routines.routeSetUrl",
    "db:routines.routeReplaceId",
    "db:routines.routeRotateSecret",
    "db:routines.routeHasWorkflow",
    "db:routines.routeRotateWorkflowSecret",
    "db:routines.routePendingRevocations",
    "db:routines.routeClearRevocation",
    "db:routines.routeListReceipts",
    "db:mcp.rows",
    "db:mcp.row",
    "db:mcp.save",
    "db:mcp.remove",
    "db:mcp.setEnabled",
    "db:mcp.migrateCatalog",
    "db:workflows.summaries",
    "db:workflows.summary",
    "db:workflows.allNodes",
    "db:workflows.allEdges",
    "db:workflows.nodes",
    "db:workflows.edges",
    "db:workflows.nodeKinds",
    "db:workflows.workflowsOfAgent",
    "db:workflows.savedNodes",
    "db:workflows.triggers",
    "db:workflows.revision",
    "db:workflows.nextTriggerDueAt",
    "db:workflows.dueTriggers",
    "db:workflows.advanceTrigger",
    "db:workflows.versions",
    "db:workflows.versionGraph",
    "db:workflows.newestVersion",
    "db:workflows.lastVersionAt",
    "db:workflows.create",
    "db:workflows.rename",
    "db:workflows.setPaused",
    "db:workflows.remove",
    "db:workflows.saveGraph",
    "db:workflows.restore",
    "db:workflows.addRunVersion",
    "db:channels.q",
    "db:channels.saveThreadRead",
    "db:channels.sendDirectMessage",
    "db:channels.markDirectRead",
    "db:channels.commit",
    "db:channels.deleteMessage",
    "db:channels.deleteHistory",
    "db:channels.createContext",
    "db:channels.clearAgentContexts",
    "db:channels.acceptContext",
    "db:channels.saveSummary",
    "db:channels.markRead",
    "db:workflows.q",
    "db:workflows.startRunWith",
    "db:workflows.ghAddDelivery",
    "db:workflows.ghEndWaiting",
    "db:workflows.ghAddOffline",
    "db:workflows.startRun",
    "db:workflows.addReceipt",
    "db:workflows.addStep",
    "db:threads.saveSummary",
    "db:threads.latestSummary",
    "db:threads.pinnedMessages",
    "db:threads.pinnedCount",
    "db:threads.pinner",
    "db:threads.pin",
    "db:threads.unpin",
    "db:threads.messagesContaining",
    "db:threads.deletedIds",
    "db:threads.messageIds",
    "db:threads.recordDeletedMessage",
    "db:threads.recordDeletedHistory",
    "db:threads.refreshOrder",
    "db:threads.sessions.active",
    "db:threads.sessions.list",
    "db:threads.sessions.ids",
    "db:threads.sessions.externalIds",
    "db:threads.sessions.activeThreads",
    "db:threads.sessions.bind",
    "db:threads.sessions.deactivate",
    "db:threads.sessions.updateConfig",
    "db:threads.storage.threads",
    "db:threads.storage.threadSize",
    "db:threads.storage.placementPage",
    "db:threads.history.read",
    "db:threads.history.turnTrace",
    "db:threads.writer.persistConversation",
    "db:threads.writer.persistStreamingMessage",
    "db:threads.writer.persistStreamingMessages",
    "db:threads.writer.appendMessage",
    "db:threads.writer.changedMessages",
    "db:threads.writer.persistChanges",
    "db:threads.writer.deleteHistory",
    "db:threads.composite.conversationAndMailbox",
    "db:threads.composite.conversationChangesAndMailbox",
    "db:threads.writer.upsertProviderHistory",
    "db:threads.providerHistory.ensureImport",
    "db:threads.providerHistory.stageFragment",
    "db:threads.providerHistory.markImportState",
    "db:threads.providerHistory.readImport",
    "db:threads.providerHistory.readStagedTurnPage",
    "db:threads.providerHistory.readStagedItems",
    "db:threads.providerHistory.markItemsImportedThrough",
    "db:threads.providerHistory.markTurnImported",
    "db:threads.providerHistory.compactImportedTurn",
    "db:threads.providerHistory.compactImportedItems",
    "db:threads.providerHistory.dropCompactedItems",
    "db:threads.providerHistory.importMessages",
    "db:threads.hosted.recordPending",
    "db:threads.hosted.pendingEvents",
    "db:threads.hosted.deletePending",
    "db:threads.hosted.recordActive",
    "db:threads.hosted.deleteActive",
    "db:threads.hosted.activeEvents",
    "db:threads.replay.rebuild",
    "db:threads.mailbox.replace",
    "db:threads.mailbox.apply",
    "db:threads.mailbox.pendingFileDeletions",
    "db:threads.mailbox.completeFileDeletion",
    "db:threads.mailbox.failFileDeletion",
    "db:threads.mailbox.readState",
    "db:threads.replay.compactNext",
    "db:threads.queries.read",
    "db:threads.queries.readTurn",
    "db:threads.queries.latestTurnId",
    "db:threads.queries.turnAssistantMessages",
    "db:threads.queries.activeTurnId",
    "db:threads.queries.runningTurnIds",
    "db:threads.queries.sentMessageStats",
    "db:threads.queries.revision",
    "db:threads.queries.runtime",
    "db:threads.queries.messages",
    "db:threads.queries.messagesOfItemType",
    "db:threads.queries.recoveryMessages",
    "db:threads.queries.page",
    "db:threads.queries.cursorAt",
    "db:threads.queries.countBefore",
    "db:threads.queries.hasAfter",
    "db:threads.queries.supportedCursor",
    "db:threads.queries.searchMessages",
    "db:threads.queries.searchFiles",
    "db:usage.collectionStartedAt",
    "db:usage.reroute",
    "db:usage.turnModel",
    "db:usage.startTurn",
    "db:usage.recordSkillLoad",
    "db:usage.readTurn",
    "db:usage.record",
    "db:usage.readTurnTotals",
    "db:usage.recordUsageMessage",
    "db:browser.profileList",
    "db:browser.profileGet",
    "db:browser.profileCreate",
    "db:browser.profileRename",
    "db:browser.profileSetHue",
    "db:browser.profileDelete",
    "db:browser.proxyList",
    "db:browser.proxyGet",
    "db:browser.proxyEnsureComputer",
    "db:browser.proxyPassword",
    "db:browser.proxyAssignments",
    "db:browser.proxyOfProfile",
    "db:browser.proxyCreate",
    "db:browser.proxyUpdate",
    "db:browser.proxyDelete",
    "db:browser.proxyAssign",
    "db:agentstate.waits.list",
    "db:agentstate.waits.get",
    "db:agentstate.waits.open",
    "db:agentstate.waits.count",
    "db:agentstate.waits.countByAgent",
    "db:agentstate.waits.delete",
    "db:agentstate.waits.forRoutineRun",
    "db:agentstate.waits.markWoken",
    "db:agentstate.waits.wokenBy",
    "db:agentstate.threads.task",
    "db:agentstate.threads.threadForRoutine",
    "db:agentstate.threads.taskForThread",
    "db:agentstate.threads.list",
    "db:agentstate.threads.archivedPage",
    "db:agentstate.threads.recent",
    "db:agentstate.threads.executionThreads",
    "db:agentstate.threads.openExecutionThreads",
    "db:agentstate.threads.openTaskIds",
    "db:agentstate.threads.taskIdsForAgent",
    "db:agentstate.threads.threadIdsForAgent",
    "db:agentstate.threads.titles",
    "db:agentstate.threads.branchFor",
    "db:agentstate.threads.branchSource",
    "db:agentstate.threads.branch",
    "db:agentstate.threads.create",
    "db:agentstate.threads.rename",
    "db:agentstate.threads.setOutcome",
    "db:agentstate.threads.setError",
    "db:agentstate.threads.touch",
    "db:agentstate.threads.close",
    "db:agentstate.threads.park",
    "db:agentstate.threads.reopen",
    "db:agentstate.threads.delete",
    "db:agentstate.threads.deleteForAgent",
    "db:messaging.q",
    "db:messaging.replaceAllowedRoles",
    "db:messaging.savePings",
    "db:messaging.ensureLink",
    "db:messaging.deleteForAgent",
    "db:messaging.historyRecent",
    "db:messaging.historyTrimFiles",
    "db:projects.q",
    "db:projects.create",
    "db:projects.update",
    "db:projects.delete",
    "db:projects.setChat",
    "db:projects.forgetChats",
    "db:projects.chatSearch",
    "db:routineextras.q",
    "db:routineextras.createLink",
    "db:routineextras.deleteLinks",
    "db:routineextras.clearDestination",
    "db:mailbox.q",
    "db:crm.q",
    "db:crm.find",
];

/// The areas of `codebot.db` that can move to Rust one at a time. Each has its own switch
/// (`CODEBOT_RUST_DB_MEMORY|ROSTER|USAGE|THREADS`, all off by default). A method of an area that is off is refused.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Areas {
    pub memory: bool,
    pub roster: bool,
    pub usage: bool,
    pub threads: bool,
    pub routines: bool,
    pub mcp: bool,
    pub workflows: bool,
    pub channels: bool,
    pub agentstate: bool,
    pub browser: bool,
    pub messaging: bool,
    pub projects: bool,
    pub routineextras: bool,
    pub mailbox: bool,
    pub crm: bool,
}

fn flag_on(value: Option<String>) -> bool {
    matches!(value.map(|v| v.trim().to_lowercase()).as_deref(), Some("1" | "true" | "on"))
}

impl Areas {
    pub const ALL: Areas = Areas { memory: true, roster: true, usage: true, threads: true, routines: true, mcp: true, workflows: true, channels: true, agentstate: true, browser: true, messaging: true, projects: true, routineextras: true, mailbox: true, crm: true };

    pub fn from_env() -> Self {
        let read = |name: &str| flag_on(std::env::var(name).ok());
        Self {
            memory: read("CODEBOT_RUST_DB_MEMORY"),
            roster: read("CODEBOT_RUST_DB_ROSTER"),
            usage: read("CODEBOT_RUST_DB_USAGE"),
            threads: read("CODEBOT_RUST_DB_THREADS"),
            routines: read("CODEBOT_RUST_DB_ROUTINES"),
            mcp: read("CODEBOT_RUST_DB_MCP"),
            workflows: read("CODEBOT_RUST_DB_WORKFLOWS"),
            channels: read("CODEBOT_RUST_DB_CHANNELS"),
            agentstate: read("CODEBOT_RUST_DB_AGENTSTATE"),
            browser: read("CODEBOT_RUST_DB_BROWSER"),
            messaging: read("CODEBOT_RUST_DB_MESSAGING"),
            projects: read("CODEBOT_RUST_DB_PROJECTS"),
            routineextras: read("CODEBOT_RUST_DB_ROUTINEEXTRAS"),
            mailbox: read("CODEBOT_RUST_DB_MAILBOX"),
            crm: read("CODEBOT_RUST_DB_CRM"),
        }
    }

    pub fn any(&self) -> bool {
        self.memory || self.roster || self.usage || self.threads || self.routines || self.mcp || self.workflows || self.channels || self.agentstate || self.browser || self.messaging || self.projects || self.routineextras || self.mailbox || self.crm
    }

    pub fn allows(&self, method: &str) -> bool {
        match method.strip_prefix("db:").and_then(|m| m.split_once('.')).map(|(area, _)| area) {
            Some("memory") => self.memory,
            Some("roster") => self.roster,
            Some("usage") => self.usage,
            Some("threads") => self.threads,
            Some("routines") => self.routines,
            Some("mcp") => self.mcp,
            Some("workflows") => self.workflows,
            Some("channels") => self.channels,
            Some("agentstate") => self.agentstate,
            Some("browser") => self.browser,
            Some("messaging") => self.messaging,
            Some("projects") => self.projects,
            Some("routineextras") => self.routineextras,
            Some("mailbox") => self.mailbox,
            Some("crm") => self.crm,
            _ => method == "db:init",
        }
    }

    /// The methods to register for these areas (`db:init` whenever any area is on).
    pub fn methods(&self) -> Vec<&'static str> {
        METHODS.iter().copied().filter(|m| self.allows(m) && (*m != "db:init" || self.any())).collect()
    }
}

pub const INVALID_PARAMS: i64 = -32602;
pub const INTERNAL: i64 = -32603;
pub const METHOD_NOT_FOUND: i64 = -32601;

const CLOSE_PAUSE: Duration = Duration::from_millis(5);

#[derive(Debug, Clone)]
pub struct EndpointError {
    pub code: i64,
    pub message: String,
    /// The memory selection code (`budget`, `conflict`, `user-controlled`, `query`, `missing`) when there is one.
    pub reason: Option<String>,
    /// A failure SQLite reported: its extended result code (`node:sqlite` errors carry it as `errcode`, and TS code
    /// such as the streamed-text buffer retries on BUSY, LOCKED, IOERR and FULL).
    pub sqlite_code: Option<i32>,
}

impl EndpointError {
    fn invalid(message: impl Into<String>) -> Self {
        Self { code: INVALID_PARAMS, message: message.into(), reason: None, sqlite_code: None }
    }
}

/// The extended result code of a SQLite failure inside `error` (also behind a failed migration).
pub fn sqlite_code(error: &DbError) -> Option<i32> {
    let mut source: Option<&(dyn std::error::Error + 'static)> = Some(error);
    while let Some(current) = source {
        if let Some(rusqlite::Error::SqliteFailure(failure, _)) = current.downcast_ref::<rusqlite::Error>() {
            return Some(failure.extended_code);
        }
        source = current.source();
    }
    None
}

impl From<DbError> for EndpointError {
    fn from(error: DbError) -> Self {
        match &error {
            DbError::Memory { code, message } => {
                Self { code: INTERNAL, message: message.clone(), reason: Some((*code).to_string()), sqlite_code: None }
            }
            other => Self { code: INTERNAL, message: other.to_string(), reason: None, sqlite_code: sqlite_code(other) },
        }
    }
}

type Reply = Result<Value, EndpointError>;

/// `Some(None)` = JSON null, `None` = field absent.
fn double_option<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Option<Option<String>>, D::Error> {
    Option::<String>::deserialize(d).map(Some)
}

fn params<T: DeserializeOwned>(value: &Value) -> Result<T, EndpointError> {
    serde_json::from_value(value.clone()).map_err(|e| EndpointError::invalid(format!("Invalid params: {e}")))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Agent {
    agent_id: String,
    #[serde(default)]
    memory_limit: Option<usize>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct AgentMemory {
    agent_id: String,
    memory_id: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Init {
    #[serde(default)]
    user_data: Option<String>,
    #[serde(default)]
    app_version: Option<String>,
}

pub struct MainDb {
    areas: Areas,
    default_user_data: Option<PathBuf>,
    db: Mutex<Option<CodeBotDb>>,
    lease: Mutex<Lease>,
    lease_free: Condvar,
    closed: AtomicBool,
}

/// The thread that holds the connection for a multi-call transaction ([`MainDb::begin_lease`]), and how many times.
#[derive(Default)]
struct Lease {
    owner: Option<ThreadId>,
    depth: usize,
}

impl MainDb {
    /// `default_user_data` is the app data folder when `db:init` does not carry one (`CODEBOT_USER_DATA`).
    /// All areas on (tests and tools).
    pub fn new(default_user_data: Option<PathBuf>) -> Self {
        Self::with_areas(default_user_data, Areas::ALL)
    }

    pub fn with_areas(default_user_data: Option<PathBuf>, areas: Areas) -> Self {
        Self { areas, default_user_data, db: Mutex::new(None), lease: Mutex::default(), lease_free: Condvar::new(), closed: AtomicBool::new(false) }
    }

    pub fn from_env() -> Self {
        Self::with_areas(
            std::env::var_os("CODEBOT_USER_DATA").filter(|v| !v.is_empty()).map(PathBuf::from),
            Areas::from_env(),
        )
    }

    /// Takes the connection for a transaction that spans several calls (`BEGIN IMMEDIATE` ... `COMMIT` with work in
    /// between, which Electron runs on its one JavaScript thread): until the matching [`MainDb::end_lease`], every
    /// [`MainDb::with_db`] and [`MainDb::call`] of another thread waits. Nested leases of the same thread count. A lease
    /// is per thread: begin and end it on the same (blocking) thread, never across an `.await`.
    pub fn begin_lease(&self) {
        let me = std::thread::current().id();
        let mut lease = self.lease.lock().unwrap_or_else(PoisonError::into_inner);
        while lease.owner.is_some_and(|owner| owner != me) {
            lease = self.lease_free.wait(lease).unwrap_or_else(PoisonError::into_inner);
        }
        lease.owner = Some(me);
        lease.depth += 1;
    }

    /// Ends one [`MainDb::begin_lease`] of this thread; the last one lets the other threads in. Without a lease of this
    /// thread it does nothing.
    pub fn end_lease(&self) {
        let me = std::thread::current().id();
        let mut lease = self.lease.lock().unwrap_or_else(PoisonError::into_inner);
        if lease.owner != Some(me) {
            return;
        }
        lease.depth -= 1;
        if lease.depth == 0 {
            lease.owner = None;
            self.lease_free.notify_all();
        }
    }

    /// Runs `work` inside a lease ([`MainDb::begin_lease`]); the lease ends also when `work` panics.
    pub fn leased<T>(&self, work: impl FnOnce() -> T) -> T {
        struct End<'a>(&'a MainDb);
        impl Drop for End<'_> {
            fn drop(&mut self) {
                self.0.end_lease();
            }
        }
        self.begin_lease();
        let _end = End(self);
        work()
    }

    /// The connection slot, once no other thread holds a lease. The lease is checked while the slot is locked, so a
    /// lease that begins later cannot let this call's statement run inside its transaction.
    fn slot(&self) -> MutexGuard<'_, Option<CodeBotDb>> {
        let me = std::thread::current().id();
        loop {
            let slot = self.db.lock().unwrap_or_else(PoisonError::into_inner);
            let lease = self.lease.lock().unwrap_or_else(PoisonError::into_inner);
            if lease.owner.is_none_or(|owner| owner == me) {
                drop(lease);
                return slot;
            }
            drop(slot);
            let mut lease = lease;
            while lease.owner.is_some_and(|owner| owner != me) {
                lease = self.lease_free.wait(lease).unwrap_or_else(PoisonError::into_inner);
            }
        }
    }

    fn slot_if_free(&self) -> Option<MutexGuard<'_, Option<CodeBotDb>>> {
        let slot = match self.db.try_lock() {
            Ok(slot) => slot,
            Err(TryLockError::Poisoned(poisoned)) => poisoned.into_inner(),
            Err(TryLockError::WouldBlock) => return None,
        };
        let lease = self.lease.lock().unwrap_or_else(PoisonError::into_inner);
        lease.owner.is_none().then_some(slot)
    }

    pub fn close(&self, limit: Duration) -> bool {
        let started = Instant::now();
        loop {
            if let Some(mut slot) = self.slot_if_free() {
                self.closed.store(true, Ordering::SeqCst);
                let Some(db) = slot.take() else { return true };
                return match db.close() {
                    Ok(()) => true,
                    Err(error) => {
                        tracing::warn!(%error, "the app database did not close");
                        false
                    }
                };
            }
            if started.elapsed() >= limit {
                return false;
            }
            std::thread::sleep(CLOSE_PAUSE);
        }
    }

    fn init(&self, user_data: Option<String>, app_version: Option<String>) -> Reply {
        let mut slot = self.slot();
        if slot.is_none() {
            if self.closed.load(Ordering::SeqCst) {
                return Err(EndpointError { code: INTERNAL, message: "The database is closed.".to_string(), reason: None, sqlite_code: None });
            }
            let folder = user_data
                .map(PathBuf::from)
                .or_else(|| self.default_user_data.clone())
                .ok_or_else(|| EndpointError::invalid("No app data folder: set CODEBOT_USER_DATA or send userData."))?;
            let version = app_version.unwrap_or_else(|| env!("CARGO_PKG_VERSION").to_string());
            *slot = Some(CodeBotDb::open_for_app(&folder, &version)?);
        }
        let path = slot.as_ref().map(|db| db.path.display().to_string()).unwrap_or_default();
        Ok(json!({ "path": path }))
    }

    /// Runs `work` on the open connection (tests and tools; `None` before the first call opened it).
    pub fn with_db<T>(&self, work: impl FnOnce(&CodeBotDb) -> T) -> Option<T> {
        let slot = self.slot();
        slot.as_ref().map(work)
    }

    pub fn call(&self, method: &str, input: &Value) -> Reply {
        let empty = json!({});
        let input = if input.is_null() { &empty } else { input };
        if method == "db:init" {
            let init: Init = params(input)?;
            return self.init(init.user_data, init.app_version);
        }
        if !METHODS.contains(&method) {
            return Err(EndpointError { code: METHOD_NOT_FOUND, message: format!("Unknown method {method}"), reason: None, sqlite_code: None });
        }
        if !self.areas.allows(method) {
            return Err(EndpointError {
                code: METHOD_NOT_FOUND,
                message: format!("{method} is off: its CODEBOT_RUST_DB_* switch is not set."),
                reason: None,
                sqlite_code: None,
            });
        }
        self.init(None, None)?;
        let slot = self.slot();
        let db = slot.as_ref().ok_or_else(|| EndpointError::invalid("The database is not open."))?;
        let name = method.strip_prefix("db:").unwrap_or(method);
        match name.split_once('.') {
            Some(("memory", op)) => memory_call(db, op, input),
            Some(("roster", op)) => roster_call(db, op, input),
            Some(("usage", op)) => usage_call(db, op, input),
            Some(("threads", op)) => threads_call(db, op, input),
            Some(("routines", op)) => crate::routines::call(db, op, input).map_err(EndpointError::from),
            Some(("workflows", op)) => crate::workflows::call(db, op, input).map_err(EndpointError::from),
            Some(("channels", op)) => crate::channels::call(db, op, input).map_err(EndpointError::from),
            Some(("agentstate", op)) => crate::agent_state::call(db, op, input).map_err(EndpointError::from),
            Some(("mcp", op)) => crate::mcp::call(db, op, input).map_err(EndpointError::from),
            Some(("browser", op)) => crate::browser::call(db, op, input).map_err(EndpointError::from),
            Some(("messaging", op)) => crate::messaging::call(db, op, input).map_err(EndpointError::from),
            Some(("projects", op)) => crate::projects::call(db, op, input).map_err(EndpointError::from),
            Some(("routineextras", op)) => crate::routine_extras::call(db, op, input).map_err(EndpointError::from),
            Some(("mailbox", op)) => crate::mailbox::call(db, op, input).map_err(EndpointError::from),
            Some(("crm", op)) => crate::crm::call(db, op, input).map_err(EndpointError::from),
            _ => Err(EndpointError { code: METHOD_NOT_FOUND, message: format!("Unknown method {method}"), reason: None, sqlite_code: None }),
        }
    }
}

fn to_json<T: serde::Serialize>(value: &T) -> Reply {
    serde_json::to_value(value).map_err(|e| EndpointError { code: INTERNAL, message: e.to_string(), reason: None, sqlite_code: None })
}

fn memory_call(db: &CodeBotDb, op: &str, input: &Value) -> Reply {
    let limit_of = |p: &Agent| p.memory_limit;
    match op {
        "list" | "count" | "clear" | "listSelections" | "selectionState" => {
            let p: Agent = params(input)?;
            let store = store(db, limit_of(&p));
            match op {
                "list" => to_json(&store.list(&p.agent_id)?),
                "count" => Ok(json!(store.count(&p.agent_id)?)),
                "clear" => Ok(json!(store.clear(&p.agent_id)?)),
                "listSelections" => to_json(&store.list_selections(&p.agent_id)?),
                _ => to_json(&store.selection_state(&p.agent_id)?),
            }
        }
        "get" => {
            let p: AgentMemory = params(input)?;
            to_json(&store(db, None).get(&p.agent_id, &p.memory_id)?)
        }
        "createManual" => {
            #[derive(Deserialize)]
            #[serde(rename_all = "camelCase")]
            struct P {
                agent_id: String,
                text: String,
                #[serde(default)]
                memory_limit: Option<usize>,
            }
            let p: P = params(input)?;
            to_json(&store(db, p.memory_limit).create_manual(&p.agent_id, &p.text)?)
        }
        "updateManual" => {
            #[derive(Deserialize)]
            #[serde(rename_all = "camelCase")]
            struct P {
                agent_id: String,
                memory_id: String,
                text: String,
                #[serde(default)]
                memory_limit: Option<usize>,
            }
            let p: P = params(input)?;
            to_json(&store(db, p.memory_limit).update_manual(&p.agent_id, &p.memory_id, &p.text)?)
        }
        "saveAutomatic" => {
            #[derive(Deserialize)]
            #[serde(rename_all = "camelCase")]
            struct P {
                agent_id: String,
                #[serde(default)]
                memory_id: Option<String>,
                text: String,
                source_turn_id: String,
                #[serde(default, deserialize_with = "double_option")]
                expected_updated_at: Option<Option<String>>,
                #[serde(default)]
                expected_selection_revision: Option<i64>,
                #[serde(default, deserialize_with = "double_option")]
                site: Option<Option<String>>,
                #[serde(default)]
                memory_limit: Option<usize>,
            }
            let p: P = params(input)?;
            let saved = store(db, p.memory_limit).save_automatic(
                &p.agent_id,
                p.memory_id.as_deref(),
                &p.text,
                &p.source_turn_id,
                p.expected_updated_at.as_ref().map(|o| o.as_deref()),
                p.expected_selection_revision,
                p.site.as_ref().map(|o| o.as_deref()),
            )?;
            to_json(&saved)
        }
        "delete" => {
            #[derive(Deserialize)]
            #[serde(rename_all = "camelCase")]
            struct P {
                agent_id: String,
                memory_id: String,
                #[serde(default, deserialize_with = "double_option")]
                expected_updated_at: Option<Option<String>>,
            }
            let p: P = params(input)?;
            Ok(json!(store(db, None).delete(&p.agent_id, &p.memory_id, p.expected_updated_at.as_ref().map(|o| o.as_deref()))?))
        }
        "duplicate" => {
            #[derive(Deserialize)]
            #[serde(rename_all = "camelCase")]
            struct P {
                source_agent_id: String,
                target_agent_id: String,
            }
            let p: P = params(input)?;
            to_json(&store(db, None).duplicate(&p.source_agent_id, &p.target_agent_id)?)
        }
        "listForSites" => {
            #[derive(Deserialize)]
            #[serde(rename_all = "camelCase")]
            struct P {
                agent_id: String,
                sites: Vec<String>,
                limit: usize,
            }
            let p: P = params(input)?;
            to_json(&store(db, None).list_for_sites(&p.agent_id, &p.sites, p.limit)?)
        }
        "setInclusions" => {
            #[derive(Deserialize)]
            #[serde(rename_all = "camelCase")]
            struct Change {
                memory_id: String,
                inclusion: String,
                expected_revision: i64,
            }
            #[derive(Deserialize)]
            #[serde(rename_all = "camelCase")]
            struct P {
                agent_id: String,
                changes: Vec<Change>,
                actor: String,
            }
            let p: P = params(input)?;
            if p.actor != "user" && p.actor != "agent" {
                return Err(EndpointError::invalid("actor must be user or agent."));
            }
            let changes: Vec<SelectionChange> = p
                .changes
                .into_iter()
                .map(|c| SelectionChange { memory_id: c.memory_id, inclusion: c.inclusion, expected_revision: c.expected_revision })
                .collect();
            to_json(&store(db, None).set_inclusions(&p.agent_id, &changes, p.actor == "user")?)
        }
        "search" => {
            #[derive(Deserialize)]
            #[serde(rename_all = "camelCase")]
            struct P {
                agent_id: String,
                query: String,
                #[serde(default = "default_search_limit")]
                limit: usize,
            }
            let p: P = params(input)?;
            to_json(&store(db, None).search(&p.agent_id, &p.query, p.limit)?)
        }
        "getSelection" => {
            let p: AgentMemory = params(input)?;
            to_json(&store(db, None).get_selection(&p.agent_id, &p.memory_id)?)
        }
        "initializeSelection" => {
            let p: Agent = params(input)?;
            store(db, p.memory_limit).initialize_selection(&p.agent_id)?;
            Ok(Value::Null)
        }
        "commitRemember" => {
            #[derive(Deserialize)]
            #[serde(rename_all = "camelCase")]
            struct Duplicate {
                memory_id: String,
                expected_revision: i64,
            }
            #[derive(Deserialize)]
            #[serde(rename_all = "camelCase")]
            struct P {
                agent_id: String,
                #[serde(default)]
                memory_id: Option<String>,
                text: String,
                source_turn_id: String,
                #[serde(default)]
                expected_selection_revision: Option<i64>,
                #[serde(default)]
                duplicate: Option<Duplicate>,
                inclusion: String,
                #[serde(default)]
                site: Option<String>,
                #[serde(default)]
                created_memories: Vec<String>,
                #[serde(default)]
                memory_limit: Option<usize>,
            }
            let p: P = params(input)?;
            let commit = crate::memory::RememberCommit {
                agent_id: p.agent_id.clone(),
                memory_id: p.memory_id,
                text: p.text,
                source_turn_id: p.source_turn_id,
                expected_selection_revision: p.expected_selection_revision,
                duplicate: p.duplicate.map(|d| (d.memory_id, d.expected_revision)),
                inclusion: p.inclusion,
                site: p.site,
                created_memories: p.created_memories,
            };
            Ok(json!(store(db, p.memory_limit).commit_remember(&commit)?))
        }
        "listPage" => {
            #[derive(Deserialize)]
            #[serde(rename_all = "camelCase")]
            struct P {
                agent_id: String,
                #[serde(default)]
                after: Option<String>,
            }
            let p: P = params(input)?;
            to_json(&store(db, None).list_page(&p.agent_id, p.after.as_deref())?)
        }
        _ => Err(EndpointError { code: METHOD_NOT_FOUND, message: format!("Unknown method db:memory.{op}"), reason: None, sqlite_code: None }),
    }
}

fn default_search_limit() -> usize {
    5
}

fn store(db: &CodeBotDb, limit: Option<usize>) -> AgentMemoryStore<'_> {
    match limit {
        Some(limit) => AgentMemoryStore::with_limit(db, limit),
        None => AgentMemoryStore::new(db),
    }
}

fn roster_call(db: &CodeBotDb, op: &str, input: &Value) -> Reply {
    let roster = AgentRoster::new(db);
    match op {
        // Agents come back as JSON text so the TypeScript side parses the exact stored bytes.
        "list" => Ok(json!({ "agentsJson": roster.list_agents()? })),
        "latest" => Ok(json!({ "agentsJson": roster.latest_roster_agents()? })),
        "get" => {
            #[derive(Deserialize)]
            #[serde(rename_all = "camelCase")]
            struct P {
                agent_id: String,
            }
            let p: P = params(input)?;
            Ok(json!({ "agentJson": roster.get_agent(&p.agent_id)? }))
        }
        "unclaimedThreads" => to_json(&roster.unclaimed_threads()?),
        "replace" => {
            #[derive(Deserialize)]
            #[serde(rename_all = "camelCase")]
            struct P {
                command_id: String,
                agents_json: Vec<String>,
                event_type: String,
                payload_json: String,
            }
            let p: P = params(input)?;
            roster.replace_agents(&p.command_id, &p.agents_json, &p.event_type, &p.payload_json)?;
            Ok(Value::Null)
        }
        "hardDelete" => {
            #[derive(Deserialize)]
            #[serde(rename_all = "camelCase")]
            struct P {
                command_id: String,
                agent_id: String,
                #[serde(default)]
                thread_id: Option<String>,
                payload_json: String,
            }
            let p: P = params(input)?;
            roster.hard_delete_agent(&p.command_id, &p.agent_id, p.thread_id.as_deref(), &p.payload_json)?;
            Ok(Value::Null)
        }
        _ => Err(EndpointError { code: METHOD_NOT_FOUND, message: format!("Unknown method db:roster.{op}"), reason: None, sqlite_code: None }),
    }
}

fn usage_call(db: &CodeBotDb, op: &str, input: &Value) -> Reply {
    let usage = AgentUsage::new(db);
    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct Turn {
        agent_id: String,
        session_id: String,
        turn_id: String,
        #[serde(default)]
        provider: String,
        #[serde(default)]
        model: String,
    }
    match op {
        "collectionStartedAt" => Ok(json!(usage.collection_started_at()?)),
        "reroute" => {
            let p: Turn = params(input)?;
            usage.reroute(&p.agent_id, &p.session_id, &p.turn_id, &p.model)?;
            Ok(Value::Null)
        }
        "turnModel" => {
            let p: Turn = params(input)?;
            Ok(json!(usage.turn_model(&p.agent_id, &p.session_id, &p.turn_id)?))
        }
        "startTurn" => {
            let p: Turn = params(input)?;
            usage.start_turn(&p.agent_id, &p.session_id, &p.turn_id, &p.provider, &p.model)?;
            Ok(Value::Null)
        }
        "recordSkillLoad" => {
            #[derive(Deserialize)]
            #[serde(rename_all = "camelCase")]
            struct P {
                agent_id: String,
                session_id: String,
                turn_id: String,
                item_id: String,
                provider: String,
                model: String,
                skill: String,
                tokens: Option<i64>,
                cost: Option<f64>,
                occurred_at: String,
            }
            let p: P = params(input)?;
            usage.record_skill_load(&SkillLoadSample {
                agent_id: p.agent_id,
                session_id: p.session_id,
                turn_id: p.turn_id,
                item_id: p.item_id,
                provider: p.provider,
                model: p.model,
                skill: p.skill,
                tokens: p.tokens,
                cost: p.cost,
                occurred_at: p.occurred_at,
            })?;
            Ok(Value::Null)
        }
        "record" => {
            #[derive(Deserialize)]
            #[serde(rename_all = "camelCase")]
            struct P {
                agent_id: String,
                session_id: String,
                turn_id: String,
                provider: String,
                model: String,
                counter_id: String,
                tokens: crate::usage::UsageTokens,
                #[serde(default)]
                baseline: bool,
                #[serde(default)]
                reported_cost: Option<f64>,
                #[serde(default)]
                occurred_at: Option<String>,
                #[serde(default)]
                last_request_input_tokens: Option<f64>,
                #[serde(default)]
                smallest_request_input_tokens: Option<f64>,
                #[serde(default)]
                previous_tokens: Option<crate::usage::UsageTokens>,
                #[serde(default)]
                cost_counter_id: Option<String>,
                #[serde(default)]
                zero_cost_unpriced: bool,
                digest: String,
                reported_basis: String,
            }
            let p: P = params(input)?;
            usage.record(&crate::usage::UsageSampleInput {
                agent_id: p.agent_id,
                session_id: p.session_id,
                turn_id: p.turn_id,
                provider: p.provider,
                model: p.model,
                counter_id: p.counter_id,
                tokens: p.tokens,
                baseline: p.baseline,
                reported_cost: p.reported_cost,
                occurred_at: p.occurred_at,
                last_request_input_tokens: p.last_request_input_tokens,
                smallest_request_input_tokens: p.smallest_request_input_tokens,
                previous_tokens: p.previous_tokens,
                cost_counter_id: p.cost_counter_id,
                zero_cost_unpriced: p.zero_cost_unpriced,
                digest: p.digest,
                reported_basis: p.reported_basis,
            })?;
            Ok(Value::Null)
        }
        "readTurnTotals" => {
            #[derive(Deserialize)]
            #[serde(rename_all = "camelCase")]
            struct P {
                agent_id: String,
                turn_id: String,
                since: String,
            }
            let p: P = params(input)?;
            Ok(match usage.read_turn_totals(&p.agent_id, &p.turn_id, &p.since)? {
                Some((tokens, cached_input, cost_usd)) => json!({ "tokens": tokens, "cachedInput": cached_input, "costUsd": cost_usd }),
                None => Value::Null,
            })
        }
        "recordUsageMessage" => {
            #[derive(Deserialize)]
            #[serde(rename_all = "camelCase")]
            struct P {
                agent_id: String,
                message_id: String,
                turn_id: String,
                provider: String,
                model: String,
                kind: String,
                created_at: String,
            }
            let p: P = params(input)?;
            usage.record_usage_message(&p.agent_id, &p.message_id, &p.turn_id, &p.provider, &p.model, &p.kind, &p.created_at)?;
            Ok(Value::Null)
        }
        "readTurn" => {
            #[derive(Deserialize)]
            #[serde(rename_all = "camelCase")]
            struct P {
                agent_id: String,
                turn_id: String,
                since: String,
            }
            let p: P = params(input)?;
            to_json(&usage.read_turn(&p.agent_id, &p.turn_id, &p.since)?)
        }
        _ => Err(EndpointError { code: METHOD_NOT_FOUND, message: format!("Unknown method db:usage.{op}"), reason: None, sqlite_code: None }),
    }
}

fn threads_call(db: &CodeBotDb, op: &str, input: &Value) -> Reply {
    let summaries = crate::threads::ThreadSummaries::new(db);
    match op {
        "saveSummary" => {
            #[derive(Deserialize)]
            #[serde(rename_all = "camelCase")]
            struct P {
                id: String,
                thread_id: String,
                #[serde(default)]
                through_message_id: Option<String>,
                text: String,
                estimated_tokens: i64,
                created_at: String,
                payload_json: String,
            }
            let p: P = params(input)?;
            let summary = crate::threads::StoredThreadSummary {
                id: p.id,
                thread_id: p.thread_id,
                through_message_id: p.through_message_id,
                text: p.text,
                estimated_tokens: p.estimated_tokens,
                created_at: p.created_at,
            };
            summaries.save(&summary, &p.payload_json)?;
            to_json(&summary)
        }
        "latestSummary" => {
            #[derive(Deserialize)]
            #[serde(rename_all = "camelCase")]
            struct P {
                thread_id: String,
            }
            let p: P = params(input)?;
            to_json(&summaries.latest(&p.thread_id)?)
        }
        other if other.starts_with("providerHistory.") => provider_history_call(db, other, input),
        "hosted.recordPending" => {
            crate::hosted_site::record_pending(db, input.get("event").unwrap_or(&Value::Null))?;
            Ok(Value::Null)
        }
        "hosted.recordActive" => {
            crate::hosted_site::record_active(db, input.get("event").unwrap_or(&Value::Null))?;
            Ok(Value::Null)
        }
        "hosted.pendingEvents" => Ok(crate::hosted_site::pending_events(db.connection())?),
        "hosted.activeEvents" => Ok(crate::hosted_site::active_events(db.connection())?),
        "hosted.deletePending" => {
            let t = |k: &str| input.get(k).and_then(Value::as_str).unwrap_or("");
            db.delete_events_and_receipt(&format!("hosted-site-terminal-pending:{}:{}:{}", t("agentId"), t("operationId"), t("status")))?;
            Ok(Value::Null)
        }
        "hosted.deleteActive" => {
            let t = |k: &str| input.get(k).and_then(Value::as_str).unwrap_or("");
            db.delete_events_and_receipt(&format!("hosted-site-active:{}:{}", t("agentId"), t("operationId")))?;
            Ok(Value::Null)
        }
        // Composite saves: one Rust transaction (mailbox write first, then the conversation write),
        // the same order and atomicity as the TS `withTransaction` wrappers.
        "composite.conversationAndMailbox" => {
            let saved = crate::schema::with_transaction(db.connection(), || {
                crate::mailbox_projection::replace_mailbox_state(db, &input["mailbox"])?;
                crate::conversation_writer::persist_conversation(db, &input["conversation"])
            })?;
            Ok(saved)
        }
        "composite.conversationChangesAndMailbox" => {
            let revision = crate::schema::with_transaction(db.connection(), || {
                crate::mailbox_projection::apply_mailbox_changes(db, &input["mailbox"])?;
                crate::conversation_writer::persist_conversation_changes(db, &input["conversation"])
            })?;
            to_json(&revision)
        }
        "mailbox.replace" => to_json(&crate::mailbox_projection::replace_mailbox_state(db, input)?),
        "mailbox.apply" => to_json(&crate::mailbox_projection::apply_mailbox_changes(db, input)?),
        "mailbox.pendingFileDeletions" => Ok(crate::mailbox_projection::pending_file_deletions(db.connection())?),
        "mailbox.completeFileDeletion" => {
            crate::mailbox_projection::complete_file_deletion(db.connection(), input.get("id").and_then(Value::as_str).unwrap_or(""))?;
            Ok(Value::Null)
        }
        "mailbox.failFileDeletion" => {
            crate::mailbox_projection::fail_file_deletion(db.connection(), input.get("id").and_then(Value::as_str).unwrap_or(""), input.get("error").and_then(Value::as_str).unwrap_or(""))?;
            Ok(Value::Null)
        }
        "mailbox.readState" => Ok(crate::mailbox_projection::read_mailbox_state(db.connection())?),
        "replay.rebuild" => Ok(crate::thread_replay::rebuild_thread_projection(db, input)?),
        "replay.compactNext" => Ok(crate::thread_replay::compact_next(db, input)?),
        other if other.starts_with("queries.") => conversation_queries_call(db, other, input),
        other if other.starts_with("sessions.") || other.starts_with("storage.") || other.starts_with("history.") || other.starts_with("writer.") => {
            thread_misc_call(db, other, input)
        }
        other => thread_messages_call(db, other, input),
    }
}

/// Thread messages, piece 2 (WIP, not routed from TypeScript yet): pins, deletions, order keys.
fn thread_messages_call(db: &CodeBotDb, op: &str, input: &Value) -> Reply {
    use crate::thread_messages as tm;
    #[derive(Deserialize, Default)]
    #[serde(rename_all = "camelCase", default)]
    struct P {
        thread_id: String,
        thread_ids: Vec<String>,
        message_id: String,
        limit: i64,
        quote: String,
        pinned_at: String,
        pinned_by: Value,
        deleted_at: String,
    }
    let p: P = params(input)?;
    let conn = db.connection();
    match op {
        "pinnedMessages" => to_json(&tm::pinned_thread_messages(conn, &p.thread_ids, p.limit)?),
        "pinnedCount" => to_json(&tm::pinned_thread_message_count(conn, &p.thread_id)?),
        "pinner" => to_json(&tm::thread_message_pinner(conn, &p.thread_id, &p.message_id)?),
        "messagesContaining" => to_json(&tm::thread_messages_containing(conn, &p.thread_id, &p.quote, p.limit)?),
        "deletedIds" => to_json(&tm::deleted_thread_message_ids(conn, &p.thread_id)?),
        "messageIds" => to_json(&tm::thread_message_ids(conn, &p.thread_id)?),
        "pin" | "unpin" | "recordDeletedMessage" | "recordDeletedHistory" | "refreshOrder" => {
            let tx = conn.unchecked_transaction().map_err(DbError::from)?;
            match op {
                "pin" => tm::pin_thread_message(&tx, &p.thread_id, &p.message_id, &p.pinned_at, &p.pinned_by)?,
                "unpin" => tm::unpin_thread_message(&tx, &p.thread_id, &p.message_id)?,
                "recordDeletedMessage" => tm::record_deleted_thread_message(&tx, &p.thread_id, &p.message_id, &p.deleted_at)?,
                "recordDeletedHistory" => tm::record_deleted_thread_history(&tx, &p.thread_id, &p.deleted_at)?,
                _ => tm::refresh_thread_order(&tx, &p.thread_id)?,
            }
            tx.commit().map_err(DbError::from)?;
            Ok(Value::Null)
        }
        _ => Err(EndpointError { code: METHOD_NOT_FOUND, message: format!("Unknown method db:threads.{op}"), reason: None, sqlite_code: None }),
    }
}

/// Thread piece 3 (WIP, not routed from TypeScript yet): provider sessions, storage queries, agent history.
fn thread_misc_call(db: &CodeBotDb, op: &str, input: &Value) -> Reply {
    use crate::conversation_writer as cw;
    use crate::thread_misc as tm;
    if let Some(write) = op.strip_prefix("writer.") {
        return match write {
            "persistConversation" => Ok(cw::persist_conversation(db, input)?),
            "persistStreamingMessage" => to_json(&cw::persist_streaming_message(db, input)?),
            "persistStreamingMessages" => {
                let inputs = input.get("inputs").and_then(Value::as_array).cloned().unwrap_or_default();
                Ok(cw::persist_streaming_messages(db, &inputs)?)
            }
            "appendMessage" => to_json(&cw::append_conversation_message(db, input)?),
            "changedMessages" => {
                let messages = input.get("messages").and_then(Value::as_array).cloned().unwrap_or_default();
                to_json(&cw::changed_conversation_messages(db, input.get("threadId").and_then(Value::as_str).unwrap_or(""), &messages)?)
            }
            "persistChanges" => to_json(&cw::persist_conversation_changes(db, input)?),
            "deleteHistory" => to_json(&cw::delete_thread_history(db, input)?),
            "upsertProviderHistory" => to_json(&cw::upsert_provider_history_message(db, input)?),
            _ => Err(EndpointError { code: METHOD_NOT_FOUND, message: format!("Unknown method db:threads.{op}"), reason: None, sqlite_code: None }),
        };
    }
    #[derive(Deserialize, Default)]
    #[serde(rename_all = "camelCase", default)]
    struct P {
        thread_id: String,
        agent_id: Option<String>,
        provider: String,
        external_session_id: Option<String>,
        session: Value,
        payload_json: String,
        command_id: String,
        now: String,
        session_id: String,
        model: String,
        effort: String,
        after_id: String,
        limit: Option<i64>,
        selection: Value,
        turn_id: String,
    }
    let p: P = params(input)?;
    let sessions = tm::ProviderSessions::new(db);
    let conn = db.connection();
    match op {
        "sessions.active" => to_json(&sessions.active(&p.thread_id, &p.provider)?),
        "sessions.list" => to_json(&sessions.list(&p.thread_id)?),
        "sessions.ids" => to_json(&sessions.ids(p.external_session_id.as_deref())?),
        "sessions.externalIds" => to_json(&sessions.external_ids()?),
        "sessions.activeThreads" => to_json(&sessions.active_threads(p.agent_id.as_deref().unwrap_or(""))?),
        "sessions.bind" => to_json(&sessions.bind(&p.session, &p.payload_json)?),
        "sessions.deactivate" => {
            sessions.deactivate(&p.thread_id, &p.command_id, &p.now)?;
            Ok(Value::Null)
        }
        "sessions.updateConfig" => {
            sessions.update_config(&p.session_id, &p.thread_id, &p.model, &p.effort, &p.now)?;
            Ok(Value::Null)
        }
        "storage.threads" => to_json(&tm::storage_threads(conn, p.agent_id.as_deref())?),
        "storage.threadSize" => to_json(&tm::storage_thread_size(conn, &p.thread_id)?),
        "storage.placementPage" => to_json(&tm::storage_placement_page(conn, &p.after_id, p.limit.unwrap_or(500))?),
        "history.read" => to_json(&tm::read_agent_history(conn, p.agent_id.as_deref().unwrap_or(""), &p.thread_id, &p.selection)?),
        "history.turnTrace" => to_json(&tm::turn_trace(conn, &p.thread_id, &p.turn_id)?),
        _ => Err(EndpointError { code: METHOD_NOT_FOUND, message: format!("Unknown method db:threads.{op}"), reason: None, sqlite_code: None }),
    }
}

/// Thread piece 5 (WIP, not routed from TypeScript yet): conversation reads.
fn conversation_queries_call(db: &CodeBotDb, op: &str, input: &Value) -> Reply {
    use crate::conversation_queries as q;
    let conn = db.connection();
    let text = |key: &str| input.get(key).and_then(Value::as_str);
    let int = |key: &str, default: i64| input.get(key).and_then(Value::as_i64).unwrap_or(default);
    let agent = text("agentId").unwrap_or("");
    let thread = text("threadId");
    let strings = |key: &str| -> Vec<String> {
        input.get(key).and_then(Value::as_array).map(|a| a.iter().filter_map(|v| v.as_str().map(String::from)).collect()).unwrap_or_default()
    };
    let exclusions = input.get("exclusions").cloned().unwrap_or(Value::Null);
    let op = op.strip_prefix("queries.").unwrap_or(op);
    match op {
        "read" => Ok(q::read_conversation(conn, agent, thread)?),
        "readTurn" => Ok(q::read_turn_conversation(conn, agent, thread.unwrap_or(""), text("turnId").unwrap_or(""))?),
        "latestTurnId" => to_json(&q::read_latest_turn_id(conn, &strings("turnIds"))?),
        "turnAssistantMessages" => to_json(&q::read_turn_assistant_messages(conn, agent, text("turnId").unwrap_or(""))?),
        "activeTurnId" => to_json(&q::read_active_turn_id(conn, agent, thread)?),
        "runningTurnIds" => Ok(q::read_running_turn_ids(conn)?),
        "sentMessageStats" => Ok(q::read_sent_message_stats(conn)?),
        "revision" => to_json(&q::read_conversation_revision(conn, agent, thread)?),
        "runtime" => Ok(q::read_conversation_runtime(conn, agent, thread)?),
        "messages" => to_json(&q::read_conversation_messages(conn, agent, thread, &strings("messageIds"))?),
        "messagesOfItemType" => to_json(&q::read_messages_of_item_type(conn, agent, thread.unwrap_or(""), text("itemType").unwrap_or(""))?),
        "recoveryMessages" => to_json(&q::read_recovery_messages(conn, agent, thread, text("activeTurnId"))?),
        "page" => Ok(q::read_conversation_page(conn, agent, thread, input.get("anchor").unwrap_or(&Value::Null), int("limit", 0), &exclusions)?),
        "cursorAt" => to_json(&q::conversation_cursor_at(conn, thread.unwrap_or(""), text("messageId").unwrap_or(""))?),
        "countBefore" => to_json(&q::conversation_count_before(conn, thread.unwrap_or(""), text("messageId").unwrap_or(""), &exclusions)?),
        "hasAfter" => to_json(&q::conversation_has_after(conn, thread.unwrap_or(""), text("messageId").unwrap_or(""), &exclusions)?),
        "supportedCursor" => to_json(&q::supported_conversation_cursor(conn, thread.unwrap_or(""), text("through"), &exclusions)?),
        "searchMessages" => Ok(q::search_conversation_messages(
            conn,
            text("query").unwrap_or(""),
            text("agentId"),
            text("cursor"),
            int("limit", 0),
            input.get("includeSideThreads").and_then(Value::as_bool).unwrap_or(false),
        )?),
        "searchFiles" => Ok(q::search_conversation_files(conn, text("query").unwrap_or(""), text("cursor"), int("limit", 0))?),
        _ => Err(EndpointError { code: METHOD_NOT_FOUND, message: format!("Unknown method db:threads.queries.{op}"), reason: None, sqlite_code: None }),
    }
}

/// Thread piece 8 (WIP, not routed from TypeScript yet): provider history staging.
fn provider_history_call(db: &CodeBotDb, op: &str, input: &Value) -> Reply {
    use crate::provider_history as ph;
    let op = op.strip_prefix("providerHistory.").unwrap_or(op);
    let unit = |result: crate::schema::Result<()>| -> Reply {
        result?;
        Ok(Value::Null)
    };
    match op {
        "ensureImport" => Ok(ph::ensure_import(db, input)?),
        "stageFragment" => Ok(ph::stage_fragment(db, input)?),
        "markImportState" => unit(ph::mark_import_state(db, input)),
        "readImport" => Ok(ph::read_import_value(db.connection(), input.get("sessionId").and_then(Value::as_str).unwrap_or(""))?),
        "readStagedTurnPage" => Ok(ph::read_staged_turn_page(db.connection(), input)?),
        "readStagedItems" => Ok(ph::read_staged_items(db.connection(), input)?),
        "markItemsImportedThrough" => unit(ph::mark_items_imported_through(db, input)),
        "markTurnImported" => unit(ph::mark_turn_imported(db, input)),
        "compactImportedTurn" => unit(ph::compact_imported_turn(db, input)),
        "compactImportedItems" => Ok(ph::compact_imported_items(db, input)?),
        "dropCompactedItems" => unit(ph::drop_compacted_items(db, input)),
        "importMessages" => unit(ph::import_messages(db, input)),
        _ => Err(EndpointError { code: METHOD_NOT_FOUND, message: format!("Unknown method db:threads.providerHistory.{op}"), reason: None, sqlite_code: None }),
    }
}

#[cfg(test)]
mod lease_tests {
    use super::*;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::Duration;

    fn open() -> (tempfile::TempDir, Arc<MainDb>) {
        let folder = tempfile::tempdir().expect("temp");
        let db = Arc::new(MainDb::new(Some(folder.path().to_path_buf())));
        db.call("db:init", &json!({})).expect("open");
        (folder, db)
    }

    #[test]
    fn another_thread_waits_until_the_last_lease_ends() {
        let (_folder, db) = open();
        db.begin_lease();
        db.begin_lease();
        db.with_db(|db| db.connection().execute_batch("CREATE TABLE t (v TEXT); BEGIN IMMEDIATE")).expect("open").expect("begin");
        let done = Arc::new(AtomicBool::new(false));
        let other = {
            let (db, done) = (Arc::clone(&db), Arc::clone(&done));
            std::thread::spawn(move || {
                // Inside the lease this would join the open transaction; it must wait for the commit.
                let in_transaction = db.with_db(|db| !db.connection().is_autocommit()).expect("open");
                done.store(true, Ordering::SeqCst);
                in_transaction
            })
        };
        std::thread::sleep(Duration::from_millis(150));
        assert!(!done.load(Ordering::SeqCst), "the other thread ran inside the lease");
        db.with_db(|db| db.connection().execute_batch("INSERT INTO t VALUES ('a'); COMMIT")).expect("open").expect("commit");
        db.end_lease();
        std::thread::sleep(Duration::from_millis(100));
        assert!(!done.load(Ordering::SeqCst), "one lease is still held");
        db.end_lease();
        assert!(!other.join().expect("the other thread"), "the other thread saw the open transaction");
        // A call from another thread also waits.
        db.begin_lease();
        let call = {
            let db = Arc::clone(&db);
            std::thread::spawn(move || db.call("db:init", &json!({})).is_ok())
        };
        std::thread::sleep(Duration::from_millis(100));
        assert!(!call.is_finished());
        db.end_lease();
        assert!(call.join().expect("the call"));
    }

    #[test]
    fn a_lease_ends_when_its_work_panics_and_a_stray_end_does_nothing() {
        let (_folder, db) = open();
        db.end_lease();
        let panicked = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| db.leased(|| panic!("boom"))));
        assert!(panicked.is_err());
        let other = {
            let db = Arc::clone(&db);
            std::thread::spawn(move || db.with_db(|_| ()).is_some())
        };
        assert!(other.join().expect("not blocked"));
        assert_eq!(db.leased(|| db.with_db(|_| 7)), Some(7));
    }
}
