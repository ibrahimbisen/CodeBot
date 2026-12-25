//! `AgentRemoval` (`src/backend/agent/agent-removal.ts`) and `AgentService.deleteAgent`: the delete of an agent with all
//! its data, the checks before it (`ensureDeletable`, `#assertIdle`), and `deleteData`, which the create and duplicate
//! rollbacks use too.
//!
//! Owner: AGENT-STORE. The steps of other parts call their owners' functions: the provider process hooks call
//! AGENT-PROV's runtime, the messaging step calls the [`AgentMessaging`] port that MSG-DB sets. The saved API keys and
//! the agent's Electron browser partition are removed here (RP-020).
use crate::engine_routes::thread_calls;
use crate::error::{AgentError, AgentResult};
use crate::host::AgentHost;
use crate::store::Agent;
use serde_json::{Value, json};
use std::collections::HashSet;
use std::sync::Arc;
use std::time::Duration;

/// `WORK_SETTLE_WAIT_MS`.
const WORK_SETTLE_WAIT: Duration = Duration::from_secs(30);

/// A step of another part that the host does not have yet.
fn seam(name: &str) {
    tracing::debug!(seam = name, "This step of the agent removal has no Rust part yet. CodeBot skips it.");
}

/// The messaging part of the agent delete (`MessagingThreads.deleteForAgent`, `messaging.store.restoreOrchestrator`).
/// MSG-DB sets it with `host.lifecycle().set_messaging(..)`, so that the host does not depend on the messaging app.
pub trait AgentMessaging: Send + Sync {
    /// The ids of the agent's messaging threads; each is forgotten as an execution thread before the delete.
    fn thread_ids_for_agent(&self, agent_id: &str) -> Vec<String>;
    /// Deletes the agent's messaging data and returns the connections it orchestrated. An error stops the removal.
    fn delete_for_agent(&self, agent_id: &str) -> Result<Vec<String>, String>;
    /// Gives the orchestrator role of these connections back to the agent, after a removal that failed.
    fn restore_orchestrator(&self, agent_id: &str, connections: &[String]) -> Result<(), String>;
}

/// The places of an agent outside the agent service: its team roles (`host.copyAgentAccess`), its Library folders
/// (`libraryFolders.removeAgent`) and its workflows. The core sets them with `host.lifecycle().set_places(..)`.
pub trait AgentPlaces: Send + Sync {
    /// `host.copyAgentAccess(sourceAgentId, agentId)`: the copy gets the team roles of the source. A failure is only
    /// logged.
    fn copy_agent_access(&self, source_agent_id: &str, agent_id: &str);
    /// `libraryFolders.removeAgent(agentId)`: the agent's Library folders and the file places in them go. A failure is
    /// only logged.
    fn remove_library_folders(&self, agent_id: &str);
    /// `libraryFolders.reconcileAgents(agentIds)` and `.reconcileFiles(fileIds)` at the start: the Library forgets the
    /// agents and files that are gone. A failure is only logged.
    fn settle_library_folders(&self, _agent_ids: &HashSet<String>, _file_ids: &HashSet<String>) {}
    fn revoke_approval(&self, agent_id: &str, known_agent_ids: &[String]) -> Result<(), String>;
    fn end_approval_delete(&self, agent_id: &str, remaining_agent_ids: &[String]);
    /// `workflowStore.workflowsOfAgent(agentId)`: read before the delete, which takes the agent out of its workflows.
    fn workflows_of_agent(&self, _agent_id: &str) -> Vec<String> {
        Vec::new()
    }
    /// `service.notifyWorkflowsChanged(workflowId)`: an open workflow shows that the agent is gone.
    fn workflows_changed(&self, _workflow_ids: &[String]) {}
}

/// Stage "messaging", `messaging.deleteForAgent(agentId)`: each messaging thread of the agent is forgotten
/// (`hooks.forgetThread`, [`forget_execution_thread`]), then the messaging data goes. Without a port, a skipped step.
async fn delete_messaging(host: &Arc<AgentHost>, agent_id: &str) -> AgentResult<Vec<String>> {
    let Some(messaging) = host.lifecycle().messaging() else {
        seam("messaging.deleteForAgent");
        return Ok(Vec::new());
    };
    for thread_id in messaging.thread_ids_for_agent(agent_id) {
        forget_execution_thread(host, &thread_id).await?;
    }
    messaging.delete_for_agent(agent_id).map_err(AgentError::new)
}

