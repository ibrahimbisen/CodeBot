//! `ChannelService.deleteChannel` (`agent:channels:delete`, `src/backend/channel-service.ts`).
//!
//! Differences from TypeScript:
//! - The summary fiber (`#summaries`) has no state to interrupt: the channel summaries are not dispatched by Rust yet.
//! - `waitForAssignmentTerminal` ends on the `complete` of the assignment (`channels::complete`), which the
//!   `turn-completed` event calls ([`super::events`]), or on the end of the interrupt, whichever comes first.
use super::commands::{serialize, terminal};
use super::dispatch::{await_pump, dispatch_hooks, release_held_agents};
use super::interrupt::interrupt_tasks;
use super::store::{active_assignment, store};
use crate::error::{AgentError, AgentResult};
use crate::host::AgentHost;
use serde_json::Value;
use std::sync::Arc;

fn open_tasks(host: &AgentHost, channel_id: &str) -> AgentResult<Vec<Value>> {
    Ok(store(host).tasks(channel_id)?.into_iter().filter(|task| !terminal(task)).collect())
}

/// `deleteChannel(channelId)`.
pub async fn delete_channel(host: &Arc<AgentHost>, channel_id: &str) -> AgentResult<()> {
    let id = channel_id.to_string();
    serialize(host, channel_id, move |host| async move {
        let commands = &host.channels().commands;
        if commands.is_deleted(&id) {
            return Ok(());
        }
        let channel = store(&host).channel(&id)?;
        commands.mark_deleted(&id);
        let result = remove(&host, &id, &channel).await;
        commands.unmark_deleted(&id);
        result
    })
    .await
}

async fn remove(host: &Arc<AgentHost>, id: &str, channel: &Value) -> AgentResult<()> {
    let state = &host.channels().dispatch;
    for task in store(host).tasks(id)? {
        state.forget_try_task(task["id"].as_str().unwrap_or_default());
    }
    interrupt_tasks(host, id, &open_tasks(host, id)?, false).await?;
    await_pump(host, id).await;
    let channels = store(host);
    // The agents whose turns the channel held, in order (`new Set(...)`).
    let mut agent_ids: Vec<String> = Vec::new();
    for assignment in channels.assignments(id)?.iter().filter(|assignment| active_assignment(assignment)) {
        let agent_id = assignment["agentId"].as_str().unwrap_or_default().to_string();
        if !agent_ids.contains(&agent_id) {
            agent_ids.push(agent_id);
        }
    }
    // `awaitDrain` of each agent, all at once; a failure is ignored.
    let hooks = dispatch_hooks(host);
    futures_util::future::join_all(agent_ids.iter().map(|agent_id| hooks.await_drain(agent_id))).await;
    let uncertain = channels.assignments(id)?.into_iter().any(|assignment| {
        if assignment["state"] != "starting" || !assignment["turnId"].is_null() {
            return false;
        }
        let Some(delivery_id) = assignment["deliveryId"].as_str().filter(|id| !id.is_empty()) else { return false };
        host.mailbox()
            .with(|mailbox| mailbox.get_delivery(delivery_id))
            .ok()
            .flatten()
            .is_some_and(|context| context["delivery"]["status"] == "starting")
    });
    if uncertain {
        return Err(AgentError::text("error.backend.channelUnconfirmedStart"));
    }
    interrupt_tasks(host, id, &open_tasks(host, id)?, false).await?;
    let thread_ids = channels.context_threads(id)?;
    host.mailbox().delete_channel_data(id, &thread_ids, crate::mailbox::Io::Spawn).await?;
    for thread_id in &thread_ids {
        crate::lifecycle::removal::forget_execution_thread(host, thread_id).await?;
    }
    channels.delete(id, None)?;
    super::images::remove_all(host.store()?.channel_images_root(), id);
    state.forget_pump_state(id);
    release_held_agents(host, &agent_ids)?;
    let hooks = super::hooks(host);
    let revision = channel["revision"].as_i64().unwrap_or(0);
    hooks.changed(id, revision + 1, false);
    super::guests::chat_deleted(host, id);
    super::visiting::chat_deleted(host, id);
    Ok(())
}
