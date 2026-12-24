//! `agent:list`, `agent:create`, `agent:duplicate`, `agent:update`, `agent:set-avatar`, `agent:delete`,
//! `agent:list-installed-skills`, `agent:set-message-reaction`, the context channels, and the agent store's answers to
//! the engines' port calls (`store.*`, `hooks.listAgents`).
//!
//! Owner: AGENT-STORE. Each channel is added to [`METHODS`] when its handler is registered here (the Tauri shell passes
//! only these names to the core). The state of the lifecycle parts of `AgentService` (the `DuplicationGate` sets, the
//! commit lock and the `AgentRemoval` set) is [`Lifecycle`], on the host. `agent:create` waits for the `welcome` mark
//! of RT-WIRE3's delivery input ([`create`]).
pub mod context;
pub mod create;
pub mod duplicate;
pub mod feedback;
pub mod inputs;
pub mod profile_save;
pub mod reaction;
pub mod removal;
pub mod service;

use crate::error::{AgentError, AgentResult};
use crate::host::AgentHost;
use crate::ports::{Answer, PortRequest, PortResult};
use crate::request::scoped_payload;
use crate::store::{Agent, AgentStore};
use codebot_bridge::server::Registry;
use serde_json::{Value, json};
use std::collections::HashSet;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, Weak};

const LIST: &str = "agent:list";
const UPDATE: &str = "agent:update";
const SET_AVATAR: &str = "agent:set-avatar";
const DELETE: &str = "agent:delete";
const CLEAR_CONTEXT: &str = "agent:clear-context";
const DELETE_HISTORY: &str = "agent:delete-history";
const COMPACT_CONTEXT: &str = "agent:compact-context";
const LIST_INSTALLED_SKILLS: &str = "agent:list-installed-skills";
const SET_MESSAGE_REACTION: &str = "agent:set-message-reaction";
const DUPLICATE: &str = "agent:duplicate";
const WITHDRAW_FEEDBACK: &str = "agent:withdraw-feedback";
const SAVE_PROFILE: &str = "agent:save-profile";
const CREATE: &str = "agent:create"; // GAPS2

pub const METHODS: &[&str] = &[
    LIST,
    DUPLICATE,
    UPDATE,
    SET_AVATAR,
    DELETE,
    CLEAR_CONTEXT,
    DELETE_HISTORY,
    COMPACT_CONTEXT,
    LIST_INSTALLED_SKILLS,
    SET_MESSAGE_REACTION,
    WITHDRAW_FEEDBACK,
    SAVE_PROFILE,
    CREATE, // GAPS2
];

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The state of the lifecycle parts of `AgentService`.
#[derive(Default)]
pub struct Lifecycle {
    /// `DuplicationGate.#pendingAgents`: copies that are made but not committed. `listAgents` does not show them.
    pending: Mutex<Vec<String>>,
    /// `DuplicationGate.#duplicatingAgents`: the sources of the running duplications.
    duplicating: Mutex<HashSet<String>>,
    /// `AgentRemoval.#deleting`: the agents whose deletion runs.
    deleting: Mutex<HashSet<String>>,
    /// `AgentRemoval.#heldFolders`: the agents whose delete failed because a provider process keeps their folder.
    held_folders: Mutex<HashSet<String>>,
    /// The sidebar layout and pins ([`crate::admin`]).
    admin: crate::admin::Admin,
    /// The reader identity ([`crate::identity`]).
    identity: crate::identity::Identity,
    /// The messaging part of the agent delete (MSG-DB), once the core sets it.
    messaging: std::sync::OnceLock<Arc<dyn removal::AgentMessaging>>,
    /// The places of an agent outside the agent service (team roles, Library folders), once the core sets them.
    places: std::sync::OnceLock<Arc<dyn removal::AgentPlaces>>,
    /// The account service client of the feedback reports, once it is set ([`feedback`]).
    feedback: std::sync::OnceLock<Arc<dyn feedback::AgentFeedback>>,
    /// `DuplicationGate.#pendingOperations`: the operation id and the source of each pending copy.
    pending_operations: Mutex<std::collections::HashMap<String, (String, String)>>,
    /// `DuplicationGate.#pendingReleases`: the commit lock that a pending copy holds until its commit or its delete.
    pending_releases: Mutex<std::collections::HashMap<String, tokio::sync::OwnedMutexGuard<()>>>,
    /// `DuplicationGate.#commitQueue`: one duplication at a time from its start to its commit, in order.
    commit_lock: Arc<tokio::sync::Mutex<()>>,
    /// `#duplicateRequests` (`src/main/team-api-server.ts`): one duplication with an operation id at a time.
    duplicate_requests: tokio::sync::Mutex<()>,
    /// `ProfileSave.#pendingAgents`: new agents whose profile save runs.
    profile_pending: Mutex<HashSet<String>>,
    /// `ProfileSave.#queue`: one profile save at a time.
    profile_queue: tokio::sync::Mutex<()>,
}

