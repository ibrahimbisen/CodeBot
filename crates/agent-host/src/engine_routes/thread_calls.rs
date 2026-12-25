//! The calls of `AgentService` to `#threads` (the TypeScript `ThreadLifecycle` of
//! `src/backend/agent/thread-lifecycle.ts`) over the Rust thread lifecycle (`runtime:threads.*`).
//!
//! Never call these from an answer of the `threads` port scope: an operation of the thread lifecycle keeps its section
//! (the handoff files, the archive, a session) while it waits for the answer, so a request from there can wait for ever.
//!
//! Owner: AGENT-ENGINES.
use super::{reply_result, start_engines};
use crate::error::{AgentError, AgentResult};
use crate::host::AgentHost;
use crate::ports::SharedClient;
use codebot_runtime::agent_client::{Capabilities, ClientMembers};
use codebot_runtime::thread_lifecycle::ThreadLifecycle;
use serde_json::{Value, json};
use std::sync::Arc;

/// One `runtime:threads.<method>` request.
pub async fn request(host: &Arc<AgentHost>, method: &str, params: Value) -> AgentResult<Value> {
    start_engines(host).await?;
    let reply = host
        .engine_call(&format!("runtime:threads.{method}"), params)
        .await
        .map_err(|error| AgentError::new(error.message))?;
    reply_result(host, "threads", method, &reply)
}

/// `#threads.mainRunsBackgroundWork(agent)`: the agent's main provider session still runs background work (a Claude
/// session with background tasks).
pub async fn main_runs_background_work(host: &Arc<AgentHost>, agent: &Value) -> AgentResult<bool> {
    let result = request(host, "mainRunsBackgroundWork", json!({ "agent": agent })).await?;
    Ok(result.as_bool().unwrap_or(false))
}

// ---------- the calls of `AgentService` to `#threads` (each one `runtime:threads.<method>` request) ----------

fn unit(result: AgentResult<Value>) -> AgentResult<()> {
    result.map(drop)
}

/// `#threads.refreshAllAgentRuntimes(timing)` (`"now"` or `"after-background-work"`).
pub async fn refresh_all_agent_runtimes(host: &Arc<AgentHost>, timing: &str) -> AgentResult<()> {
    unit(request(host, "refreshAllAgentRuntimes", json!({ "timing": timing })).await)
}

/// `#threads.refreshAgentRuntime(agentId)`.
pub async fn refresh_agent_runtime(host: &Arc<AgentHost>, agent_id: &str) -> AgentResult<()> {
    unit(request(host, "refreshAgentRuntime", json!({ "agentId": agent_id })).await)
}

/// `#threads.rotateProviderSession(agentId, client, threadId)`: the new external thread id, `None` when it did not
/// rotate.
pub async fn rotate_provider_session(
    host: &Arc<AgentHost>,
    agent_id: &str,
    client: &SharedClient,
    thread_id: &str,
) -> AgentResult<Option<String>> {
    let client = describe_client(host, client);
    let rotated =
        request(host, "rotateProviderSession", json!({ "agentId": agent_id, "client": client, "externalThreadId": thread_id }))
            .await?;
    Ok(rotated.as_str().map(str::to_string))
}

/// `#threads.loadSessionForCompaction(agentId, client, threadId)`.
pub async fn load_session_for_compaction(
    host: &Arc<AgentHost>,
    agent_id: &str,
    client: &SharedClient,
    thread_id: &str,
) -> AgentResult<bool> {
    let client = describe_client(host, client);
    let loaded = request(
        host,
        "loadSessionForCompaction",
        json!({ "agentId": agent_id, "client": client, "externalThreadId": thread_id }),
    )
    .await?;
    Ok(loaded.as_bool().unwrap_or(false))
}

/// `#threads.releaseIdleSession(threadId, client, held)` (`held` is the port `caller.held`).
pub async fn release_idle_session(
    host: &Arc<AgentHost>,
    thread_id: &str,
    client: &SharedClient,
) -> AgentResult<crate::idle_sessions::IdleRelease> {
    use crate::idle_sessions::IdleRelease;
    let client = describe_client(host, client);
    let release = request(host, "releaseIdleSession", json!({ "externalThreadId": thread_id, "client": client })).await?;
    Ok(match release.as_str() {
        Some("released") => IdleRelease::Released,
        Some("gone") => IdleRelease::Gone,
        _ => IdleRelease::Held,
    })
}

