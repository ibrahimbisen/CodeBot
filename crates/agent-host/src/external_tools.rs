//! The connected tools of an agent and the people who ask it. A provider that runs the tools of the owner's servers in its
//! own process, and gives the host no per-call refusal, takes no work from a limited person while such tools exist.
//! Claude and Antigravity ask the host for each call, so they are not in this rule.
use crate::host::AgentHost;
use crate::mailbox::queries::EndDelivery;
use serde_json::Value;
use std::sync::Arc;

/// The providers that ask the host about each call of a tool of another server.
pub fn asks_per_call(provider: &str) -> bool {
    matches!(provider, "claude" | "antigravity")
}

/// The agent has connected tools that its provider runs by itself.
/// - Codex: the servers of the host that the agent may use (its own config servers are switched off by the host).
/// - Pi, Muse, ACP and custom agents: the provider may load servers from its own config files that the host cannot read
///   or switch off, so the tools count as present.
pub fn present(host: &Arc<AgentHost>, agent_id: &str, provider: &str) -> bool {
    if asks_per_call(provider) {
        return false;
    }
    if provider != "codex" {
        return true;
    }
    let Ok(configs) = crate::service_parts::mcp::enabled_mcp_servers(host, Some(agent_id)) else { return true };
    let computer_use = host
        .store()
        .ok()
        .and_then(|store| store.get(agent_id))
        .is_none_or(|agent| codebot_runtime::thread_lifecycle::provider::computer_use_enabled(&Value::Object(agent)));
    !codebot_runtime::thread_lifecycle::mcp::agent_mcp_servers(configs, computer_use).is_empty()
}

/// One of the people is limited on the agent, or reads nothing of it.
pub fn any_limited(host: &Arc<AgentHost>, agent_id: &str, people: &[String]) -> bool {
    if people.is_empty() {
        return false;
    }
    let env = crate::tools::host_env::HostEnv::detached(host);
    crate::tools::share::limited_turn(&env, agent_id, people).unwrap_or(true)
}

/// The agent's provider.
pub fn provider_of(host: &Arc<AgentHost>, agent_id: &str) -> String {
    host.store()
        .ok()
        .and_then(|store| store.get(agent_id))
        .map(|agent| crate::providers::runtime::provider_for_agent(&Value::Object(agent)))
        .unwrap_or_default()
}

/// The work of these people must not reach the agent now: a limited person, and connected tools that the provider runs.
pub fn refuses(host: &Arc<AgentHost>, agent_id: &str, people: &[String]) -> bool {
    let provider = provider_of(host, agent_id);
    !asks_per_call(&provider) && any_limited(host, agent_id, people) && present(host, agent_id, &provider)
}

/// The text for the person.
pub fn text() -> String {
    crate::texts::text("error.project.externalToolsClosed")
}

/// The refusal text for the deliveries of the agent that are about to start a turn, or `None`. Where a turn starts, the
/// askers are judged again: the message may have waited in the queue, or been edited, or come from another agent.
pub fn start_block(host: &Arc<AgentHost>, agent_id: &str) -> Option<String> {
    let rows = host.mailbox().with(|mailbox| mailbox.access_end_deliveries());
    let people: Vec<String> = rows
        .iter()
        .filter(|row| row.agent_id == agent_id && !row.queued && row.turn_id.is_none())
        .flat_map(|row| row.people.iter().cloned())
        .collect();
    let channel = channel_work(host).iter().any(|row| row.agent_id == agent_id && row.turn_id.is_none());
    (channel || refuses(host, agent_id, &people)).then(text)
}

pub fn channel_work(host: &Arc<AgentHost>) -> Vec<EndDelivery> {
    let rows = host.mailbox().with(|mailbox| mailbox.channel_deliveries());
    rows.into_iter()
        .filter(|row| {
            let provider = provider_of(host, &row.agent_id);
            let limited = || crate::channels::askers::limited_askers(host, &row.agent_id, &row.id).map_or(true, |people| !people.is_empty());
            !asks_per_call(&provider) && limited() && present(host, &row.agent_id, &provider)
        })
        .collect()
}
