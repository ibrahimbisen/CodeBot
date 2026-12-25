//! The channels of the agents: `ChannelService` (`src/backend/channel-service.ts`) over the channel store
//! (`channel-store.ts`), and the channels `agent:channels:*` (10).
//!
//! Owner: AGENT-TASKS. Each channel is added to [`METHODS`] when its handler is registered here (the Tauri shell passes
//! only these names to the core).
//!
//! Parts:
//! - [`contract`]: the channel shapes of the contracts (`decodeChannel`, `isChannelTask`, ...).
//! - [`store`]: `ChannelStore` (reads, contexts, summaries, member reads, delete).
//! - [`writes`]: the change writes of the store (`commit`, `update`, `captureMessage`, `deleteMessage`, `deleteHistory`).
//! - [`service`]: the read side of `ChannelService` (`page` with the seen dependencies and the task waits).
//! - [`hooks`]: `ChannelHooks`, what the service asks of `AgentService` ([`set_hooks`] for a test's own).
//! - [`commands`]: the changes without an agent turn (`publish`, `#serialize`, `postNote`, `setFolders`,
//!   `noteModelSwitch`, `removeDeletedMembers`, `deleteMessage`, the `read` command, ...).
//! - [`history`]: `clearContext`, `deleteHistory`, `compactTargets`, `compactionBlocked` and the `members` that
//!   `AgentService.clearChannelContext` / `deleteChannelHistory` give them.
//! - [`images`]: `ChannelImages` and `setImage`.
//! - [`packet`] and [`summaries`]: `ChannelHistory`, the text that an agent gets, and the summaries of a long chat.
//! - [`renderer`]: the renderer channels (`agent:channels:read`, `agent:channels:delete-message`).
//!
//! The read-only seams of `ChannelService` that other parts call are here: [`owns_waiting_work`], [`queue_hold`],
//! [`has_active_work`], [`may_drain`]. Until the dispatch of the channels is ported nothing makes channel tasks,
//! so in an app without stored channels they answer as the TS service does with no channel.
use crate::error::AgentResult;
use crate::host::AgentHost;
use codebot_bridge::server::Registry;
use serde_json::{Value, json};
use std::sync::{Arc, Mutex, PoisonError};

pub mod agent_states;
pub mod apply;
pub mod askers;
pub mod assignment;
pub mod builders;
pub mod capture;
pub mod commands;
pub mod complete;
pub mod contract;
pub mod decide;
pub mod delete;
pub mod delivery;
pub mod dispatch;
pub mod dispatch_hooks;
pub mod history;
pub mod hooks;
pub mod images;
pub mod list;
pub mod events;
pub mod interrupt;
pub mod limit;
pub mod markdown;
pub mod packet;
pub mod guests;
pub mod invitations;
pub mod invites;
pub mod people;
pub mod recover;
pub mod renderer;
pub mod returns;
pub mod routing;
pub mod service;
pub mod steer;
pub mod store;
pub mod summaries;
pub mod visiting;
pub mod visiting_home;
pub mod withdraw;
pub mod writes;

pub use store::{ACTIVE_ASSIGNMENT_STATES, ChannelStore, active_assignment};

pub const METHODS: &[&str] = renderer::METHODS;

pub fn register(registry: &mut Registry, host: &Arc<AgentHost>) {
    install_folder_hook(host);
    host.compaction().on_compacted(Arc::new(delivery::context_compacted));
    renderer::register(registry, host);
}

/// `memberFoldersChanged` of `AgentService`: the threads of the agents whose channel folders changed unload. TS calls
/// it inside the store write; here it runs as a task right after, because the store write may run while the
/// conversation runtime is locked.
fn install_folder_hook(host: &Arc<AgentHost>) {
    let weak = Arc::downgrade(host);
    host.channels().writes.set_folders_changed(Arc::new(move |agent_ids: &[String]| {
        let Some(host) = weak.upgrade() else { return };
        let agent_ids = agent_ids.to_vec();
        host.spawn(move |host| async move {
            for agent_id in &agent_ids {
                crate::memories::unload_agent_threads(&host, agent_id);
            }
        });
    }));
}

/// The state of the channel part of one host (the private fields of `ChannelService` and of its store).
#[derive(Default)]
pub struct Channels {
    /// `#completedMessageChanges` and `memberFoldersChanged` of the store.
    pub writes: writes::WriteState,
    /// The command side of the service.
    pub commands: commands::CommandState,
    /// The task dispatch (`wake`, the pumps).
    pub dispatch: dispatch::DispatchState,
    /// The packets of the deliveries, and what each session has.
    pub deliveries: delivery::DeliveryState,
    pub summaries: summaries::SummaryState,
    /// The people of group chats who type now.
    pub typing: people::TypingState,
    pub invites: invites::InviteState,
    pub guests: guests::GuestState,
    pub asking: agent_states::AskingThreads,
    pub visiting: visiting::VisitingState,
    pub visiting_home: visiting_home::HomeState,
    /// The messages of group chats that wait for the check of [`decide`].
    pub decide: decide::DecideState,
    pub returns: returns::ReturnState,
    /// The hooks a test installed ([`set_hooks`]); none: [`hooks::ServiceHooks`].
    hooks: Mutex<Option<Arc<dyn hooks::ChannelHooks>>>,
}

