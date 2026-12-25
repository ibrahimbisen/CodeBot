//! `AgentService.clearAgentContext`, `deleteAgentHistory` and `compactAgentContext` (`src/backend/agent-service.ts`)
//! and their channels `agent:clear-context`, `agent:delete-history` and `agent:compact-context`.
//!
//! Owner: AGENT-STORE. The TypeScript checks run in one synchronous step; here the thread engine's `mainContextBusy`
//! is an engine call, so it is asked first and the synchronous checks run again right before the change. The memory
//! review (`chatCleared`) and the step details (`deleteThread`) are RT-WIRE3's and not in the host yet: seams.
use crate::engine_routes::{drain, thread_calls};
use crate::error::{AgentError, AgentResult};
use crate::host::AgentHost;
use crate::store::Agent;
use crate::texts::{Param, text, text_with};
use codebot_db::{conversation_queries, conversation_writer, thread_messages};
use serde_json::{Value, json};
use std::sync::Arc;

/// `CONTEXT_RESET_ITEM_TYPE`.
const CONTEXT_RESET_ITEM_TYPE: &str = "context-reset";

fn field<'a>(value: &'a Value, key: &str) -> Option<&'a str> {
    value.get(key).and_then(Value::as_str)
}

/// A JavaScript truthy string field (`snapshot.activeTurnId`).
fn truthy<'a>(value: &'a Value, key: &str) -> Option<&'a str> {
    field(value, key).filter(|text| !text.is_empty())
}

fn thread_of(agent: &Agent) -> Option<String> {
    agent.get("threadId").and_then(Value::as_str).filter(|thread| !thread.is_empty()).map(str::to_string)
}

/// `conversation.requireKnownAgent(agentId)`: the agent of `listAgents()`, else `error.agent.unknown`.
pub(super) fn require_known_agent(host: &AgentHost, agent_id: &str) -> AgentResult<Agent> {
    super::list_agents(host)?
        .into_iter()
        .find(|agent| crate::store::agent::id(agent) == agent_id)
        .ok_or_else(|| AgentError::new(text_with("error.agent.unknown", &[("id", Param::Text(agent_id))])))
}

/// `conversation.workingSnapshot(agentId)`.
fn working_snapshot(host: &Arc<AgentHost>, agent_id: &str) -> AgentResult<Option<Value>> {
    host.conversation().with(host, |runtime| runtime.working_snapshot(agent_id)).map_err(AgentError::new)
}

/// `workingSnapshot(agentId)?.activeTurnId ?? (agent.threadId ? database.readActiveTurnId(agentId, threadId) : null)`.
fn active_turn(host: &Arc<AgentHost>, agent_id: &str, agent: &Agent) -> AgentResult<Option<String>> {
    let working = working_snapshot(host, agent_id)?;
    if let Some(turn) = working.as_ref().and_then(|snapshot| field(snapshot, "activeTurnId")) {
        return Ok(Some(turn.to_string()));
    }
    let Some(thread) = thread_of(agent) else { return Ok(None) };
    host.store()?.database().with(|db| conversation_queries::read_active_turn_id(db.connection(), agent_id, Some(&thread)))
}

/// `mailbox.hasUnfinishedDeliveryOutsideTasks(agentId, tasks.oneTurnAtATime(agentId), exceptQueued, includeMessaging)`.
fn unfinished_outside_tasks(
    host: &Arc<AgentHost>,
    agent_id: &str,
    except_queued: &[String],
    include_messaging: bool,
) -> AgentResult<bool> {
    let include_channels = crate::threads::tasks::one_turn_at_a_time(host, agent_id)?;
    Ok(host.mailbox().with(|mailbox| {
        mailbox.has_unfinished_delivery_outside_tasks(agent_id, include_channels, except_queued, include_messaging)
    }))
}

/// `threads.mainContextBusy(agent)`.
async fn main_context_busy(host: &Arc<AgentHost>, agent: &Agent) -> AgentResult<bool> {
    thread_calls::main_context_busy(host, &Value::Object(agent.clone())).await
}

/// The checks of `clearAgentContext` and `compactAgentContext` without `mainContextBusy`: a running turn or an
/// unfinished delivery outside the tasks.
pub(crate) fn turn_or_delivery(host: &Arc<AgentHost>, agent_id: &str, except_queued: &[String]) -> AgentResult<(Agent, bool)> {
    let agent = require_known_agent(host, agent_id)?;
    let turn = active_turn(host, agent_id, &agent)?;
    let busy = turn.is_some_and(|turn| !turn.is_empty()) || unfinished_outside_tasks(host, agent_id, except_queued, true)?;
    Ok((agent, busy))
}

