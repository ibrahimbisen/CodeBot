//! `AgentService.compactChannelContext` and `channelCompactAvailable` (`src/backend/agent-service.ts`) and their
//! channels `agent:channels:compact-context` and `agent:channels:compact-availability` (the `local` branch of
//! `src/main/ipc/agent-handlers.ts`).
//!
//! The flow is generic over [`CompactPorts`] (the parts of the store, the channels, the provider runtime and the
//! compaction runner it reads), so a test runs it on scripted ports; [`HostPorts`] answers them in the host. The
//! provider decisions (`fixedContextCompaction`, `compactsOnRequest`) are replayed against the real TS functions
//! (`tests/channel_compact.rs`, recorded by `tools/record-channel-compact.ts`).
//!
//! Owner: AGENT-ROWS-2.
use crate::error::{AgentError, AgentResult};
use crate::host::AgentHost;
use crate::request::scoped_payload;
use async_trait::async_trait;
use codebot_bridge::server::Registry;
use serde_json::Value;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;

pub const COMPACT_CONTEXT: &str = "agent:channels:compact-context";
pub const COMPACT_AVAILABILITY: &str = "agent:channels:compact-availability";
pub const METHODS: &[&str] = &[COMPACT_CONTEXT, COMPACT_AVAILABILITY];

/// `fixedContextCompaction(provider)` (`agent-client.ts`).
pub fn fixed_context_compaction(provider: &str) -> Option<&'static str> {
    match provider {
        "claude" => Some("native"),
        "acp" => Some("unsupported"),
        _ => None,
    }
}

/// `compactsOnRequest(mode)` (`context-compaction.ts`).
pub fn compacts_on_request(mode: Option<&str>) -> bool {
    matches!(mode, Some("events" | "request" | "handoff"))
}

/// `#mayCompactOnRequest(agent)`: `mode === undefined || compactsOnRequest(mode)` with the last mode of the provider,
/// else the fixed mode of the provider.
pub fn may_compact_on_request(last_mode: Option<&str>, provider: &str) -> bool {
    let mode = last_mode.or_else(|| fixed_context_compaction(provider));
    mode.is_none() || compacts_on_request(mode)
}

/// A compactable provider session of a channel member.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Candidate {
    pub agent_id: String,
    pub thread_id: String,
    pub external_session_id: String,
}

/// What the flow asks of the host.
#[async_trait(?Send)]
pub trait CompactPorts {
    /// `store.list()`, as `(agentId, provider)`.
    fn agents(&self) -> Vec<(String, String)>;
    /// `channels.store.get(channelId).members` (agent ids).
    fn channel_members(&self, channel_id: &str) -> AgentResult<Vec<String>>;
    /// `channels.compactTargets(channelId)`: `(agentId, threadId)`.
    fn compact_targets(&self, channel_id: &str) -> AgentResult<Vec<(String, String)>>;
    /// `channels.compactionBlocked(channelId)`.
    fn compaction_blocked(&self, channel_id: &str) -> AgentResult<bool>;
    /// `store.database.activeProviderSession(threadId, agent.provider)?.externalSessionId`.
    fn active_session(&self, agent_id: &str, thread_id: &str) -> AgentResult<Option<String>>;
    /// `#channelSessionBusy(agent, threadId)`.
    fn session_busy(&self, agent_id: &str, thread_id: &str) -> AgentResult<bool>;
    /// `providers.lastCompactionMode(agent)`.
    fn last_compaction_mode(&self, agent_id: &str) -> Option<String>;
    /// `providers.agentClientRunning(agent)`.
    fn client_running(&self, agent_id: &str) -> bool;
    /// `providers.agentClientCurrent(agent)`.
    fn client_current(&self, agent_id: &str) -> bool;
    /// `providers.ensureAgentClient(agent)`; a failure is only logged.
    async fn ensure_client(&self, agent_id: &str) -> Result<(), String>;
    /// `compaction.reserve(agentId, externalSessionId, true)`.
    fn reserve(&self, agent_id: &str, session: &str) -> bool;
    /// `compaction.request(agentId, externalSessionId)`.
    async fn request(&self, agent_id: &str, session: &str);
}