/// The `tapError` of the removal: the agent keeps its orchestrator roles when it is still in the store.
fn restore_orchestrator(host: &Arc<AgentHost>, agent_id: &str, connections: &[String]) {
    let Some(messaging) = host.lifecycle().messaging() else { return };
    let still_there = host.store().is_ok_and(|store| store.has(agent_id));
    if !still_there {
        return;
    }
    if let Err(error) = messaging.restore_orchestrator(agent_id, connections) {
        tracing::warn!(error = %error, "Could not restore a deleted agent's orchestrator role.");
    }
}

/// The cause kinds of `AgentRemovalFailed` that the delete keeps (`AgentFolderInUse`, `AgentFolderLocked`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FolderCause {
    InUse,
    Locked,
}

/// A failure of the removal: the error and, for the folder causes, their kind.
struct RemovalFailure {
    error: AgentError,
    folder: Option<FolderCause>,
}

impl From<AgentError> for RemovalFailure {
    fn from(error: AgentError) -> Self {
        Self { error, folder: None }
    }
}

fn folder_failure(key: &str, folder: FolderCause) -> RemovalFailure {
    RemovalFailure { error: AgentError::text(key), folder: Some(folder) }
}

/// `removalErrorCode(failure)`: the code of a Node error (`EBUSY`, ...), here the errno part of the reference.
fn error_code(error: &AgentError) -> Option<&str> {
    error.reference.as_deref().and_then(|reference| reference.strip_prefix("errno/"))
}

// ---------- the checks ----------

/// `#assertIdle(agentId)`: no unfinished delivery (or, while a usage limit holds the agent, no started delivery and no
/// channel queue hold), no working turn, no held compaction.
fn assert_idle(host: &Arc<AgentHost>, agent_id: &str) -> AgentResult<()> {
    let usage_limit_holds = !host.usage_limits().may_drain(agent_id);
    let pending_work = if usage_limit_holds {
        host.mailbox().with(|mailbox| mailbox.has_started_delivery(agent_id))
            || crate::channels::queue_hold(host, agent_id)?.is_object()
    } else {
        host.mailbox().with(|mailbox| mailbox.has_unfinished_delivery(agent_id))
    };
    let working = host
        .conversation()
        .with(host, |runtime| runtime.any_working_snapshot(agent_id))
        .map_err(AgentError::new)?
        .is_some_and(|snapshot| snapshot.get("activeTurnId").and_then(Value::as_str).is_some_and(|turn| !turn.is_empty()));
    if pending_work || working || !host.compaction().held_threads(agent_id).is_empty() {
        return Err(AgentError::text("error.agent.stopBeforeDelete"));
    }
    Ok(())
}

/// `#deletable(agentId)`: not being deleted, idle; the agent (none when the store does not have it).
fn deletable(host: &Arc<AgentHost>, agent_id: &str) -> AgentResult<Option<Agent>> {
    if host.lifecycle().is_deleting(agent_id) {
        return Err(AgentError::text("error.agent.deletionBusy"));
    }
    assert_idle(host, agent_id)?;
    Ok(host.store()?.get(agent_id))
}

/// `ensureDeletable(agentId)`.
pub fn ensure_deletable(host: &Arc<AgentHost>, agent_id: &str) -> AgentResult<()> {
    deletable(host, agent_id).map(drop)
}

// ---------- delete ----------

/// `AgentService.deleteAgent(agentId)`: the plan continuation of the agent ends, the removal runs, then the step details
/// of the agent go (RT-WIRE3's step details: a seam).
pub async fn delete_agent(host: &Arc<AgentHost>, agent_id: &str) -> AgentResult<()> {
    cancel_plan_continuation(host, agent_id).await;
    delete(host, agent_id).await?;
    crate::engine_routes::workspace::forget_working_folder(host, agent_id);
    host.step_details().delete_agent(agent_id);
    Ok(())
}