/// The checks of [`turn_or_delivery`] and `mainContextBusy`, each failure with `busy`. The synchronous checks run again
/// after the engine call, so nothing started while it was asked.
async fn assert_idle(host: &Arc<AgentHost>, agent_id: &str, except_queued: &[String], busy: &str) -> AgentResult<Agent> {
    let (agent, working) = turn_or_delivery(host, agent_id, except_queued)?;
    if working || main_context_busy(host, &agent).await? {
        return Err(AgentError::text(busy));
    }
    let (agent, working) = turn_or_delivery(host, agent_id, except_queued)?;
    if working {
        return Err(AgentError::text(busy));
    }
    Ok(agent)
}

/// `isContextResetMarker(message)`.
fn is_context_reset_marker(message: &Value) -> bool {
    field(message, "author") == Some("system")
        && field(message, "source") == Some("system")
        && field(message, "status") == Some("completed")
        && field(message, "itemType") == Some(CONTEXT_RESET_ITEM_TYPE)
}

/// A conversation write of the database as a [`Result`] of the runtime.
fn written<T>(result: AgentResult<Result<T, codebot_db::schema::DbError>>) -> Result<T, AgentError> {
    result?.map_err(crate::store::db_failure)
}

// ---------- clear context ----------

/// The busy text of `clearAgentContext`.
const CLEAR_BUSY: &str = "error.agent.waitBeforeClearContext";

/// `cause instanceof ContextResetBusyError`: the failure of [`clear_agent_context`] while the agent works (the drain's
/// context reset waits then).
pub fn is_context_reset_busy(error: &AgentError) -> bool {
    error.message == text(CLEAR_BUSY)
}

/// `clearAgentContext(agentId, queuedRuns = [])`: the plan continuation of the main chat ends; when the agent is idle,
/// a context reset marker ends the chat (unless the last message is one), then the thread engine ends the context.
pub async fn clear_agent_context(host: &Arc<AgentHost>, agent_id: &str, queued_runs: &[String]) -> AgentResult<()> {
    clear_main_context(host, agent_id, queued_runs).await.map(drop)
}

pub async fn clear_main_context(host: &Arc<AgentHost>, agent_id: &str, queued_runs: &[String]) -> AgentResult<Option<String>> {
    drain::end_plan_continuation(host, agent_id, None).await?;
    assert_idle(host, agent_id, queued_runs, CLEAR_BUSY).await?;
    let (thread_id, marker_id) = host
        .conversation()
        .with(host, |runtime| -> AgentResult<(String, Option<String>)> {
            let transaction = runtime.begin_transaction(agent_id, None).map_err(AgentError::new)?;
            let thread_id = transaction.thread_id.clone();
            let marker_id = append_context_reset(host, runtime, transaction, agent_id, ResetThread::Main)?;
            Ok((thread_id, marker_id))
        })
        .map_err(AgentError::new)??;
    crate::rewind::context_cleared(host, &thread_id)?;
    thread_calls::end_thread_context(host, &thread_id).await?;
    crate::memory_review::chat_cleared(host, agent_id);
    Ok(marker_id)
}