fn may_compact(ports: &dyn CompactPorts, agent_id: &str, provider: &str) -> bool {
    may_compact_on_request(ports.last_compaction_mode(agent_id).as_deref(), provider)
}

/// `channelCompactAvailable(channelId)`.
pub fn channel_compact_available(ports: &dyn CompactPorts, channel_id: &str) -> AgentResult<bool> {
    let members: HashSet<String> = ports.channel_members(channel_id)?.into_iter().collect();
    Ok(ports.agents().iter().any(|(id, provider)| members.contains(id) && may_compact(ports, id, provider)))
}

/// `#channelCompactCandidates(channelId, contexts)`: the member sessions, or the refusal that a busy channel gives.
fn candidates(
    ports: &dyn CompactPorts,
    channel_id: &str,
    contexts: &[(String, String)],
) -> AgentResult<(HashMap<String, String>, Vec<Candidate>)> {
    let agents: HashMap<String, String> = ports.agents().into_iter().collect();
    let mut found = Vec::new();
    for (agent_id, thread_id) in contexts {
        if !agents.contains_key(agent_id) {
            continue;
        }
        if let Some(session) = ports.active_session(agent_id, thread_id)? {
            found.push(Candidate { agent_id: agent_id.clone(), thread_id: thread_id.clone(), external_session_id: session });
        }
    }
    let mut busy = ports.compaction_blocked(channel_id)?;
    for candidate in &found {
        busy = busy || ports.session_busy(&candidate.agent_id, &candidate.thread_id)?;
    }
    if busy {
        return Err(AgentError::text("error.backend.channelWaitBeforeCompact"));
    }
    Ok((agents, found))
}

/// `#channelCompactRefusal(candidates, agents)`: the key of the refusal text.
pub fn refusal_key(ports: &dyn CompactPorts, found: &[Candidate], agents: &HashMap<String, String>) -> &'static str {
    if found.is_empty() {
        return "error.backend.channelCompactNoSession";
    }
    let on_request: Vec<&String> = found
        .iter()
        .filter_map(|candidate| agents.get_key_value(&candidate.agent_id))
        .filter(|(id, provider)| may_compact(ports, id, provider))
        .map(|(id, _)| id)
        .collect();
    if on_request.is_empty() {
        return "error.backend.channelCompactNotSupported";
    }
    if on_request.iter().any(|id| !ports.client_running(id)) {
        "error.backend.channelCompactProviderUnavailable"
    } else {
        "error.backend.channelCompactUnavailable"
    }
}

/// `compactChannelContext(channelId)`.
pub async fn compact_channel_context(ports: &dyn CompactPorts, channel_id: &str) -> AgentResult<()> {
    let contexts = ports.compact_targets(channel_id)?;
    let (agents, found) = candidates(ports, channel_id, &contexts)?;
    let mut stopped = Vec::new();
    for candidate in &found {
        let id = &candidate.agent_id;
        let provider = agents.get(id).map(String::as_str).unwrap_or_default();
        if !stopped.contains(id) && may_compact(ports, id, provider) && !ports.client_running(id) && ports.client_current(id) {
            stopped.push(id.clone());
        }
    }
    for id in &stopped {
        if let Err(error) = ports.ensure_client(id).await {
            tracing::warn!(agent_id = id.as_str(), error, "A channel member's provider did not start to compact.");
        }
    }
    let (agents, found) = candidates(ports, channel_id, &contexts)?;
    let sessions: Vec<&Candidate> =
        found.iter().filter(|candidate| ports.reserve(&candidate.agent_id, &candidate.external_session_id)).collect();
    if sessions.is_empty() {
        return Err(AgentError::text(refusal_key(ports, &found, &agents)));
    }
    futures_util::future::join_all(sessions.iter().map(|c| ports.request(&c.agent_id, &c.external_session_id))).await;
    Ok(())
}

/// The ports in the host.
pub struct HostPorts(pub Arc<AgentHost>);

impl HostPorts {
    fn agent(&self, agent_id: &str) -> Option<Value> {
        self.0.store().ok()?.get(agent_id).map(Value::Object)
    }
    fn provider_of(&self, agent_id: &str) -> String {
        self.agent(agent_id).as_ref().and_then(|agent| agent["provider"].as_str()).unwrap_or_default().to_string()
    }
}