/// `#threads.dropRefusedProviderSession(agentId, externalThreadId)`.
pub async fn drop_refused_provider_session(host: &Arc<AgentHost>, agent_id: &str, thread_id: &str) -> AgentResult<()> {
    unit(request(host, "dropRefusedProviderSession", json!({ "agentId": agent_id, "externalThreadId": thread_id })).await)
}

/// `#threads.closeRoutineThread(externalThreadId, archive)`, whose first step this does at once: the next turn of the chat
/// starts without the closed session, and the end of a turn without a routine session asks nothing of the engine. The
/// future closes the session at the provider.
pub fn close_routine_thread(
    host: &Arc<AgentHost>,
    thread_id: &str,
    archive: bool,
) -> AgentResult<Option<impl Future<Output = AgentResult<Value>> + use<>>> {
    let forgotten = host.conversation().with(host, |runtime| {
        let routine = runtime.registry.is_routine_session(thread_id);
        if routine {
            runtime.registry.forget_routine_session(thread_id);
        }
        routine
    });
    let (host, params) = (Arc::clone(host), json!({ "externalThreadId": thread_id, "archive": archive, "forgotten": true }));
    Ok(forgotten.map_err(AgentError::new)?.then(|| async move { request(&host, "closeRoutineThread", params).await }))
}

/// `#threads.addRoutineDigest(agent, routineName, answer, routineThreadId)`.
pub async fn add_routine_digest(
    host: &Arc<AgentHost>,
    agent: &Value,
    routine_name: &str,
    answer: &str,
    routine_thread_id: Option<&str>,
) -> AgentResult<()> {
    let params = json!({ "agent": agent, "routineName": routine_name, "answer": answer, "routineThreadId": routine_thread_id });
    unit(request(host, "addRoutineDigest", params).await)
}

/// `#threads.capturedWorkSteps(session)`: the work steps of a provider session (`{turnId: text}`).
pub async fn captured_work_steps(host: &Arc<AgentHost>, session: &Value) -> AgentResult<Value> {
    request(host, "capturedWorkSteps", json!({ "session": session })).await
}

/// `#threads.readWorkSteps(session)`.
pub async fn read_work_steps(host: &Arc<AgentHost>, session: &Value) -> AgentResult<Value> {
    request(host, "readWorkSteps", json!({ "session": session })).await
}

/// `#threads.saveWorkSteps(session, captured)`.
pub async fn save_work_steps(host: &Arc<AgentHost>, session: &Value, captured: &Value) -> AgentResult<()> {
    unit(request(host, "saveWorkSteps", json!({ "session": session, "captured": captured })).await)
}

/// `#threads.mainContextBusy(agent)`.
pub async fn main_context_busy(host: &Arc<AgentHost>, agent: &Value) -> AgentResult<bool> {
    Ok(request(host, "mainContextBusy", json!({ "agent": agent })).await?.as_bool().unwrap_or(false))
}

/// `#threads.providerContextBusy(agent)`.
pub async fn provider_context_busy(host: &Arc<AgentHost>, agent: &Value) -> AgentResult<bool> {
    Ok(request(host, "providerContextBusy", json!({ "agent": agent })).await?.as_bool().unwrap_or(false))
}

/// `#threads.endThreadContext(threadId)`.
pub async fn end_thread_context(host: &Arc<AgentHost>, thread_id: &str) -> AgentResult<()> {
    unit(request(host, "endThreadContext", json!({ "threadId": thread_id })).await)
}

pub async fn leave_thread_context(host: &Arc<AgentHost>, thread_id: &str) -> AgentResult<i64> {
    Ok(request(host, "leaveThreadContext", json!({ "threadId": thread_id })).await?.as_i64().unwrap_or(0))
}

pub async fn set_pending_rewind(host: &Arc<AgentHost>, thread_id: &str, rewind: &Value) -> AgentResult<()> {
    unit(request(host, "setPendingRewind", json!({ "threadId": thread_id, "rewind": rewind })).await)
}

