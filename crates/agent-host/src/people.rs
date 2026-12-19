use crate::background_processes::{
    ProcessAgent, ProcessSystem, Signal, SystemProcesses, list_background_processes, stop_background_process, system_zone,
};
use crate::dev_servers::dev_servers;
use crate::error::AgentResult;
use crate::host::AgentHost;
use crate::member_rules::{members_behind_turn, people_behind_turn, sent_by};
use crate::tools::host_env::HostEnv;
use serde_json::{Value, json};
use std::collections::HashSet;
use std::sync::Arc;

pub fn person_account_rows(host: &AgentHost) -> Vec<Value> {
    host.providers().person_rows()
}

fn agent_ids(host: &Arc<AgentHost>) -> Vec<String> {
    host.store()
        .map(|store| store.list().into_iter().filter_map(|agent| agent.get("id").and_then(Value::as_str).map(str::to_owned)).collect())
        .unwrap_or_default()
}

pub fn people_changed(host: &Arc<AgentHost>) {
    crate::engine_routes::drain::schedule_drains(host, &agent_ids(host));
    crate::engine_routes::drain::retry_slot_waiters(host);
}

fn active_turns(host: &Arc<AgentHost>) -> Vec<(String, String, Option<String>, bool)> {
    host.conversation()
        .with(host, |runtime| {
            runtime
                .active_snapshots()
                .into_iter()
                .filter_map(|(agent_id, snapshot)| {
                    let turn_id = codebot_runtime::snapshot_cache::active_turn_id(&snapshot)?.to_owned();
                    let thread_id = snapshot.get("threadId").and_then(Value::as_str).map(str::to_owned);
                    let execution = runtime.is_execution_thread(thread_id.as_deref());
                    Some((agent_id, turn_id, thread_id, execution))
                })
                .collect()
        })
        .unwrap_or_default()
}

pub fn working_agent_ids(host: &Arc<AgentHost>) -> Vec<String> {
    let mut seen = HashSet::new();
    active_turns(host).into_iter().filter_map(|(agent_id, ..)| seen.insert(agent_id.clone()).then_some(agent_id)).collect()
}

pub async fn stop_turns(host: &Arc<AgentHost>, agent_ids: &[String]) -> AgentResult<u32> {
    Ok(stop_turns_where(host, |agent_id, _| agent_ids.iter().any(|id| id == agent_id)).await)
}

pub async fn stop_member_turns(host: &Arc<AgentHost>) -> AgentResult<u32> {
    let env = HostEnv::detached(host);
    Ok(stop_turns_where(host, |agent_id, turn_id| {
        host.member_of_agent(agent_id).is_some()
            || members_behind_turn(host, &env, agent_id, turn_id).is_ok_and(|members| !members.is_empty())
    })
    .await)
}

async fn stop_turns_where(host: &Arc<AgentHost>, wanted: impl Fn(&str, &str) -> bool) -> u32 {
    let mut stopped = 0;
    for (agent_id, turn_id, thread_id, execution) in active_turns(host) {
        if !wanted(&agent_id, &turn_id) {
            continue;
        }
        let execution_thread = thread_id.filter(|_| execution);
        let result = crate::delivery::interrupt_execution(host, &agent_id, &turn_id, execution_thread.as_deref()).await;
        if let Err(error) = result {
            tracing::debug!(error = %error.message, "A member's turn did not stop.");
        }
        stopped += 1;
    }
    stopped
}

pub async fn stop_person_work(host: &Arc<AgentHost>, person_id: &str, agent_ids: &[String]) -> AgentResult<()> {
    let of_person = |agent_id: &str| agent_ids.iter().any(|id| id == agent_id);
    let env = HostEnv::detached(host);
    for agent_id in agent_ids {
        if let Err(error) = host.engine_call("runtime:planContinuation.cancel", json!({ "agentId": agent_id })).await {
            tracing::warn!(error = %error.message, "The plan of an agent of a removed person was not cancelled.");
        }
        pause_routines(host, agent_id)?;
    }
    for (agent_id, delivery_id, message_id) in host.mailbox().with(|mailbox| mailbox.queued_work()) {
        if (of_person(&agent_id) || sent_by(host, &env, &message_id, person_id))
            && let Err(error) = crate::threads::deps::cancel_queued_message(host, &agent_id, &delivery_id).await
        {
            tracing::warn!(error = %error.message, "A queued message of a removed person was not cancelled.");
        }
    }
    stop_turns_where(host, |agent_id, turn_id| {
        of_person(agent_id)
            || people_behind_turn(host, &env, agent_id, turn_id).is_ok_and(|people| people.iter().any(|person| person == person_id))
    })
    .await;
    for server in dev_servers().list(None) {
        if server["agentId"].as_str().is_some_and(of_person)
            && let Some(id) = server["id"].as_str()
            && let Err(error) = dev_servers().stop(id).await
        {
            tracing::warn!(%error, "A dev server of a removed person did not stop.");
        }
    }
    stop_processes(host, &of_person).await;
    Ok(())
}

fn pause_routines(host: &Arc<AgentHost>, agent_id: &str) -> AgentResult<()> {
    for routine in crate::routine_crud::list(host, agent_id)? {
        if routine["active"] == json!(true) {
            let input = json!({ "agentId": agent_id, "routineId": routine["id"], "active": false });
            crate::routine_crud::update(host, &input, &json!({}))?;
        }
    }
    Ok(())
}

async fn stop_processes(host: &Arc<AgentHost>, of_person: &impl Fn(&str) -> bool) {
    for (_, _, process) in host.providers().client_processes() {
        let Some(thread) = process.thread else { continue };
        let agent = host.conversation().with(host, |runtime| runtime.registry.agent_for_thread(&thread).map(str::to_string));
        if agent.ok().flatten().is_some_and(|agent| of_person(&agent)) {
            SystemProcesses.signal(i64::from(process.pid), Signal::Term);
        }
    }
    let agents: Vec<ProcessAgent> = codebot_app_services::AgentService::list_agents(host.as_ref())
        .await
        .unwrap_or_default()
        .iter()
        .filter_map(ProcessAgent::from_summary)
        .collect();
    for _ in 0..3 {
        SystemProcesses.sleep(1_000).await;
        let listed = list_background_processes(&SystemProcesses, &system_zone(), &agents, &|text| text.to_string()).await;
        let left = listed.ok().flatten().unwrap_or_default();
        for process in left.iter().filter(|process| process["agentId"].as_str().is_some_and(of_person)) {
            let id = process["id"].as_str().unwrap_or_default();
            if stop_background_process(&SystemProcesses, &system_zone(), id).await.is_err() {
                tracing::warn!("A program of a removed person did not stop.");
            }
        }
    }
}
