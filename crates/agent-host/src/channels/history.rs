//! The history and context changes of a channel: `clearContext`, `deleteHistory`, `compactTargets` and
//! `compactionBlocked` of `ChannelService` (`src/backend/channel-service.ts`), and the `members` that
//! `AgentService.clearChannelContext` / `deleteChannelHistory` pass to them ([`ServiceMembers`]).
use super::commands::{publish, serialize};
use super::contract::CONTEXT_RESET_ITEM_TYPE;
use super::store::{ChannelSummaryText, store};
use super::writes::ChannelChange;
use crate::error::{AgentError, AgentResult};
use crate::host::AgentHost;
use crate::texts::text;
use async_trait::async_trait;
use serde_json::{Value, json};
use std::sync::Arc;

/// A context of a channel: `(agentId, threadId)`.
pub type Context = (String, String);

/// The `members` argument of `clearContext` and `deleteHistory`.
#[async_trait(?Send)]
pub trait Members: Send + Sync {
    /// `busy(contexts)`: a member session of these contexts is busy.
    fn busy(&self, contexts: &[Context]) -> bool;
    /// `end(threadIds)` (`clearContext`).
    async fn end(&self, thread_ids: &[String]) -> AgentResult<()>;
    /// `forget(contexts)` (`deleteHistory`).
    async fn forget(&self, contexts: &[Context]) -> AgentResult<()>;
}

/// `#requireIdle(channelId, key)`: no task of the channel is queued, running or waiting.
fn require_idle(host: &AgentHost, channel_id: &str, key: &str) -> AgentResult<()> {
    let busy = store(host)
        .tasks(channel_id)?
        .iter()
        .any(|task| matches!(task["state"].as_str(), Some("queued" | "running" | "waiting")));
    if busy { Err(AgentError::text(key)) } else { Ok(()) }
}

/// `isContextResetMarker(message)`.
fn is_context_reset_marker(message: &Value) -> bool {
    message["author"] == "system"
        && message["source"] == "system"
        && message["status"] == "completed"
        && message["itemType"] == CONTEXT_RESET_ITEM_TYPE
}

/// `clearContext(channelId, person, members)`: a context-reset marker from the person (or, when the newest message is
/// one, its summary point moves to it), a new summary point, and the member contexts end. Then `publish`.
pub async fn clear_context(host: &Arc<AgentHost>, channel_id: &str, person: Value, members: Arc<dyn Members>) -> AgentResult<()> {
    const BUSY: &str = "error.backend.channelWaitBeforeNewConversation";
    let owned = channel_id.to_string();
    serialize(host, channel_id, move |host| async move {
        let channel_id = owned;
        let channels = store(&host);
        let channel = channels.channel(&channel_id)?;
        if channel["archived"] == true {
            return Err(AgentError::text("error.backend.channelArchived"));
        }
        require_idle(&host, &channel_id, BUSY)?;
        let contexts = channels.contexts(&channel_id)?;
        if members.busy(&contexts) {
            return Err(AgentError::text(BUSY));
        }
        let threads: Vec<String> = contexts.into_iter().map(|(_, thread)| thread).collect();
        let Some(last) = channels.messages(&channel_id, None, Some(1))?.into_iter().next() else { return Ok(()) };
        let last_sequence = last["sequence"].as_i64().unwrap_or(0);
        if is_context_reset_marker(&last["message"]) {
            let summary = channels.summary(&channel_id)?;
            if summary.through_sequence < last_sequence {
                let next = ChannelSummaryText { version: summary.version + 1, through_sequence: last_sequence, text: String::new() };
                channels.save_summary(&channel_id, &next)?;
            }
            return members.end(&threads).await;
        }
        let id = format!("context-reset-{}", channels.uuid());
        let marker = json!({
            "id": id,
            "channelId": channel_id,
            "taskId": null,
            "author": { "kind": "member", "id": person["id"], "name": person["name"] },
            "sequence": 0,
            "superseded": false,
            "message": {
                "id": id,
                "text": text("status.agent.contextCleared"),
                "author": "system",
                "source": "system",
                "createdAt": channels.now(),
                "status": "completed",
                "itemType": CONTEXT_RESET_ITEM_TYPE,
            },
        });
        let mut change = ChannelChange::default();
        change.messages.push(marker);
        channels.update(&channel, change, Some(&format!("context-reset:{channel_id}:{id}")))?;
        let sequence = channels.message(&channel_id, &id)?.and_then(|message| message["sequence"].as_i64()).unwrap_or(0);
        let summary = channels.summary(&channel_id)?;
        channels.save_summary(&channel_id, &ChannelSummaryText { version: summary.version + 1, through_sequence: sequence, text: String::new() })?;
        members.end(&threads).await
    })
    .await?;
    publish(host, channel_id)
}