/// `#planContinuation.cancel(agentId)` (every lane of the agent) on the Rust plan continuation.
async fn cancel_plan_continuation(host: &Arc<AgentHost>, agent_id: &str) {
    if let Err(error) = host.engine_call("runtime:planContinuation.cancel", json!({ "agentId": agent_id })).await {
        tracing::warn!(error = %error.message, "The plan continuation of a deleted agent was not cancelled.");
    }
}

/// `AgentRemoval.delete(agentId)`: a folder in use becomes `error.agent.deleteWhenFolderFree`, and the agent is kept
/// in the held folders until a delete ends otherwise.
pub async fn delete(host: &Arc<AgentHost>, agent_id: &str) -> AgentResult<()> {
    let outcome = delete_now(host, agent_id).await;
    let in_use = matches!(&outcome, Err(RemovalFailure { folder: Some(FolderCause::InUse), .. }));
    host.lifecycle().set_held_folder(agent_id, in_use);
    outcome.map_err(|failure| {
        if failure.folder == Some(FolderCause::InUse) {
            AgentError::text("error.agent.deleteWhenFolderFree")
        } else {
            failure.error
        }
    })
}

/// `#deleteAgent(agentId)` (`Effect.acquireUseRelease`): the agent is marked as being deleted and its deliveries are
/// blocked; its work settles, then its data goes; the release runs in every case.
async fn delete_now(host: &Arc<AgentHost>, agent_id: &str) -> Result<(), RemovalFailure> {
    let agent = deletable(host, agent_id)?;
    let was_pending = host.lifecycle().begin_delete(agent_id);
    host.mailbox().with(|mailbox| mailbox.block_agent_deliveries(agent_id));
    let used = remove_settled(host, agent_id, agent, was_pending).await;
    host.mailbox().with(|mailbox| mailbox.release_agent_deliveries(agent_id));
    host.lifecycle().end_delete(agent_id);
    crate::routine_crud::arm(host);
    if host.store().is_ok_and(|store| store.has(agent_id)) {
        crate::engine_routes::drain::schedule_drain(host, agent_id);
    }
    used
}

/// The use part of `#deleteAgent`.
async fn remove_settled(
    host: &Arc<AgentHost>,
    agent_id: &str,
    agent: Option<Agent>,
    was_pending: bool,
) -> Result<(), RemovalFailure> {
    settle_work(host, agent_id).await?;
    assert_idle(host, agent_id)?;
    let current = host.store()?.get(agent_id).or(agent);
    crate::routine_crud::arm(host);
    let target = current.unwrap_or_else(|| {
        let mut stub = Agent::new();
        stub.insert("id".into(), json!(agent_id));
        stub.insert("threadId".into(), Value::Null);
        stub
    });
    delete_data(host, &target).await?;
    // `channels.removeDeletedMembers(new Set(store.list().map(id)))`: the agents that are gone leave their channels.
    let remaining: std::collections::HashSet<String> =
        host.store()?.list().iter().map(|agent| crate::store::agent::id(agent).to_string()).collect();
    if let Err(error) = crate::channels::commands::remove_deleted_members(host, &remaining) {
        tracing::warn!(error = %error.message, "A deleted agent stayed a member of its channels.");
    }
    host.lifecycle().forget_pending(agent_id);
    if !was_pending {
        super::emit_agents_changed(host)?;
    }
    Ok(())
}

/// `#settleWork(agentId)`: the lanes of the agent end, then the model moves settle (`endpoints.runExclusive`), within
/// 30 s.
async fn settle_work(host: &Arc<AgentHost>, agent_id: &str) -> Result<(), RemovalFailure> {
    let settle = async {
        if let Some(drained) = crate::engine_routes::drain::task_for(host, Some(agent_id)) {
            drained.await;
        }
        drop(host.endpoints_exclusive().await);
    };
    tokio::time::timeout(WORK_SETTLE_WAIT, settle).await.map_err(|_| AgentError::text("error.agent.stopBeforeDelete").into())
}

