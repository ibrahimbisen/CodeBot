use crate::dev_servers::dev_servers;
use crate::host::AgentHost;
use crate::providers::client::ClientProcess;
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::sync::Arc;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentProcess {
    pub pid: u32,
    pub provider: String,
    pub agents: BTreeSet<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DevServerProcess {
    pub pid: u32,
    pub agent: Option<String>,
}

pub fn agent_processes(host: &Arc<AgentHost>) -> Vec<AgentProcess> {
    let processes = host.providers().client_processes();
    host.conversation()
        .with(host, |runtime| {
            let registry = &runtime.registry;
            let agent_of = |thread: &str| registry.agent_for_thread(thread).map(str::to_string);
            by_process(processes, |client, process| match &process.thread {
                Some(thread) => agent_of(thread).into_iter().collect(),
                None => registry.client_threads(client).iter().filter_map(|thread| agent_of(thread)).collect(),
            })
        })
        .unwrap_or_default()
}

fn by_process(
    processes: Vec<(String, String, ClientProcess)>,
    agents_of: impl Fn(&str, &ClientProcess) -> BTreeSet<String>,
) -> Vec<AgentProcess> {
    let mut found: BTreeMap<u32, AgentProcess> = BTreeMap::new();
    for (client, provider, process) in processes {
        let agents = agents_of(&client, &process);
        let entry = found.entry(process.pid).or_insert_with(|| AgentProcess {
            pid: process.pid,
            provider,
            agents: BTreeSet::new(),
        });
        entry.agents.extend(agents);
    }
    found.into_values().collect()
}

pub fn dev_server_processes() -> Vec<DevServerProcess> {
    dev_servers()
        .list(None)
        .iter()
        .filter(|server| matches!(server["status"].as_str(), Some("starting" | "running")))
        .filter_map(|server| {
            Some(DevServerProcess {
                pid: u32::try_from(server["pid"].as_u64()?).ok()?,
                agent: server["agentId"].as_str().map(str::to_string),
            })
        })
        .collect()
}

pub fn working_agent_ids(host: &Arc<AgentHost>) -> HashSet<String> {
    host.turns().working_agent_ids()
}

pub fn busy_agent_ids(host: &Arc<AgentHost>) -> HashSet<String> {
    let mut agents = working_agent_ids(host);
    agents.extend(host.turns().background_agent_ids());
    agents
}

pub fn agent_names(host: &Arc<AgentHost>) -> Vec<(String, String)> {
    let Ok(store) = host.store() else { return Vec::new() };
    let text = |value: Option<&Value>| value.and_then(Value::as_str).map(str::to_string);
    store.list().iter().filter_map(|agent| Some((text(agent.get("id"))?, text(agent.get("name"))?))).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_process_that_several_threads_share_names_each_agent_once() {
        let process = |thread: &str| ClientProcess { pid: 7, thread: Some(thread.into()) };
        let rows = vec![
            ("c1".to_string(), "acp".to_string(), process("a/1")),
            ("c1".to_string(), "acp".to_string(), process("a/2")),
            ("c1".to_string(), "acp".to_string(), process("b/1")),
        ];
        let found = by_process(rows, |_, process| {
            process.thread.iter().filter_map(|thread| thread.split('/').next()).map(str::to_string).collect()
        });
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].agents.iter().map(String::as_str).collect::<Vec<_>>(), ["a", "b"]);
    }
}