impl Lifecycle {
    /// Sets the messaging part of the agent delete (MSG-DB, `crates/core/src/channels/messaging.rs`). The first set
    /// wins; without one the delete skips the messaging step.
    pub fn set_messaging(&self, messaging: Arc<dyn removal::AgentMessaging>) {
        let _ = self.messaging.set(messaging);
    }

    /// `ProfileSave.mayDrain(agentId)`: not a new agent whose profile save runs.
    pub fn profile_may_drain(&self, agent_id: &str) -> bool {
        !lock(&self.profile_pending).contains(agent_id)
    }

    /// Sets the places of an agent outside the agent service (`crates/core/src/channels/agent.rs`). The first set wins;
    /// without one the duplicate and the delete skip these steps.
    pub fn set_places(&self, places: Arc<dyn removal::AgentPlaces>) {
        let _ = self.places.set(places);
    }

    /// The places of an agent outside the agent service, when they are set.
    pub fn places(&self) -> Option<Arc<dyn removal::AgentPlaces>> {
        self.places.get().cloned()
    }

    /// The messaging part of the agent delete, when it is set.
    pub fn messaging(&self) -> Option<Arc<dyn removal::AgentMessaging>> {
        self.messaging.get().cloned()
    }

    /// Sets the account service client that removes feedback reports (`FeedbackWithdrawal`'s `feedback`). The first
    /// set wins; without one a removal answers `signedOut`.
    pub fn set_feedback(&self, client: Arc<dyn feedback::AgentFeedback>) {
        let _ = self.feedback.set(client);
    }

    /// The account service client of the feedback reports, when it is set.
    pub fn feedback(&self) -> Option<Arc<dyn feedback::AgentFeedback>> {
        self.feedback.get().cloned()
    }

    /// `DuplicationGate.visibleAgents(agents)`: the agents that are not pending copies.
    pub fn visible_agents(&self, agents: Vec<Agent>) -> Vec<Agent> {
        let pending = lock(&self.pending);
        if pending.is_empty() {
            return agents;
        }
        agents.into_iter().filter(|agent| !pending.iter().any(|id| id == crate::store::agent::id(agent))).collect()
    }

    /// `DuplicationGate.isPending(agentId)`.
    pub fn is_pending(&self, agent_id: &str) -> bool {
        lock(&self.pending).iter().any(|id| id == agent_id)
    }

    /// `DuplicationGate.pendingAgents()`, in the order they were added.
    pub fn pending_agents(&self) -> Vec<String> {
        lock(&self.pending).clone()
    }

    /// `DuplicationGate.mayDrain(agentId)`: not a pending copy and not the source of a running duplication.
    pub fn may_drain(&self, agent_id: &str) -> bool {
        !self.is_pending(agent_id) && !lock(&self.duplicating).contains(agent_id)
    }