async fn delete_data(host: &Arc<AgentHost>, agent: &Agent) -> Result<(), RemovalFailure> {
    let agent_id = crate::store::agent::id(agent).to_string();
    let places = host.lifecycle().places();
    if let Some(places) = &places {
        let known = agent_ids(host)?;
        places.revoke_approval(&agent_id, &known).map_err(|error| {
            tracing::warn!(error = %error, "The approval rule of a deleted agent was not taken back.");
            RemovalFailure::from(AgentError::text("error.agent.deleteIncomplete"))
        })?;
    }
    let workflows = places.as_ref().map(|places| places.workflows_of_agent(&agent_id)).unwrap_or_default();
    let removed = remove_agent_data(host, agent).await.map_err(|failure| match failure.folder {
        Some(_) => failure,
        None => AgentError::text("error.agent.deleteIncomplete").into(),
    });
    if let Some(places) = &places {
        let remaining = agent_ids(host).unwrap_or_default();
        places.end_approval_delete(&agent_id, &remaining);
        if removed.is_ok() {
            places.workflows_changed(&workflows);
        }
    }
    removed
}

fn agent_ids(host: &AgentHost) -> AgentResult<Vec<String>> {
    Ok(host.store()?.list().iter().map(|agent| crate::store::agent::id(agent).to_string()).collect())
}

async fn clear_channel_contexts(host: &Arc<AgentHost>, agent_id: &str) -> AgentResult<()> {
    let thread_ids = crate::channels::store::store(host).context_threads_for_agent(agent_id)?;
    for thread_id in &thread_ids {
        forget_execution_thread(host, thread_id).await?;
    }
    crate::channels::store::store(host).clear_agent_contexts(agent_id)
}

/// `deleteData(agent)` for the rollbacks of create and duplicate.
pub async fn delete_agent_data(host: &Arc<AgentHost>, agent: &Agent) -> AgentResult<()> {
    delete_data(host, agent).await.map_err(|failure| failure.error)
}

/// The provider sessions of a thread (`store.database.listProviderSessions(threadId)`).
fn provider_sessions(host: &AgentHost, thread_id: Option<&str>) -> AgentResult<Vec<Value>> {
    let Some(thread_id) = thread_id else { return Ok(Vec::new()) };
    host.store()?.database().with(|db| codebot_db::thread_misc::ProviderSessions::new(db).list(thread_id))
}

fn text<'a>(value: &'a Value, key: &str) -> &'a str {
    value.get(key).and_then(Value::as_str).unwrap_or_default()
}

/// `threads.deleteProviderSessionFiles(session.externalSessionId, session.id)`.
async fn delete_session_files(host: &Arc<AgentHost>, session: &Value) -> AgentResult<()> {
    let database_id = session.get("id").and_then(Value::as_str);
    thread_calls::delete_provider_session_files(host, text(session, "externalSessionId"), database_id).await
}

/// The shared Claude client gives up no chat when a session is released, so the background commands of a deleted
/// agent, which have no time limit, would run on.
async fn close_claude_chats(host: &Arc<AgentHost>, agent_id: &str) {
    let Some(client) = host.providers().current_client("claude") else { return };
    if let Err(error) = crate::delivery::provider_request(host, &client, "codebot/agent/close", json!({ "agentId": agent_id })).await {
        tracing::warn!(error = %error, "The Claude chats of a deleted agent did not close.");
    }
}