pub async fn clear_task_context(host: &Arc<AgentHost>, agent_id: &str, task_id: &str) -> AgentResult<Option<String>> {
    let agent = require_known_agent(host, agent_id)?;
    let task = crate::threads::tasks::require_open(host, agent_id, task_id)?;
    let provider = field(&Value::Object(agent.clone()), "provider").unwrap_or_default().to_string();
    let session = host
        .store()?
        .database()
        .with(|db| codebot_db::thread_misc::ProviderSessions::new(db).active(&task.thread_id, &provider))?;
    let external = session.as_ref().and_then(|session| field(session, "externalSessionId")).map(str::to_string);
    let busy = crate::threads::tasks::loaded_active_turn(host, &task.thread_id)?.is_some_and(|turn| !turn.is_empty())
        || crate::threads::tasks::turn_active(host, agent_id, &task.thread_id)?
        || crate::threads::deps::task_busy(host, agent_id, &task.task_id)?
        || external.as_ref().is_some_and(|thread| host.compaction().held_threads(agent_id).contains(thread));
    if busy {
        return Err(AgentError::text(CLEAR_BUSY));
    }
    let marker_id = host
        .conversation()
        .with(host, |runtime| -> AgentResult<Option<String>> {
            let transaction = runtime.begin_transaction(agent_id, Some(&task.thread_id)).map_err(AgentError::new)?;
            append_context_reset(host, runtime, transaction, agent_id, ResetThread::Task)
        })
        .map_err(AgentError::new)??;
    thread_calls::end_thread_context(host, &task.thread_id).await?;
    Ok(marker_id)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ResetThread {
    Main,
    Task,
}

fn append_context_reset(
    host: &Arc<AgentHost>,
    runtime: &mut codebot_runtime::conversation_runtime::ConversationRuntime<crate::conversation::HostConversationStore>,
    mut transaction: codebot_runtime::conversation_runtime::Transaction,
    agent_id: &str,
    thread: ResetThread,
) -> AgentResult<Option<String>> {
    let thread_id = transaction.thread_id.clone();
    let mut messages = transaction.snapshot.get("messages").and_then(Value::as_array).cloned().unwrap_or_default();
    let Some(last) = messages.last() else {
        runtime.end_transaction(transaction, true).map_err(AgentError::new)?;
        return Ok(None);
    };
    if is_context_reset_marker(last) {
        let id = field(last, "id").map(str::to_string);
        runtime.end_transaction(transaction, true).map_err(AgentError::new)?;
        return Ok(id);
    }
    let marker_id = format!("context-reset-{}", crate::files::random_uuid());
    let message = json!({
        "id": marker_id,
        "author": "system",
        "source": "system",
        "text": text("status.agent.contextCleared"),
        "createdAt": codebot_db::schema::now_iso(),
        "status": "completed",
        "itemType": CONTEXT_RESET_ITEM_TYPE,
    });
    messages.push(message.clone());
    transaction.snapshot["messages"] = Value::Array(codebot_runtime::conversation_order::sort_conversation_messages(&messages));
    let event_type = "thread.context-cleared";
    let active_turn = transaction.snapshot.get("activeTurnId").cloned().unwrap_or(Value::Null);
    let revision = match thread {
        ResetThread::Main => {
            let input = json!({
                "agentId": agent_id,
                "threadId": thread_id,
                "activeTurnId": active_turn,
                "message": message,
                "eventType": event_type,
                "commandId": format!("conversation:{event_type}:{}", crate::files::random_uuid()),
                "activityId": crate::files::random_uuid(),
                "now": codebot_db::schema::now_iso(),
            });
            written(host.with_db(|db| conversation_writer::append_conversation_message(db, &input)))
        }
        ResetThread::Task => {
            let mut input = serde_json::Map::new();
            input.insert("agentId".into(), json!(agent_id));
            input.insert("threadId".into(), json!(thread_id));
            input.insert("activeTurnId".into(), active_turn);
            input.insert("changedMessages".into(), json!([message]));
            input.insert("eventType".into(), json!(event_type));
            written(host.with_db(|db| crate::ports::database::persist_conversation_changes(db, &input)))
        }
    };
    match revision {
        Ok(revision) => {
            transaction.snapshot["revision"] = json!(revision);
            runtime.end_transaction(transaction, true).map_err(AgentError::new)?;
            Ok(Some(marker_id))
        }
        Err(error) => {
            runtime.end_transaction(transaction, false).map_err(AgentError::new)?;
            Err(error)
        }
    }
}

// ---------- delete history ----------

/// The `mainChatBusy(agent)` of `deleteAgentHistory` without `mainContextBusy`: a turn of the main chat runs (a turn
/// of a messaging lane does not count), or a delivery outside the tasks and the messaging lane is unfinished.
fn main_chat_working(host: &Arc<AgentHost>, agent_id: &str) -> AgentResult<bool> {
    if let Some(working) = working_snapshot(host, agent_id)?
        && truthy(&working, "activeTurnId").is_some()
    {
        let in_lane = match truthy(&working, "threadId") {
            Some(thread) => crate::threads::deps::in_messaging_lane(host, agent_id, thread)?,
            None => false,
        };
        if !in_lane {
            return Ok(true);
        }
    }
    unfinished_outside_tasks(host, agent_id, &[], false)
}

/// `deleteAgentHistory(agentId)`: when the main chat is idle, the mailbox deletes the messages that the chat shows,
/// then the chat's history goes (the database, the step details, the conversation), the preview is cleared, and the
/// thread engine ends the context.
pub async fn delete_agent_history(host: &Arc<AgentHost>, agent_id: &str) -> AgentResult<()> {
    const BUSY: &str = "error.agent.waitBeforeDeleteHistory";
    let agent = require_known_agent(host, agent_id)?;
    if main_chat_working(host, agent_id)? || main_context_busy(host, &agent).await? {
        return Err(AgentError::text(BUSY));
    }
    let agent = require_known_agent(host, agent_id)?;
    if main_chat_working(host, agent_id)? {
        return Err(AgentError::text(BUSY));
    }
    let Some(target_thread) = thread_of(&agent) else { return Ok(()) };
    let message_ids =
        host.store()?.database().with(|db| thread_messages::thread_message_ids(db.connection(), &target_thread))?;
    drain::end_plan_continuation(host, agent_id, None).await?;
    let mailbox = host.mailbox().delete_shown_messages(agent_id, &message_ids, None, crate::mailbox::Io::Spawn).await?;
    if mailbox == "busy" {
        return Err(AgentError::text(BUSY));
    }
    let context_busy = main_context_busy(host, &require_known_agent(host, agent_id)?).await?;
    host.conversation()
        .with(host, |runtime| -> AgentResult<()> {
            let mut transaction = runtime.begin_transaction(agent_id, None).map_err(AgentError::new)?;
            let checked = (|| -> AgentResult<i64> {
                require_known_agent(host, agent_id)?;
                let working = runtime.working_snapshot(agent_id).is_some_and(|working| {
                    truthy(&working, "activeTurnId").is_some()
                        && !truthy(&working, "threadId").is_some_and(|thread| {
                            crate::threads::deps::in_messaging_lane(host, agent_id, thread).unwrap_or(false)
                        })
                });
                if transaction.thread_id != target_thread
                    || truthy(&transaction.snapshot, "activeTurnId").is_some()
                    || working
                    || unfinished_outside_tasks(host, agent_id, &[], false)?
                    || context_busy
                {
                    return Err(AgentError::text(BUSY));
                }
                let input = json!({
                    "agentId": agent_id,
                    "threadId": transaction.thread_id,
                    "commandId": format!("conversation:conversation.history-deleted:{}", crate::files::random_uuid()),
                    "now": codebot_db::schema::now_iso(),
                });
                written(host.with_db(|db| conversation_writer::delete_thread_history(db, &input)))
            })();
            match checked {
                Ok(revision) => {
                    host.step_details().delete_thread(&target_thread);
                    runtime.forget_deleted_history(&target_thread);
                    transaction.snapshot["messages"] = json!([]);
                    transaction.snapshot["revision"] = json!(revision);
                    runtime.end_transaction(transaction, true).map_err(AgentError::new)
                }
                Err(error) => {
                    runtime.end_transaction(transaction, false).map_err(AgentError::new)?;
                    Err(error)
                }
            }
        })
        .map_err(AgentError::new)??;
    host.store()?.clear_preview(agent_id)?;
    super::emit_agents_changed(host)?;
    crate::pins::messages_deleted(host, agent_id);
    thread_calls::end_thread_context(host, &target_thread).await?;
    crate::memory_review::chat_cleared(host, agent_id);
    Ok(())
}

// ---------- compact context ----------

/// `compactAgentContext(agentId)`: when the agent is idle and its chat has a provider session, the compaction is
/// reserved (by hand) and runs to its end.
pub async fn compact_agent_context(host: &Arc<AgentHost>, agent_id: &str) -> AgentResult<()> {
    let agent = assert_idle(host, agent_id, &[], "error.agent.waitBeforeCompactContext").await?;
    let session = match thread_of(&agent) {
        Some(_) => host.store()?.active_provider_session(agent_id)?,
        None => None,
    };
    let external = session.as_ref().and_then(|session| field(session, "externalSessionId")).map(str::to_string);
    let runner = host.compaction().runner().cloned();
    let reserved = match (&external, &runner) {
        (Some(thread), Some(runner)) => runner.reserve_manual(agent_id, thread),
        _ => false,
    };
    let (Some(thread), Some(runner), true) = (external, runner, reserved) else {
        return Err(AgentError::text("error.agent.compactContextUnavailable"));
    };
    runner.request(agent_id, &thread).await;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_completed_system_reset_is_a_marker() {
        let marker = json!({ "author": "system", "source": "system", "status": "completed", "itemType": "context-reset" });
        assert!(is_context_reset_marker(&marker));
        let mut running = marker.clone();
        running["status"] = json!("running");
        assert!(!is_context_reset_marker(&running));
        let mut user = marker.clone();
        user["author"] = json!("user");
        assert!(!is_context_reset_marker(&user));
    }
}