    /// `AgentRemoval.deleting()`.
    pub fn deleting(&self) -> HashSet<String> {
        lock(&self.deleting).clone()
    }

    /// `AgentRemoval.#deleting.has(agentId)`.
    pub fn is_deleting(&self, agent_id: &str) -> bool {
        lock(&self.deleting).contains(agent_id)
    }

    /// The acquire step of `AgentRemoval.#deleteAgent`: `duplication.releaseForDelete(agentId)` (whether the agent is
    /// a pending copy), then the agent joins `#deleting`. A pending copy has no release of its own until
    /// `agent:duplicate` lands.
    pub fn begin_delete(&self, agent_id: &str) -> bool {
        let was_pending = self.is_pending(agent_id);
        lock(&self.deleting).insert(agent_id.to_string());
        was_pending
    }

    /// The release step of `AgentRemoval.#deleteAgent`: the agent leaves `#deleting`.
    pub fn end_delete(&self, agent_id: &str) {
        // `releaseForDelete(agentId).release()`: a deleted pending copy gives the commit lock back.
        drop(lock(&self.pending_releases).remove(agent_id));
        lock(&self.deleting).remove(agent_id);
    }

    /// `DuplicationGate.forget(agentId)`.
    pub fn forget_pending(&self, agent_id: &str) {
        lock(&self.pending).retain(|id| id != agent_id);
        lock(&self.pending_operations).remove(agent_id);
    }

    /// The exit step of `AgentRemoval.delete`: a delete that failed on a folder in use keeps the agent in
    /// `#heldFolders`; any other end removes it.
    pub fn set_held_folder(&self, agent_id: &str, held: bool) {
        let mut held_folders = lock(&self.held_folders);
        if held {
            held_folders.insert(agent_id.to_string());
        } else {
            held_folders.remove(agent_id);
        }
    }

    /// `heldFoldersReleased()` without its `folderHeld` hook: the agents whose delete waits for their folder.
    pub fn held_folders(&self) -> Vec<String> {
        let deleting = self.deleting();
        lock(&self.held_folders).iter().filter(|agent_id| !deleting.contains(*agent_id)).cloned().collect()
    }

    /// The sidebar layout and pins.
    pub fn admin(&self) -> &crate::admin::Admin {
        &self.admin
    }

    /// The reader identity's state.
    pub fn identity(&self) -> &crate::identity::Identity {
        &self.identity
    }
}

/// `AgentService.sidebarChatIds()`: the channels (`channels.store.ids()`), then the agents of `listAgents()`, each once.
pub fn sidebar_chat_ids(host: &AgentHost) -> AgentResult<Vec<String>> {
    let channels: Vec<String> = crate::channels::store::store(host).ids()?;
    let mut seen: HashSet<String> = HashSet::new();
    let mut ids = Vec::new();
    let agents = list_agents(host)?;
    for id in channels.into_iter().chain(agents.iter().map(|agent| crate::store::agent::id(agent).to_string())) {
        if seen.insert(id.clone()) {
            ids.push(id);
        }
    }
    Ok(ids)
}

/// `AgentService.listAgents()`: `duplication.visibleAgents(store.list())`.
pub fn list_agents(host: &AgentHost) -> AgentResult<Vec<Agent>> {
    let store = host.store()?;
    Ok(host.lifecycle().visible_agents(store.list()))
}

/// The agents of [`list_agents`] as a JSON list.
pub fn list_agents_value(host: &AgentHost) -> AgentResult<Value> {
    Ok(Value::Array(list_agents(host)?.into_iter().map(Value::Object).collect()))
}

/// `this.#emit({ type: "agents-changed", agents: this.listAgents() })`.
pub fn emit_agents_changed(host: &Arc<AgentHost>) -> AgentResult<()> {
    let agents = list_agents_value(host)?;
    host.emit(json!({ "type": "agents-changed", "agents": agents }));
    crate::local_scripts::request_sync(host);
    Ok(())
}