/// `deleteHistory(channelId, members)`: the messages, summary and mailbox copies of the channel go, then each member
/// context is forgotten. Then `publish`.
pub async fn delete_history(host: &Arc<AgentHost>, channel_id: &str, members: Arc<dyn Members>) -> AgentResult<()> {
    const BUSY: &str = "error.backend.channelWaitBeforeDeleteHistory";
    let owned = channel_id.to_string();
    serialize(host, channel_id, move |host| async move {
        let channel_id = owned;
        if host.channels().commands.is_deleted(&channel_id) {
            return Err(AgentError::text("error.backend.channelNotFound"));
        }
        let channels = store(&host);
        let channel = channels.channel(&channel_id)?;
        if channel["archived"] == true {
            return Err(AgentError::text("error.backend.channelArchived"));
        }
        require_idle(&host, &channel_id, BUSY)?;
        let contexts = channels.contexts(&channel_id)?;
        if members.busy(&contexts) {
            return Err(AgentError::text(BUSY));
        }
        channels.delete_history(&channel)?;
        host.mailbox().delete_channel_message_copies(&channel_id, None, None, crate::mailbox::Io::Spawn).await?;
        members.forget(&contexts).await
    })
    .await?;
    publish(host, channel_id)
}

/// `compactTargets(channelId)`: the member contexts of a channel that is not archived.
pub fn compact_targets(host: &AgentHost, channel_id: &str) -> AgentResult<Vec<Context>> {
    let channels = store(host);
    if channels.channel(channel_id)?["archived"] == true {
        return Err(AgentError::text("error.backend.channelArchived"));
    }
    channels.contexts(channel_id)
}

/// `compactionBlocked(channelId)`: a task runs, or an assignment runs or starts with a delivery that started.
pub fn compaction_blocked(host: &AgentHost, channel_id: &str) -> AgentResult<bool> {
    let channels = store(host);
    if channels.tasks(channel_id)?.iter().any(|task| task["state"] == "running") {
        return Ok(true);
    }
    for assignment in channels.assignments(channel_id)? {
        if assignment["state"] == "running" {
            return Ok(true);
        }
        if assignment["state"] == "starting"
            && let Some(delivery_id) = assignment["deliveryId"].as_str().filter(|id| !id.is_empty())
        {
            let status = host.mailbox().with(|mailbox| mailbox.get_delivery(delivery_id))?;
            let status = status.as_ref().and_then(|found| found["delivery"]["status"].as_str());
            if matches!(status, Some("starting" | "running")) {
                return Ok(true);
            }
        }
    }
    Ok(false)
}

/// The `members` of `AgentService.clearChannelContext` and `deleteChannelHistory`.
pub struct ServiceMembers {
    host: std::sync::Weak<AgentHost>,
}

impl ServiceMembers {
    pub fn of(host: &Arc<AgentHost>) -> Self {
        Self { host: Arc::downgrade(host) }
    }

    fn host(&self) -> AgentResult<Arc<AgentHost>> {
        self.host.upgrade().ok_or_else(|| AgentError::text("error.app.notReady"))
    }
}

#[async_trait(?Send)]
impl Members for ServiceMembers {
    fn busy(&self, contexts: &[Context]) -> bool {
        let Ok(host) = self.host() else { return false };
        contexts.iter().any(|(agent_id, thread_id)| channel_session_busy(&host, agent_id, thread_id).unwrap_or(false))
    }