/// The hooks of the service: a test's own ([`set_hooks`]), else those of `AgentService`.
pub fn hooks(host: &AgentHost) -> Arc<dyn hooks::ChannelHooks> {
    if let Some(hooks) = host.channels().hooks.lock().unwrap_or_else(PoisonError::into_inner).clone() {
        return hooks;
    }
    Arc::new(hooks::ServiceHooks::of(host))
}

/// Puts `hooks` in place of those of `AgentService` (tests, as the TS recorder builds the service with its own).
pub fn set_hooks(host: &AgentHost, hooks: Arc<dyn hooks::ChannelHooks>) {
    *host.channels().hooks.lock().unwrap_or_else(PoisonError::into_inner) = Some(hooks);
}

/// `ownsWaitingWork(agentId)`: a queued channel task, not yet assigned, waits for this agent (its owner, or the lead
/// of the channel when it has no owner) in a channel that is not archived.
pub fn owns_waiting_work(host: &AgentHost, agent_id: &str) -> AgentResult<bool> {
    Ok(!waiting_work(host, agent_id)?.is_empty())
}

/// `#waitingWork(agentId)`: per channel, the first queued task that waits for the agent.
fn waiting_work(host: &AgentHost, agent_id: &str) -> AgentResult<Vec<Value>> {
    let channels = store::store(host);
    let archived = channels.archived_ids()?;
    let mut work = Vec::new();
    for channel_id in channels.ids()? {
        if archived.contains(&channel_id) || host.channels().commands.is_deleted(&channel_id) {
            continue;
        }
        let assigned: Vec<String> = channels
            .assignments(&channel_id)?
            .iter()
            .filter(|assignment| active_assignment(assignment))
            .filter_map(|assignment| assignment["taskId"].as_str().map(str::to_string))
            .collect();
        let leads = channels.channel(&channel_id)?["leadAgentId"].as_str() == Some(agent_id);
        let task = channels.tasks(&channel_id)?.into_iter().find(|task| {
            let queued = task["state"] == "queued" && !assigned.iter().any(|id| task["id"].as_str() == Some(id.as_str()));
            let owner = task["ownerAgentId"].as_str();
            queued && (owner == Some(agent_id) || (owner.is_none() && leads))
        });
        work.extend(task);
    }
    Ok(work)
}

/// `queueHold(agentId)`: `{ reason: "channel-task", channelId, channelName, agentId }` while a channel assignment of
/// the agent holds a turn, else null.
pub fn queue_hold(host: &AgentHost, agent_id: &str) -> AgentResult<Value> {
    let work = store::store(host).agent_work(agent_id, ACTIVE_ASSIGNMENT_STATES)?;
    let Some((assignment, channel)) = work.into_iter().next() else { return Ok(Value::Null) };
    let title = channel["title"].as_str().map(codebot_runtime::js_text::js_trim).unwrap_or_default();
    let name = if title.is_empty() { channel["name"].as_str().unwrap_or_default() } else { title };
    Ok(json!({
        "reason": "channel-task",
        "channelId": channel["id"],
        "channelName": name,
        "agentId": assignment["agentId"],
    }))
}

/// `hasActiveWork()`: an assignment holds a turn, or a channel task is queued or running.
pub fn has_active_work(host: &AgentHost) -> AgentResult<bool> {
    let channels = store::store(host);
    if channels.has_assignment_in_state(ACTIVE_ASSIGNMENT_STATES)? {
        return Ok(true);
    }
    for channel_id in channels.ids()? {
        if channels.tasks(&channel_id)?.iter().any(|task| task["state"] == "queued" || task["state"] == "running") {
            return Ok(true);
        }
    }
    Ok(false)
}

/// `mayDrain(agentId)`: no channel assignment of the agent holds a turn.
pub fn may_drain(host: &AgentHost, agent_id: &str) -> AgentResult<bool> {
    Ok(!store::store(host).has_agent_assignment_in_state(agent_id, ACTIVE_ASSIGNMENT_STATES)?)
}

/// `noteModelSwitch(agentId, text, itemType)`: a system note from the agent in each channel task that waits for it
/// ([`commands::note_model_switch`]); a failure is logged (TS throws it into the caller, which logs it).
pub fn note_model_switch(host: &Arc<AgentHost>, agent_id: &str, text: &str, item_type: &str) {
    if let Err(error) = commands::note_model_switch(host, agent_id, text, item_type) {
        tracing::warn!(error = %error.message, "channel model-switch note failed");
    }
}