/// `service.setAvatar(agentId, image)`: the store saves the picture (or removes it), then `agents-changed`.
pub fn set_avatar(host: &Arc<AgentHost>, input: &inputs::SetAgentAvatarInput) -> AgentResult<Value> {
    let store = host.store()?;
    let image = input.image.as_ref().map(|image| (image.mime_type.as_str(), image.bytes.as_slice()));
    let agent = store.set_avatar(&input.agent_id, image)?;
    emit_agents_changed(host)?;
    Ok(Value::Object(agent))
}

/// `AgentRemoval.closeBrowserTabs(agent)`: closes the browser tabs that the agent owns (`ownerAgentId`), or, for a tab
/// with no owner agent, that its main thread owns (`ownerThreadId`). A tab that does not close is logged, not an
/// error. The tabs come from the app's browser (`AppServices::browser`); with no browser nothing is open.
pub async fn close_browser_tabs(host: &Arc<AgentHost>, agent: &Agent) {
    let agent_id = crate::store::agent::id(agent);
    let thread_id = agent.get("threadId").and_then(Value::as_str).filter(|thread| !thread.is_empty());
    let text = |tab: &Value, key: &str| tab.get(key).and_then(Value::as_str).filter(|value| !value.is_empty()).map(str::to_string);
    let browser = host.services().browser();
    let owned: Vec<String> = browser
        .list_tabs()
        .into_iter()
        .filter(|tab| match text(tab, "ownerAgentId") {
            Some(owner) => owner == agent_id,
            None => thread_id.is_some_and(|thread| text(tab, "ownerThreadId").as_deref() == Some(thread)),
        })
        .filter_map(|tab| text(&tab, "id"))
        .collect();
    for tab_id in owned {
        if let Err(error) = browser.close_tab(&tab_id).await {
            tracing::warn!(code = "unknown", error = %error.message, "Could not close an agent's browser tab.");
        }
    }
}

/// The work of a channel on the agent thread.
type ChannelWork<T> = fn(Arc<AgentHost>, T) -> std::pin::Pin<Box<dyn std::future::Future<Output = AgentResult<Value>>>>;

/// Registers one channel: the renderer connection is kept, the payload decoded (`agentRequest(decode)`), and the
/// work runs on the agent thread.
fn channel<T: Send + 'static>(
    registry: &mut Registry,
    host: &Arc<AgentHost>,
    method: &'static str,
    decode: fn(&Value) -> AgentResult<T>,
    work: ChannelWork<T>,
) {
    let host = Arc::clone(host);
    registry.register(method, move |call| {
        let host = Arc::clone(&host);
        async move {
            host.remember(&call);
            let payload = scoped_payload(&call.params)?;
            let input = decode(&payload)?;
            Ok(host.run(move |host| work(host, input)).await??)
        }
    });
}

/// `agent:list-installed-skills`: `skills.listInstalledForChatTags(agentId, { problems: true })`, CATALOG's skill
/// service.
pub async fn list_installed_skills(host: &AgentHost, agent_id: &str) -> AgentResult<Value> {
    let skills = host.services().skills();
    let installed = skills.list_installed_for_chat_tags(agent_id, true).await.map_err(crate::admin::service_failure)?;
    Ok(Value::Array(installed))
}