/// `#removeAgentDataEffect(agent)`.
async fn remove_agent_data(host: &Arc<AgentHost>, agent: &Agent) -> Result<(), RemovalFailure> {
    let agent_id = crate::store::agent::id(agent).to_string();
    let thread_id = agent.get("threadId").and_then(Value::as_str).filter(|thread| !thread.is_empty()).map(str::to_string);
    crate::memory_review::cancel(host, &agent_id);
    let sessions = provider_sessions(host, thread_id.as_deref())?;
    let recorded: Vec<Value> = sessions
        .iter()
        .map(|session| {
            let client = host
                .providers()
                .current_client(text(session, "provider"))
                .map_or(Value::Null, |client| thread_calls::describe_client(host, &client));
            json!({ "externalThreadId": text(session, "externalSessionId"), "client": client })
        })
        .collect();
    thread_calls::release_agent_sessions(host, &agent_id, &Value::Array(recorded)).await?;
    close_claude_chats(host, &agent_id).await;
    let mut stage = "provider-files";
    let mut orchestrator_of: Vec<String> = Vec::new();
    let mut process_kept_for_work = false;
    let removed: Result<(), AgentError> = async {
        for session in &sessions {
            delete_session_files(host, session).await?;
        }
        stage = "messaging";
        orchestrator_of = delete_messaging(host, &agent_id).await?;
        stage = "tasks";
        delete_tasks(host, &agent_id).await?;
        stage = "mailbox";
        let context_threads = crate::channels::store::store(host).all_context_threads()?;
        host.mailbox().delete_agent_data(&agent_id, &context_threads, crate::mailbox::Io::Spawn).await?;
        stage = "channel-contexts";
        clear_channel_contexts(host, &agent_id).await?;
        stage = "api-keys";
        remove_api_keys(host, &agent_id).await?;
        crate::member_files::remove(host, &agent_id);
        match stop_agent_process(host, agent, &sessions).await {
            Ok(kept) => process_kept_for_work = kept,
            Err(error) => tracing::warn!(
                code = error_code(&error).unwrap_or("unknown"),
                "Could not stop a deleted agent's provider process."
            ),
        }
        stage = "agent-files-and-record";
        if let Err(error) = host.store()?.delete_agent(&agent_id).await {
            if error_code(&error) != Some("EBUSY") {
                return Err(error);
            }
            if release_folder_holders(host, agent, &sessions).await? {
                process_kept_for_work = true;
            }
            host.store()?.delete_agent(&agent_id).await?;
        }
        Ok(())
    }
    .await;
    if let Err(error) = removed {
        restore_orchestrator(host, &agent_id, &orchestrator_of);
        tracing::warn!(stage, code = error_code(&error).unwrap_or_default(), "Agent deletion failed.");
        if stage == "agent-files-and-record" && error_code(&error) == Some("EBUSY") {
            if process_kept_for_work {
                return Err(folder_failure("error.agent.deleteFolderInUse", FolderCause::InUse));
            }
            if cfg!(windows) {
                return Err(folder_failure("error.agent.deleteFolderLocked", FolderCause::Locked));
            }
        }
        return Err(AgentError::text("error.agent.deleteIncomplete").into());
    }
    super::close_browser_tabs(host, agent).await;
    crate::memory_review::cancel(host, &agent_id);
    clear_agent_browser_session(host, &agent_id).await;
    let external_ids: Vec<String> = sessions.iter().map(|session| text(session, "externalSessionId").to_string()).collect();
    host.conversation().with(host, |runtime| runtime.forget_agent(&agent_id)).map_err(AgentError::new)?;
    host.turns().forget_agent(host, &agent_id);
    crate::engine_routes::drain::forget_agent(host, &agent_id);
    crate::goals::clear_goal(host, &agent_id);
    if thread_id.is_some() {
        host.conversation()
            .with(host, |runtime| {
                for external in &external_ids {
                    runtime.registry.unbind_thread(external);
                    runtime.registry.unload_thread(external);
                }
            })
            .map_err(AgentError::new)?;
    }
    if thread_id.is_some() {
        for external in &external_ids {
            host.compaction().forget_thread(external);
        }
    }
    host.compaction().forget_agent(&agent_id);
    Ok(())
}

/// `AGENT_ID_PATTERN` of `agent-api-keys.ts`.
fn api_key_agent_id(agent_id: &str) -> bool {
    static PATTERN: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
        regex::Regex::new(r"^[A-Za-z0-9][A-Za-z0-9_-]{0,127}$").expect("the agent id pattern")
    });
    PATTERN.is_match(agent_id)
}

/// `AgentApiKeys.removeAgent(agentId)`: `rm(path, { recursive: true, force: true })` of the agent's key folder
/// `<userData>/agent-api-keys/<id>` and its vault key folder `agent-api-keys/.vault/<id>`. An id that
/// `#agentFolder` refuses fails (`AgentApiKeyFailed`), before anything is removed.
async fn remove_api_keys(host: &AgentHost, agent_id: &str) -> AgentResult<()> {
    if !api_key_agent_id(agent_id) {
        return Err(AgentError::text("error.backend.apiKeySaveFailed"));
    }
    let root = host.user_data().join("agent-api-keys");
    for path in [root.join(agent_id), root.join(".vault").join(agent_id)] {
        crate::store::fsx::rm(&path, true, 0, 0)?;
    }
    Ok(())
}