    async fn end(&self, thread_ids: &[String]) -> AgentResult<()> {
        let host = self.host()?;
        for thread_id in thread_ids {
            crate::engine_routes::thread_calls::end_thread_context(&host, thread_id).await?;
        }
        Ok(())
    }

    async fn forget(&self, contexts: &[Context]) -> AgentResult<()> {
        let host = self.host()?;
        for (agent_id, thread_id) in contexts {
            delete_channel_thread_history(&host, agent_id, thread_id)?;
            host.file_history().forget_thread(thread_id);
            crate::engine_routes::thread_calls::end_thread_context(&host, thread_id).await?;
        }
        Ok(())
    }
}

/// `#channelSessionBusy(agent, threadId)`: the thread has a turn, or the agent's provider session of it is held by a
/// compaction. False for an agent that is not stored.
pub(crate) fn channel_session_busy(host: &Arc<AgentHost>, agent_id: &str, thread_id: &str) -> AgentResult<bool> {
    let Some(agent) = host.store()?.get(agent_id) else { return Ok(false) };
    let loaded_turn = host
        .conversation()
        .with(host, |runtime| {
            runtime.loaded_execution_snapshot(thread_id).and_then(|snapshot| snapshot["activeTurnId"].as_str()).is_some_and(|turn| !turn.is_empty())
        })
        .map_err(AgentError::new)?;
    let agents = host.store()?;
    let database = agents.database();
    let stored_turn = database.with(|db| codebot_db::conversation_queries::read_active_turn_id(db.connection(), agent_id, Some(thread_id)))?;
    if loaded_turn || stored_turn.is_some_and(|turn| !turn.is_empty()) {
        return Ok(true);
    }
    let provider = agent.get("provider").and_then(Value::as_str).unwrap_or_default().to_string();
    let session = database.with(|db| codebot_db::thread_misc::ProviderSessions::new(db).active(thread_id, &provider))?;
    let Some(session) = session else { return Ok(false) };
    let external = session["externalSessionId"].as_str().unwrap_or_default().to_string();
    Ok(host.compaction().held_threads(agent_id).contains(&external))
}

/// `#deleteChannelThreadHistory(agentId, threadId)`: the thread's history goes from the database; a loaded snapshot
/// of it becomes empty at the new revision and is published.
fn delete_channel_thread_history(host: &Arc<AgentHost>, agent_id: &str, thread_id: &str) -> AgentResult<()> {
    let input = json!({
        "agentId": agent_id,
        "threadId": thread_id,
        "commandId": format!("conversation:conversation.history-deleted:{}", crate::files::random_uuid()),
        "now": codebot_db::schema::now_iso(),
    });
    let revision =
        host.with_db(|db| codebot_db::conversation_writer::delete_thread_history(db, &input))?.map_err(crate::store::db_failure)?;
    host.step_details().delete_thread(thread_id);
    host.conversation()
        .with(host, |runtime| -> Result<(), String> {
            runtime.forget_deleted_history(thread_id);
            let Some(mut snapshot) = runtime.execution_snapshot(thread_id).map_err(|error| error.to_string())? else { return Ok(()) };
            snapshot["messages"] = json!([]);
            snapshot["revision"] = json!(revision);
            runtime.set_snapshot(agent_id, &snapshot);
            runtime.publish_conversation(&mut snapshot, None).map_err(|error| error.to_string())
        })
        .map_err(AgentError::new)?
        .map_err(AgentError::new)
}

/// `AgentService.clearChannelContext(channelId, person)`.
pub async fn clear_channel_context(host: &Arc<AgentHost>, channel_id: &str, person: Value) -> AgentResult<()> {
    clear_context(host, channel_id, person, Arc::new(ServiceMembers::of(host))).await
}

/// `AgentService.deleteChannelHistory(channelId)`.
pub async fn delete_channel_history(host: &Arc<AgentHost>, channel_id: &str) -> AgentResult<()> {
    delete_history(host, channel_id, Arc::new(ServiceMembers::of(host))).await
}