pub fn register(registry: &mut Registry, host: &Arc<AgentHost>) {
    // `scopedQueryHandler`: the payload is not read.
    channel(registry, host, LIST, |_| Ok(()), |host, ()| Box::pin(async move { list_agents_value(&host) }));
    channel(registry, host, UPDATE, inputs::parse_update_agent, |host, input| {
        Box::pin(async move { Ok(Value::Object(service::update(&host, input, None, true).await?)) })
    });
    channel(registry, host, SET_AVATAR, inputs::parse_set_agent_avatar, |host, input| {
        Box::pin(async move { set_avatar(&host, &input) })
    });
    channel(registry, host, DELETE, crate::request::agent_id, |host, agent_id| {
        Box::pin(async move { removal::delete_with_places(&host, &agent_id).await })
    });
    channel(registry, host, LIST_INSTALLED_SKILLS, crate::request::agent_id, |host, agent_id| {
        Box::pin(async move { list_installed_skills(&host, &agent_id).await })
    });
    channel(registry, host, CLEAR_CONTEXT, crate::request::agent_id, |host, agent_id| {
        Box::pin(async move { context::clear_agent_context(&host, &agent_id, &[]).await.map(|()| Value::Null) })
    });
    channel(registry, host, DELETE_HISTORY, crate::request::agent_id, |host, agent_id| {
        Box::pin(async move { context::delete_agent_history(&host, &agent_id).await.map(|()| Value::Null) })
    });
    channel(registry, host, COMPACT_CONTEXT, crate::request::agent_id, |host, agent_id| {
        Box::pin(async move { context::compact_agent_context(&host, &agent_id).await.map(|()| Value::Null) })
    });
    // `duplicateAgentIntoLayout(service, sidebarLayout, agentId, undefined, copyAgentAccess)`.
    channel(registry, host, DUPLICATE, duplicate::parse, |host, request| {
        Box::pin(async move { duplicate::duplicate_requested(&host, &request).await })
    });
    // `service.saveProfile(input, sidebarLayout, host.conversationSender())`: a new agent gets its first message, so
    // it waits for a running start first, as `agent:send-message`.
    channel(registry, host, SAVE_PROFILE, profile_save::parse, |host, input| {
        Box::pin(async move {
            crate::startup::ready(&host).await;
            let sender = crate::identity::conversation_sender(&host).await?;
            profile_save::save_profile(&host, &input, sender).await
        })
    });
    // GAPS2: `service.createAgent(parsed, undefined, undefined, host.conversationSender(), true)`: the first message is
    // a welcome. Like `agent:send-message`, it waits for a running start first.
    channel(registry, host, CREATE, inputs::parse_create_agent, |host, input| {
        Box::pin(async move {
            crate::startup::ready(&host).await;
            let sender = crate::identity::conversation_sender(&host).await?;
            create::create_agent(&host, &input, None, None, sender, true).await.map(Value::Object)
        })
    });
    // `service.withdrawFeedback(input)`.
    channel(registry, host, WITHDRAW_FEEDBACK, feedback::parse, |host, input| {
        Box::pin(async move { feedback::withdraw_card(&host, &input).await })
    });
    // `service.setMessageReaction(parsed, host.conversationSender())`. Like `agent:send-message`, it waits for a
    // running start first (the reaction may send a message).
    channel(registry, host, SET_MESSAGE_REACTION, reaction::parse, |host, input| {
        Box::pin(async move {
            crate::startup::ready(&host).await;
            let sender = crate::identity::conversation_sender(&host).await?;
            reaction::set_message_reaction(&host, &input, sender).await.map(|()| Value::Null)
        })
    });
}

// ---------- engine ports ----------

/// The host of a port answer, while it lives.
fn alive(host: &Weak<AgentHost>) -> Result<Arc<AgentHost>, String> {
    host.upgrade().ok_or_else(|| AgentError::text("error.app.notReady").message)
}

fn store_of(host: &Weak<AgentHost>) -> Result<Arc<AgentStore>, String> {
    alive(host)?.store().map_err(|error| error.message)
}

/// The port text of a failed store Effect (`failureText` of `rust-host-ports.ts`): the store fails with a
/// `StoredStateFailure`, a tagged error with no message of its own, so the text is empty.
fn stored_state_failure(_: AgentError) -> String {
    String::new()
}