pub async fn add_background_result(host: &Arc<AgentHost>, agent: &Value, thread_id: &str, text: &str) -> AgentResult<()> {
    unit(request(host, "addBackgroundResult", json!({ "agent": agent, "threadId": thread_id, "text": text })).await)
}

/// `#threads.releaseDeletedSession(externalThreadId)`.
pub async fn release_deleted_session(host: &Arc<AgentHost>, thread_id: &str) -> AgentResult<()> {
    unit(request(host, "releaseDeletedSession", json!({ "externalThreadId": thread_id })).await)
}

/// `#threads.releaseAgentSessions(agentId, recorded)`.
pub async fn release_agent_sessions(host: &Arc<AgentHost>, agent_id: &str, recorded: &Value) -> AgentResult<()> {
    unit(request(host, "releaseAgentSessions", json!({ "agentId": agent_id, "recorded": recorded })).await)
}

/// `#threads.retireProviderSession(agent, externalThreadId)`.
pub async fn retire_provider_session(host: &Arc<AgentHost>, agent: &Value, thread_id: &str) -> AgentResult<()> {
    unit(request(host, "retireProviderSession", json!({ "agent": agent, "externalThreadId": thread_id })).await)
}

/// `#threads.deleteProviderSessionFiles(sessionId, databaseSessionId)`.
pub async fn delete_provider_session_files(
    host: &Arc<AgentHost>,
    session_id: &str,
    database_session_id: Option<&str>,
) -> AgentResult<()> {
    let params = json!({ "sessionId": session_id, "databaseSessionId": database_session_id });
    unit(request(host, "deleteProviderSessionFiles", params).await)
}

/// `#threads.reconcileProviderSessionFiles()` (at the start of the service).
pub async fn reconcile_provider_session_files(host: &Arc<AgentHost>) -> AgentResult<()> {
    unit(request(host, "reconcileProviderSessionFiles", json!({})).await)
}

/// `#threads.runtimeRefreshPending(agentId)`.
pub async fn runtime_refresh_pending(host: &Arc<AgentHost>, agent_id: &str) -> AgentResult<bool> {
    Ok(request(host, "runtimeRefreshPending", json!({ "agentId": agent_id })).await?.as_bool().unwrap_or(false))
}

/// `#threads.dispose()` (at the stop of the service).
pub async fn dispose(host: &Arc<AgentHost>) -> AgentResult<()> {
    unit(request(host, "dispose", json!({})).await)
}

/// `#threads.ensureThread(agent, client, executionThreadId?)`: the external thread id of the agent's (or the
/// execution thread's) provider session, started or resumed when it has none.
pub async fn ensure_thread(
    host: &Arc<AgentHost>,
    agent: &Value,
    client: &SharedClient,
    execution_thread_id: Option<&str>,
) -> AgentResult<String> {
    let client = describe_client(host, client);
    let params = json!({ "agent": agent, "client": client, "executionThreadId": execution_thread_id });
    let thread = request(host, "ensureThread", params).await?;
    Ok(thread.as_str().unwrap_or_default().to_string())
}

/// `#threads.applyPendingRuntimeRefresh(agent)`: a runtime refresh that waited for the agent is done now.
pub async fn apply_pending_runtime_refresh(host: &Arc<AgentHost>, agent: &Value) -> AgentResult<()> {
    unit(request(host, "applyPendingRuntimeRefresh", json!({ "agent": agent })).await)
}

/// `#threads.threadParams(agent, client, externalThreadId)`: the parameters of `thread/resume` (`cwd`, model, ...).
pub async fn thread_params(host: &Arc<AgentHost>, agent: &Value, client: &SharedClient, thread_id: &str) -> AgentResult<Value> {
    let client = describe_client(host, client);
    request(host, "threadParams", json!({ "agent": agent, "client": client, "externalThreadId": thread_id })).await
}

/// The capabilities and the optional members of a client, without its lock: from the provider runtime, else (a client
/// that the runtime did not make) only when its lock is free.
fn client_parts(host: &AgentHost, client: &SharedClient) -> Option<(Capabilities, ClientMembers)> {
    host.providers().describe_client(client).or_else(|| {
        let guard = client.try_lock().ok()?;
        Some((guard.capabilities().clone(), guard.members()))
    })
}

