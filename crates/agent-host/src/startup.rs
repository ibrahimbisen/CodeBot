//! `AgentService.initialize` and `AgentService.stop` (`src/backend/agent-service.ts`) of the host: the start of the
//! app's agent service (the agent store, the mailbox, the provider session files, the recovery of the turns of the last
//! run, the providers, the queues) and its stop, in the TypeScript order.
//!
//! The app starts the host once ([`start`], `AgentInitializationGate.start` of `application-services.ts`; the core
//! asks for it at the first renderer call of an agent channel); a failed start is tried again at the next [`start`].
//! `agent:send-message` waits for a running start with [`ready`].
//!
//! Steps of other parts that the host does not have yet are not run (a comment at their place names the owner): the
//! channel links and the MCP catalog rows (AGENT-TASKS, AGENT-ATTN), the routines (REV-BD) and the live voice (REV-BD,
//! VOICE-B).
//!
//! Owner: RT-WIRE3.
use crate::error::{AgentError, AgentResult};
use crate::host::AgentHost;
use crate::mailbox::Io;
use serde_json::json;
use std::path::Path;
use std::sync::Arc;

/// `path` is the home folder of the account that runs the app (the passwd entry, not `HOME`). A development run whose
/// `HOME` is this folder would write the user's own `~/CodeBot`; the core keeps its agent folder in the data folder
/// instead. Not known on Windows (false).
pub fn is_account_home(path: &Path) -> bool {
    #[cfg(unix)]
    {
        use nix::unistd::{Uid, User};
        let account = User::from_uid(Uid::effective()).ok().flatten().map(|user| user.dir);
        let same = |a: &Path, b: &Path| a == b || a.canonicalize().ok().is_some_and(|a| b.canonicalize().ok() == Some(a));
        account.is_some_and(|account| same(path, &account))
    }
    #[cfg(not(unix))]
    {
        let _ = path;
        false
    }
}

/// `PLAN_CONTINUATION_LIMIT`.
const PLAN_CONTINUATION_LIMIT: u32 = 5;

const LONGEST_WAIT_FOR_PROJECTS: std::time::Duration = std::time::Duration::from_secs(5);

/// `new AgentLifecycleFailed({ operation, cause })`: the cause is what the app shows (`runCauseEffect`); the
/// operation goes to the log.
fn failed(operation: &'static str) -> impl FnOnce(AgentError) -> AgentError {
    move |cause| {
        tracing::error!(operation, error = %cause.message, "The agent service could not start.");
        cause
    }
}

/// Starts the service once (`agentInitialization.start()`): a caller while it runs waits for the same start; after a
/// failure the next call tries again.
pub async fn start(host: &Arc<AgentHost>) -> AgentResult<()> {
    let mut started = host.initialization().lock().await;
    if *started {
        return Ok(());
    }
    initialize(host).await?;
    *started = true;
    Ok(())
}

/// Waits until a running start ends (whatever its outcome); starts nothing. `agent:send-message` waits so that its
/// message goes to a mailbox that has read its state. Never call it from a step of [`initialize`].
pub async fn ready(host: &Arc<AgentHost>) {
    drop(host.initialization().lock().await);
}