/// Registers a synchronous store port.
fn store_port(
    host: &Arc<AgentHost>,
    scope: &'static str,
    name: &str,
    answer: impl Fn(&AgentStore, &PortRequest<'_>) -> PortResult + Send + Sync + 'static,
) {
    let weak = Arc::downgrade(host);
    host.ports().answer(scope, name, move |request| {
        let store = store_of(&weak)?;
        answer(&store, request)
    });
}

/// The agent store's answers to the engines' port calls of `scope` (the `store` of the engine's dependencies, the
/// `AgentStore`, and `hooks.listAgents`), with the names, arguments, results and error texts of `rust-host-ports.ts`:
/// a missing agent is null, a failed Effect gives the text of its `StoredStateFailure` (empty), a synchronous method
/// that throws gives its message.
pub fn register_ports(host: &Arc<AgentHost>, scope: &'static str) {
    store_port(host, scope, "store.get", |store, request| {
        Ok(request.arg(0).as_str().and_then(|id| store.get(id)).map_or(Value::Null, Value::Object))
    });
    store_port(host, scope, "store.has", |store, request| {
        Ok(Value::Bool(request.arg(0).as_str().is_some_and(|id| store.has(id))))
    });
    store_port(host, scope, "store.list", |store, _| {
        Ok(Value::Array(store.list().into_iter().map(Value::Object).collect()))
    });
    store_port(host, scope, "store.agentDefaults", |store, _| Ok(store.agent_defaults()));
    store_port(host, scope, "store.sharedRoot", |store, _| Ok(json!(store.shared_root().display().to_string())));
    store_port(host, scope, "store.updatePreview", |store, request| {
        let id = request.arg(0).as_str().unwrap_or_default();
        let preview = request.str_arg(1).map_err(|_| String::new())?;
        store.update_preview(id, preview).map(|()| Value::Null).map_err(stored_state_failure)
    });
    store_port(host, scope, "store.ensureThreadId", |store, request| {
        let id = request.arg(0).as_str().unwrap_or_default();
        store.ensure_thread_id(id).map(Value::String).map_err(stored_state_failure)
    });
    store_port(host, scope, "store.clearSessionSettingReset", |store, request| {
        store.clear_session_setting_reset(request.str_arg(0)?, request.str_arg(1)?).map(|()| Value::Null).map_err(|error| error.message)
    });
    store_port(host, scope, "store.bindProviderSession", |store, request| {
        store.bind_provider_session(request.str_arg(0)?, request.str_arg(1)?, request.str_arg(2)?).map_err(|error| error.message)
    });
    let weak = Arc::downgrade(host);
    host.ports().answer_async(scope, "store.getOrCreate", move |request| {
        let weak = weak.clone();
        let text = |index: usize| request.arg(index).as_str().map(str::to_string);
        let (id, name, title) = (text(0).unwrap_or_default(), text(1), text(2));
        Answer::Later(Box::pin(async move {
            let store = store_of(&weak)?;
            store.get_or_create(&id, name.as_deref(), title.as_deref()).await.map(Value::Object).map_err(stored_state_failure)
        }))
    });
    let weak = Arc::downgrade(host);
    host.ports().answer(scope, "hooks.listAgents", move |_| {
        let host = alive(&weak)?;
        list_agents_value(&host).map_err(|error| error.message)
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn agent(id: &str) -> Agent {
        json!({ "id": id }).as_object().unwrap().clone()
    }

    #[test]
    fn pending_copies_are_not_listed() {
        let lifecycle = Lifecycle::default();
        lifecycle.pending.lock().unwrap().push("b".into());
        let visible = lifecycle.visible_agents(vec![agent("a"), agent("b"), agent("c")]);
        let ids: Vec<&str> = visible.iter().map(crate::store::agent::id).collect();
        assert_eq!(ids, ["a", "c"]);
        assert!(!lifecycle.may_drain("b"));
        lifecycle.duplicating.lock().unwrap().insert("a".into());
        assert!(!lifecycle.may_drain("a"));
        assert!(lifecycle.may_drain("c"));
    }
}