#[async_trait(?Send)]
impl CompactPorts for HostPorts {
    fn agents(&self) -> Vec<(String, String)> {
        let list = self.0.store().map(|store| store.list()).unwrap_or_default();
        list.iter()
            .map(|agent| {
                let text = |key: &str| agent.get(key).and_then(Value::as_str).unwrap_or_default().to_string();
                (text("id"), text("provider"))
            })
            .collect()
    }

    fn channel_members(&self, channel_id: &str) -> AgentResult<Vec<String>> {
        let channel = crate::channels::store::store(&self.0).channel(channel_id)?;
        Ok(channel["members"]
            .as_array()
            .map(|members| members.iter().filter_map(|member| member["agentId"].as_str().map(str::to_string)).collect())
            .unwrap_or_default())
    }

    fn compact_targets(&self, channel_id: &str) -> AgentResult<Vec<(String, String)>> {
        crate::channels::history::compact_targets(&self.0, channel_id)
    }

    fn compaction_blocked(&self, channel_id: &str) -> AgentResult<bool> {
        crate::channels::history::compaction_blocked(&self.0, channel_id)
    }

    fn active_session(&self, agent_id: &str, thread_id: &str) -> AgentResult<Option<String>> {
        let provider = self.provider_of(agent_id);
        let session = self
            .0
            .store()?
            .database()
            .with(|db| codebot_db::thread_misc::ProviderSessions::new(db).active(thread_id, &provider))?;
        Ok(session.and_then(|session| session["externalSessionId"].as_str().map(str::to_string)))
    }

    fn session_busy(&self, agent_id: &str, thread_id: &str) -> AgentResult<bool> {
        crate::channels::history::channel_session_busy(&self.0, agent_id, thread_id)
    }

    fn last_compaction_mode(&self, agent_id: &str) -> Option<String> {
        self.0.providers().last_compaction_mode(&self.agent(agent_id)?)
    }

    fn client_running(&self, agent_id: &str) -> bool {
        self.agent(agent_id).is_some_and(|agent| self.0.providers().agent_client_running(&agent))
    }

    fn client_current(&self, agent_id: &str) -> bool {
        self.agent(agent_id).is_some_and(|agent| self.0.providers().agent_client_current(&agent))
    }

    async fn ensure_client(&self, agent_id: &str) -> Result<(), String> {
        let agent = self.agent(agent_id).ok_or_else(|| "unknown agent".to_string())?;
        self.0.providers().ensure_agent_client(&agent).await.map(drop).map_err(|error| format!("{error:?}"))
    }

    fn reserve(&self, agent_id: &str, session: &str) -> bool {
        self.0.compaction().runner().is_some_and(|runner| runner.reserve_manual(agent_id, session))
    }

    async fn request(&self, agent_id: &str, session: &str) {
        if let Some(runner) = self.0.compaction().runner().cloned() {
            runner.request(agent_id, session).await;
        }
    }
}

/// `parseChannelId` of the channel payload.
fn channel_id(payload: &Value) -> AgentResult<String> {
    crate::channels::renderer::parse_channel_id(&scoped_payload(payload)?)
}

/// Registers the two channels.
pub fn register(registry: &mut Registry, host: &Arc<AgentHost>) {
    let compact_host = Arc::clone(host);
    registry.register(COMPACT_CONTEXT, move |call| {
        let host = Arc::clone(&compact_host);
        async move {
            host.remember(&call);
            let channel_id = channel_id(&call.params)?;
            host.run(move |host| async move { compact_channel_context(&HostPorts(host), &channel_id).await }).await??;
            Ok(Value::Null)
        }
    });
    let available_host = Arc::clone(host);
    registry.register(COMPACT_AVAILABILITY, move |call| {
        let host = Arc::clone(&available_host);
        async move {
            host.remember(&call);
            let channel_id = channel_id(&call.params)?;
            let available = host.run(move |host| async move { channel_compact_available(&HostPorts(host), &channel_id) }).await??;
            Ok(serde_json::json!({ "available": available }))
        }
    });
}