/// `AgentService.initialize(options)`. Runs on the agent thread.
pub async fn initialize(host: &Arc<AgentHost>) -> AgentResult<()> {
    host.set_stopping(false);
    crate::tools::api_keys::hide_saved_keys(host);
    let store = host.store().map_err(failed("initialize agent store"))?;
    // `routines.reconcileDelivery` and `routines.stateChanged` for the mailbox sync.
    crate::routines::install(host);
    host.mailbox().initialize(Io::Spawn).await.map_err(failed("initialize mailbox"))?;
    crate::messaging_threads::use_lane(host).map_err(failed("restore channel links"))?;
    if let Err(error) = crate::service_parts::mcp::gateway(host).migrate_catalog_rows() {
        tracing::warn!(error = %error.message, "The installed MCP servers of the catalog could not be updated.");
    }
    if let Err(error) = crate::channels::returns::restore(host) {
        tracing::error!(error = %error.message, "The results of channel requests could not be read at the start.");
    }
    if let Err(error) = crate::engine_routes::thread_calls::reconcile_provider_session_files(host).await {
        tracing::warn!(error = %error.message, "The files of provider sessions that are gone could not be removed.");
    }
    // `rust.plan.init(PLAN_CONTINUATION_LIMIT)`.
    host.engine_call("runtime:planContinuation.init", json!({ "limit": PLAN_CONTINUATION_LIMIT }))
        .await
        .map_err(|error| failed("initialize plan continuation")(AgentError::new(error.message)))?;
    // `recover agent state`: `#boot.recoverPersistedTurns()`; the routines' `pauseForAgentsHiddenBeforeWork` and
    // `skipMissed` are REV-BD's.
    let handoffs = crate::usage_handoff::end_after_restart(host);
    crate::restart_resume::before_recovery(host);
    crate::engine_routes::boot::recover_persisted_turns(host).await.map_err(failed("recover agent state"))?;
    crate::usage_handoff::tell_after_restart(host, handoffs);
    if let Err(error) = crate::cut_turns::tell(host) {
        tracing::error!(error = %error.message, "The chats could not say which turns ended with the app.");
    }
    if let Err(error) = crate::rewind::recover(host).await {
        tracing::error!(error = %error.message, "The open chat rewinds could not be read at the start.");
    }
    if let Err(error) = crate::channels::recover::recover(host) {
        tracing::error!(error = %error.message, "The open channel work could not be settled at the start.");
    }
    if let Err(error) = crate::goals::recover(host) {
        tracing::error!(error = %error.message, "The goals could not be settled at the start.");
    }
    // `pauseForAgentsHiddenBeforeWork()` and `skipMissed(now, held)`: a failure is logged, the start goes on.
    if let Err(error) = crate::routines::recover(host) {
        tracing::error!(error = %error.message, "The overdue routines could not be settled at the start.");
    }
    crate::engine_routes::workspace::wait_for_projects(host, LONGEST_WAIT_FOR_PROJECTS).await;
    host.providers().start().await.map_err(|error| failed("start providers")(AgentError::from(error)))?;
    // `managedSkills.syncAll(store.list())` and the other 2 built-in skills: installs the missing ones for the agents that
    // exist; a skill file that has no ownership marker is kept. A failure is logged inside, the start goes on.
    let agents = store.list();
    if let Err(error) = tokio::task::spawn_blocking(move || {
        for agent in &agents {
            crate::lifecycle::create::prepare_agent_workspace(agent);
        }
    })
    .await
    {
        tracing::warn!(%error, "The built-in skills could not be synced for the existing agents.");
    }
    if let Some(places) = host.lifecycle().places() {
        let agents = store.list().iter().map(|agent| crate::store::agent::id(agent).to_owned()).collect();
        let stored = host.mailbox().with(|mailbox| mailbox.list_stored_files());
        let files = stored.iter().filter_map(|file| file["attachment"]["id"].as_str().map(str::to_owned)).collect();
        places.settle_library_folders(&agents, &files);
    }
    // `publish queues`.
    for agent in store.list() {
        crate::mailbox::sync::emit_queue(host, crate::store::agent::id(&agent));
    }
    // `#tasks.releaseAfterLostWork(taskId)` of every open task. An error stays with its task.
    for agent in store.list() {
        for task_id in crate::threads::tasks::open_task_ids(host, crate::store::agent::id(&agent))? {
            if let Err(error) = crate::threads::tasks::release_after_lost_work(host, &task_id).await {
                tracing::error!(task_id, error = %error.message, "A task could not be settled at the start.");
            }
        }
    }
    // `routines.resumePendingRuns()`: runs that had no delivery when the app stopped.
    if let Err(error) = crate::routines::resume_pending_runs(host).await {
        tracing::warn!(error = %error.message, "The pending routine runs could not be resumed.");
    }
    // `channelRoutines.resumePendingRuns()` and the `arm routines` step: `reconcileAll()`, then the timer.
    if let Err(error) = crate::channel_routines::resume_pending_runs(host).await {
        tracing::warn!(error = %error.message, "The pending channel routine runs could not be resumed.");
    }
    crate::channel_routines::reconcile_all(host);
    crate::channels::returns::send_late(host);
    // `routineFlowRuntime.sweep()`: the answers of the runs that ended when the app stopped.
    host.spawn(crate::routine_flows::sweep);
    if let Some(timer) = host.routine_timer() {
        timer.arm();
    }
    // `#memoryHold.start()`.
    crate::engine_routes::gates::retry_waiting_chats(host);
    // Project sharing: queued messages of a member who has no access any more go (the start-up sweep).
    crate::access_end::schedule(host);
    crate::local_scripts::sync(host).await;
    Ok(())
}

/// `AgentService.stop()`: what the host has of it, in the TypeScript order.
pub async fn stop(host: &Arc<AgentHost>) {
    host.set_stopping(true);
    crate::local_scripts::sync(host).await;
    // RT-WIRE3-B: `this.#liveVoice.dispose()`.
    if let Some(live_voice) = crate::live_voice::service(host) {
        live_voice.dispose().await;
    }
    host.compaction().dispose();
    host.deltas().dispose(host);
    host.idle_sessions().dispose();
    let clients = host.providers().dispose();
    // The media of the running turns stop as interrupted (`#images.interrupt` of each active snapshot).
    let active = host.conversation().with(host, |runtime| runtime.active_snapshots()).unwrap_or_default();
    if let Ok(store) = host.store() {
        for (agent_id, snapshot) in active {
            let (Some(turn_id), Some(thread_id)) = (
                codebot_runtime::snapshot_cache::active_turn_id(&snapshot),
                snapshot.get("threadId").and_then(serde_json::Value::as_str),
            ) else {
                continue;
            };
            let Some(agent) = store.get(&agent_id) else { continue };
            if let Ok(Some(session)) = crate::delivery::running_session(host, &agent, Some(thread_id)) {
                host.images().interrupt(host, &agent_id, &session, turn_id);
            }
        }
    }
    host.turns().dispose(host).await;
    host.usage_limits().dispose();
    crate::mailbox::queue_controls::dispose(host);
    futures_util::future::join_all(clients.iter().map(|client| client.client.stop())).await;
    crate::service_parts::mcp::close_gateway(host);
    host.images().dispose().await;
    host.providers().mark_stopped();
}