/// The names of the optional members that the thread lifecycle tests (`Client.methods` of the runtime).
fn method_names(members: &ClientMembers) -> Vec<&'static str> {
    [
        (members.release_thread, "releaseThread"),
        (members.name_thread, "nameThread"),
        (members.holds_background_work, "holdsBackgroundWork"),
        (members.mcp_tools_fixed_at_start, "mcpToolsFixedAtStart"),
        (members.archive_thread, "archiveThread"),
        (members.newest_turn_id, "newestTurnId"),
        (members.catalog_as_mcp_tools, "catalogAsMcpTools"),
        (members.session_mcp_server_name, "sessionMcpServerName"),
        (members.read_history, "readHistory"),
    ]
    .into_iter()
    .filter_map(|(has, name)| has.then_some(name))
    .collect()
}

/// The describer of the port host ([`crate::ports::AgentPorts::set_client_describer`]): `turnContext` and `methods`.
fn client_keys(host: &AgentHost, client: &SharedClient) -> Option<Value> {
    let (capabilities, members) = client_parts(host, client)?;
    Some(json!({ "turnContext": capabilities.turn_context, "methods": method_names(&members) }))
}

/// A client as the thread lifecycle reads it (`Client::from_json` of the runtime): `{"$client": id, provider,
/// readsHistory, turnContext, methods}`.
pub fn describe_client(host: &AgentHost, client: &SharedClient) -> Value {
    let (provider, reads_history) = client_parts(host, client)
        .map(|(capabilities, members)| (capabilities.provider, members.read_history))
        .unwrap_or_default();
    host.ports().encode_client(client, &provider, reads_history)
}

/// `#threads.rotatesSession(agentId, externalThreadId)`, at once: the session is the active session of the agent's own
/// thread or of a channel thread. It reads only the ports (no state of the thread lifecycle), so it runs here with the
/// `threads` scope answered on the agent thread, without the engine lock that a running thread request holds.
pub fn rotates_session(host: &Arc<AgentHost>, agent_id: &str, thread_id: &str) -> AgentResult<bool> {
    let (agent, thread) = (agent_id.to_string(), thread_id.to_string());
    host.run_blocking(move |host| {
        let mut ports = super::InlinePorts { host: &host, scope: "threads" };
        ThreadLifecycle::default()
            .rotates_session(&mut ports, &agent, &thread)
            .map_err(|error| AgentError::new(super::drain::turn_error_text(error)))
    })?
}

/// Registers `clients.describe` of the `threads` scope and gives the compaction runner its thread lifecycle hooks.
pub(super) fn install(host: &Arc<AgentHost>) {
    let weak = Arc::downgrade(host);
    let describer_host = weak.clone();
    host.ports().set_client_describer(Arc::new(move |client: &SharedClient| -> Option<Value> {
        let host: Arc<AgentHost> = describer_host.upgrade()?;
        client_keys(host.as_ref(), client)
    }));
    host.ports().answer("threads", "clients.describe", super::port_now(&weak, |host, request| {
        let id = request.arg(0).as_str().unwrap_or_default();
        let client = host.ports().client_of_id(id).ok_or_else(|| format!("The client {id} is gone."))?;
        Ok(describe_client(host, &client))
    }));
    host.compaction().set_sessions(crate::compaction::SessionHooks {
        load: Arc::new(|host, agent_id, client, thread_id| {
            Box::pin(async move {
                load_session_for_compaction(&host, &agent_id, &client, &thread_id).await.map_err(|error| error.message)
            })
        }),
        rotate: Arc::new(|host, agent_id, client, thread_id| {
            Box::pin(async move {
                rotate_provider_session(&host, &agent_id, &client, &thread_id).await.map_err(|error| error.message)
            })
        }),
        rotates: Arc::new(|host, agent_id, thread_id| match rotates_session(host, agent_id, thread_id) {
            Ok(rotates) => rotates,
            Err(error) => {
                tracing::warn!(agent_id, thread_id, error = %error.message, "The session rotation check failed.");
                false
            }
        }),
    });
}