/// `agentBrowserSessionKey(agentId)` (`browser-state.ts`): the first 32 hex digits of the SHA-256 of the id.
pub fn agent_browser_session_key(agent_id: &str) -> String {
    use sha2::{Digest, Sha256};
    Sha256::digest(agent_id.as_bytes()).iter().take(16).map(|byte| format!("{byte:02x}")).collect()
}

/// `browser.clearAgentSession(agentId)`: the data of the agent's own browser profile, and Electron's partition of it
/// (`<userData>/Partitions/codebot-browser-agent-<key>`; the app opens the Electron data folder in place). A failure is
/// only logged, as in TS (`Effect.result`).
async fn clear_agent_browser_session(host: &AgentHost, agent_id: &str) {
    if let Err(error) = host.services().browser().clear_agent_session(agent_id).await {
        tracing::warn!(error = %error.message, "Could not clear a deleted agent's browser session.");
    }
    let partition = format!("codebot-browser-agent-{}", agent_browser_session_key(agent_id));
    let folder = host.user_data().join("Partitions").join(partition);
    if let Err(error) = crate::store::fsx::rm(&folder, true, 0, 0) {
        tracing::warn!(
            code = error_code(&error).unwrap_or("unknown"),
            "Could not clear a deleted agent's browser session."
        );
    }
}

/// `providerForAgent(agent)` (as `providers::runtime::provider_for_agent`, for a stored record).
fn provider_for_agent(agent: &Agent) -> String {
    agent.get("provider").and_then(Value::as_str).unwrap_or("codex").to_string()
}

/// `#folderProviders(agentId)`: the agent's provider, then the providers of its chat's sessions (in that order, once
/// each).
fn folder_providers(agent: &Agent, sessions: &[Value]) -> Vec<String> {
    let mut providers = vec![provider_for_agent(agent)];
    for session in sessions {
        let provider = text(session, "provider");
        if !provider.is_empty() && !providers.iter().any(|known| known == provider) {
            providers.push(provider.to_string());
        }
    }
    providers
}

/// `#sharedProcessesToRelease(agentId)`: the folder providers that no agent reads session settings from
/// (`#providersReadingSessionSettings`: the providers of the agents whose drain `holdsSessionSettings`).
fn shared_processes_to_release(host: &Arc<AgentHost>, agent: &Agent, sessions: &[Value]) -> AgentResult<Vec<String>> {
    let mut reading = Vec::new();
    for candidate in host.store()?.list() {
        if crate::engine_routes::drain::holds_session_settings(host, crate::store::agent::id(&candidate))? {
            reading.push(provider_for_agent(&candidate));
        }
    }
    Ok(folder_providers(agent, sessions).into_iter().filter(|provider| !reading.contains(provider)).collect())
}

/// `#folderHeld(agentId)`: a provider process that runs now can still hold the agent's folder.
fn folder_held(host: &Arc<AgentHost>, agent: &Agent) -> AgentResult<bool> {
    if !host.providers().is_ready() {
        return Ok(true);
    }
    let sessions = provider_sessions(host, agent.get("threadId").and_then(Value::as_str))?;
    let released = shared_processes_to_release(host, agent, &sessions)?;
    Ok(folder_providers(agent, &sessions)
        .iter()
        .any(|provider| provider != "codex" && (!released.contains(provider) || host.providers().keeps_shared_process(provider))))
}

/// `#deleteReleasedFolders()`: the deletes that waited for a folder in use, once no process holds the folder.
pub async fn delete_released_folders(host: &Arc<AgentHost>) {
    if host.is_stopping() {
        return;
    }
    for agent_id in host.lifecycle().held_folders() {
        let Some(agent) = host.store().ok().and_then(|store| store.get(&agent_id)) else {
            host.lifecycle().set_held_folder(&agent_id, false);
            continue;
        };
        if folder_held(host, &agent).unwrap_or(true) {
            continue;
        }
        if let Err(error) = delete_with_places(host, &agent_id).await {
            host.emit_error("agent_delete_failed", &crate::host::ReportedError::error(error.message, None), Some(&agent_id), None, None);
        }
    }
}

/// The `stopAgentProcess` hook: `providers.stopAgentProcess(agentId)`, then, on Windows only, the shared OpenCode
/// process is released when the agent used it. True when a process stays for other work.
async fn stop_agent_process(host: &Arc<AgentHost>, agent: &Agent, sessions: &[Value]) -> AgentResult<bool> {
    host.providers().stop_agent_process(crate::store::agent::id(agent)).await?;
    if !cfg!(windows) {
        return Ok(false);
    }
    let providers = shared_processes_to_release(host, agent, sessions)?;
    if !providers.iter().any(|provider| provider == "opencode") {
        return Ok(false);
    }
    Ok(host.providers().release_shared_process("opencode").await)
}

/// The `releaseFolderHolders` hook, after an `EBUSY` of the folder delete: false off Windows. On Windows each folder
/// provider but OpenCode and Codex gives up the agent's folder (`releaseFolderProcesses`), or, when it cannot tell
/// (`None`), its shared process. True when a process stays for other work.
async fn release_folder_holders(host: &Arc<AgentHost>, agent: &Agent, sessions: &[Value]) -> AgentResult<bool> {
    if !cfg!(windows) {
        return Ok(false);
    }
    let providers = shared_processes_to_release(host, agent, sessions)?;
    let folder = host
        .store()?
        .get(crate::store::agent::id(agent))
        .and_then(|current| current.get("workspacePath").and_then(Value::as_str).map(str::to_string));
    let mut kept = false;
    for provider in providers.iter().filter(|provider| *provider != "opencode" && *provider != "codex") {
        let folder_kept = match &folder {
            Some(folder) => host.providers().release_folder_processes(provider, folder).await?,
            None => None,
        };
        let kept_here = match folder_kept {
            Some(kept_here) => kept_here,
            None => host.providers().release_shared_process(provider).await,
        };
        if kept_here {
            kept = true;
        }
    }
    Ok(kept)
}

/// The `deleteTasks` hook: the detached prompts of the agent expire, each task thread is forgotten
/// (`#forgetExecutionThread`), then the tasks go.
async fn delete_tasks(host: &Arc<AgentHost>, agent_id: &str) -> AgentResult<()> {
    crate::attention::step(host, |registry, ports| registry.expire_detached(ports, Some(agent_id), None))?;
    for thread_id in crate::threads::tasks::thread_ids_for_agent(host, agent_id)? {
        forget_execution_thread(host, &thread_id).await?;
    }
    crate::threads::tasks::delete_for_agent(host, agent_id)
}

/// `#forgetExecutionThread(threadId)`: the provider sessions of the thread are released and their files deleted, the
/// conversation forgets them and the thread, the compaction ends them, and the file history forgets the thread
/// (step details: RT-WIRE3, a seam).
pub async fn forget_execution_thread(host: &Arc<AgentHost>, thread_id: &str) -> AgentResult<()> {
    let sessions = provider_sessions(host, Some(thread_id))?;
    for session in &sessions {
        thread_calls::release_deleted_session(host, text(session, "externalSessionId")).await?;
    }
    for session in &sessions {
        delete_session_files(host, session).await?;
    }
    for session in &sessions {
        let external = text(session, "externalSessionId").to_string();
        host.conversation()
            .with(host, |runtime| {
                runtime.registry.unbind_thread(&external);
                runtime.registry.unload_thread(&external);
            })
            .map_err(AgentError::new)?;
        host.compaction().end_thread(&external);
    }
    host.conversation().with(host, |runtime| runtime.forget_execution_thread(thread_id)).map_err(AgentError::new)?;
    host.file_history().forget_thread(thread_id);
    host.step_details().delete_thread(thread_id);
    Ok(())
}

/// `agent:delete` (`deleteAgent` of agent-handlers.ts): the agent goes, then its place in the sidebar and in the
/// library folders.
pub async fn delete_with_places(host: &Arc<AgentHost>, agent_id: &str) -> AgentResult<Value> {
    delete_agent(host, agent_id).await?;
    crate::admin::remove_agent_from_layout(host, agent_id)?;
    if let Some(places) = host.lifecycle().places() {
        places.remove_library_folders(agent_id);
    }
    Ok(Value::Null)
}
