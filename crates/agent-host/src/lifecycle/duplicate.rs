//! `agent:duplicate`: `DuplicationGate.duplicate` and `commit` (`src/backend/agent/duplication-gate.ts`) and the
//! channel's `duplicateAgentIntoLayout(service, sidebarLayout, agentId, undefined, copyAgentAccess)`.
//!
//! A duplication copies the agent (the store part is `store/duplicate.rs`) and its memories, keeps the copy pending
//! (hidden from `listAgents`, it may not drain) and holds the commit lock until the copy is placed in the sidebar and
//! committed. Any failure removes the copy again. The state is in [`Lifecycle`].
//!
//! The routines of the source are copied too (`routines.duplicate`); the routine timer is armed after the commit or the
//! rollback. The channel's `host.copyAgentAccess` (the team API's shared access) is the app's
//! [`AgentPlaces`](super::removal::AgentPlaces) port.
//!
//! Owner: AGENT-STORE.
use super::{context, lock, removal};
use crate::error::{AgentError, AgentResult};
use crate::host::AgentHost;
use crate::request::{IDENTIFIER_LIMIT, require_string};
use crate::store::Agent;
use serde_json::{Value, json};
use std::sync::Arc;

const WAIT: &str = "error.agent.waitBeforeDuplicate";

fn memory_failure(error: codebot_runtime::memory::backend::MemoryError) -> AgentError {
    AgentError::new(error.to_string())
}

fn deliveries(host: &Arc<AgentHost>, agent_id: &str) -> AgentResult<Vec<Value>> {
    let queue = host.mailbox().with(|mailbox| mailbox.list_queue(agent_id))?;
    Ok(queue.get("deliveries").and_then(Value::as_array).cloned().unwrap_or_default())
}

fn has_status(deliveries: &[Value], statuses: &[&str]) -> bool {
    deliveries.iter().any(|delivery| delivery.get("status").and_then(Value::as_str).is_some_and(|status| statuses.contains(&status)))
}

/// `#assertAgentQuiet(agentId)`: no delivery starting or running, no question for the person, no running turn.
fn assert_quiet(host: &Arc<AgentHost>, agent_id: &str) -> AgentResult<()> {
    let in_flight = has_status(&deliveries(host, agent_id)?, &["starting", "running"]);
    let attention = crate::attention::step(host, |registry, _| registry.has_attention_for(agent_id))?;
    let snapshot = host
        .conversation()
        .with(host, |runtime| runtime.snapshot(agent_id))
        .map_err(AgentError::new)?
        .map_err(AgentError::new)?;
    let active = snapshot
        .as_ref()
        .and_then(|snapshot| snapshot.get("activeTurnId"))
        .and_then(Value::as_str)
        .is_some_and(|turn| !turn.is_empty());
    if in_flight || attention || active {
        return Err(AgentError::text(WAIT));
    }
    Ok(())
}

/// `DuplicationGate.assertAgentIdle(agentId)`: no queued delivery either.
pub fn assert_agent_idle(host: &Arc<AgentHost>, agent_id: &str) -> AgentResult<()> {
    if has_status(&deliveries(host, agent_id)?, &["queued"]) {
        return Err(AgentError::text(WAIT));
    }
    assert_quiet(host, agent_id)
}

/// `#sourceSignature(agentId)`: the profile signature and the memories and the routines.
fn source_signature(host: &Arc<AgentHost>, agent_id: &str) -> AgentResult<String> {
    let agent = context::require_known_agent(host, agent_id)?;
    let memories = host.memories().with(host, |memories| memories.list_for(agent_id)).map_err(memory_failure)?;
    let routines = crate::routine_crud::list(host, agent_id)?;
    Ok(json!({
        "agent": crate::store::agent::duplication_profile_signature(&agent),
        "memories": memories,
        "routines": routines,
    })
    .to_string())
}

/// `#assertSourceUnchanged(agentId, signature)`.
fn assert_source_unchanged(host: &Arc<AgentHost>, agent_id: &str, signature: &str) -> AgentResult<()> {
    assert_quiet(host, agent_id)?;
    if source_signature(host, agent_id)? != signature {
        return Err(AgentError::text("error.agent.changedWhileDuplicating"));
    }
    Ok(())
}

async fn copy_of_member(host: &Arc<AgentHost>, source_agent_id: &str, copied: &Agent, member_id: &str) -> AgentResult<Agent> {
    let mut change = serde_json::Map::new();
    if host.member_of_agent(source_agent_id).as_deref() != Some(member_id) && copied.contains_key("additionalFolders") {
        change.insert("additionalFolders".into(), json!([]));
    }
    super::create::give_to_member(host, copied, member_id, change).await
}

/// The copy steps after the store copy: pending, the memories, the marketplace source.
fn complete_copy(
    host: &Arc<AgentHost>,
    source: &Agent,
    source_agent_id: &str,
    operation_id: &str,
    copied: &Agent,
    signature: &str,
) -> AgentResult<Agent> {
    let lifecycle = host.lifecycle();
    let copy_id = crate::store::agent::id(copied).to_string();
    lock(&lifecycle.pending).push(copy_id.clone());
    lock(&lifecycle.pending_operations).insert(copy_id.clone(), (operation_id.to_string(), source_agent_id.to_string()));
    assert_source_unchanged(host, source_agent_id, signature)?;
    host.memories().with(host, |memories| memories.duplicate(source_agent_id, &copy_id)).map_err(memory_failure)?;
    let routines = crate::routine_crud::duplicate(host, source_agent_id, &copy_id)?;
    assert_source_unchanged(host, source_agent_id, signature)?;
    let mut completed = copied.clone();
    if let Some(marketplace) = source.get("marketplaceSource").filter(|marketplace| marketplace.is_object()) {
        let mut marketplace = marketplace.clone();
        // `routineIds.flatMap(id => routines.get(id) ? [copy.id] : [])`.
        let copied_ids: Vec<Value> = marketplace["routineIds"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .filter_map(|id| routines.get(id).map(|copy| json!(copy)))
            .collect();
        marketplace["routineIds"] = json!(copied_ids);
        completed = host.store()?.set_marketplace_source(&copy_id, &marketplace)?;
    }
    assert_source_unchanged(host, source_agent_id, signature)?;
    Ok(completed)
}

/// `DuplicationGate.duplicate(sourceAgentId, operationId)`: the pending copy. The commit lock stays held until
/// [`commit`] (or the copy's delete) when it succeeds.
pub async fn duplicate(
    host: &Arc<AgentHost>,
    source_agent_id: &str,
    operation_id: &str,
    member_id: Option<&str>,
) -> AgentResult<Agent> {
    let lifecycle = host.lifecycle();
    let mut release = Some(Arc::clone(&lifecycle.commit_lock).lock_owned().await);
    let mut copy: Option<Agent> = None;
    let outcome: AgentResult<Agent> = async {
        let source = context::require_known_agent(host, source_agent_id)?;
        if lock(&lifecycle.duplicating).contains(source_agent_id) {
            return Err(AgentError::text("error.agent.duplicationBusy"));
        }
        assert_agent_idle(host, source_agent_id)?;
        let signature = source_signature(host, source_agent_id)?;
        lock(&lifecycle.duplicating).insert(source_agent_id.to_string());
        let copied = host.store()?.duplicate_agent(source_agent_id, operation_id).await?;
        copy = Some(copied.clone());
        let copied = match member_id {
            Some(member_id) => copy_of_member(host, source_agent_id, &copied, member_id).await?,
            None => copied,
        };
        complete_copy(host, &source, source_agent_id, operation_id, &copied, &signature)
    }
    .await;
    let result = match outcome {
        Ok(completed) => {
            let copy_id = crate::store::agent::id(&completed).to_string();
            if let Some(release) = release.take() {
                lock(&lifecycle.pending_releases).insert(copy_id.clone(), release);
            }
            host.store().map(|store| store.get(&copy_id).unwrap_or(completed))
        }
        Err(failure) => match copy {
            None => Err(failure),
            Some(abandoned) => {
                let rollback = removal::delete_agent_data(host, &abandoned).await;
                if rollback.is_ok() {
                    lifecycle.forget_pending(crate::store::agent::id(&abandoned));
                }
                crate::routine_crud::arm(host);
                match rollback {
                    // `new AggregateError([failure.cause, rollback.cause], duplicateCleanupFailed)`.
                    Err(_) => Err(AgentError::text("error.agent.duplicateCleanupFailed")),
                    Ok(()) => Err(failure),
                }
            }
        },
    };
    // `Effect.ensuring`.
    lock(&lifecycle.duplicating).remove(source_agent_id);
    crate::engine_routes::drain::schedule_drain(host, source_agent_id);
    drop(release);
    result
}

/// `DuplicationGate.commit(agentId, layout)`: the store's commit receipt `{ agent, layout }`; the copy is no longer
/// pending and shows in `agents-changed`. The commit lock goes in any case.
pub fn commit(host: &Arc<AgentHost>, agent_id: &str, layout: &Value) -> AgentResult<Value> {
    let lifecycle = host.lifecycle();
    if !lifecycle.is_pending(agent_id) {
        return Err(AgentError::new("This agent duplication is not pending."));
    }
    let Some((operation_id, source_agent_id)) = lock(&lifecycle.pending_operations).get(agent_id).cloned() else {
        return Err(AgentError::new("This agent duplication operation is unavailable."));
    };
    let release = lock(&lifecycle.pending_releases).remove(agent_id);
    let result = host.store()?.commit_agent_duplication(agent_id, &operation_id, &source_agent_id, layout).and_then(|result| {
        lifecycle.forget_pending(agent_id);
        super::emit_agents_changed(host)?;
        let copy_id = result.pointer("/agent/id").and_then(Value::as_str).unwrap_or(agent_id).to_string();
        let has_memories = host
            .memories()
            .with(host, |memories| memories.list_for(&copy_id).map(|list| !list.is_empty()))
            .map_err(memory_failure)?;
        if has_memories {
            host.memories().with(host, |memories| memories.state_changed(&copy_id)).map_err(memory_failure)?;
        }
        crate::routines::state_changed(host, &copy_id);
        crate::routine_crud::arm(host);
        Ok(result)
    });
    drop(release);
    result
}

/// The steps of `duplicateAgentIntoLayout` after the copy: `beforeCommit`, the sidebar place, the commit.
fn place_and_commit(host: &Arc<AgentHost>, source_agent_id: &str, copy_id: &str) -> AgentResult<Value> {
    // `beforeCommit`: `host.copyAgentAccess(sourceAgentId, copyId)` (the team API's shared access).
    if let Some(places) = host.lifecycle().places() {
        places.copy_agent_access(source_agent_id, copy_id);
    }
    let mut ordered = super::sidebar_chat_ids(host)?;
    ordered.push(copy_id.to_string());
    let layout = crate::admin::place_duplicate_after(host, source_agent_id, copy_id, &ordered)?;
    commit(host, copy_id, &layout)
}

/// The payload of `agent:duplicate`: the agent id, or `{ agentId, operationId }` for a request that may come again.
pub struct Request {
    pub agent_id: String,
    pub operation_id: Option<String>,
    pub member_id: Option<String>,
}

pub fn parse(payload: &Value) -> AgentResult<Request> {
    let Some(input) = payload.as_object() else {
        return Ok(Request { agent_id: crate::request::agent_id(payload)?, operation_id: None, member_id: None });
    };
    let operation_id = input.get("operationId").map(|id| require_string(Some(id), "operationId", IDENTIFIER_LIMIT));
    Ok(Request {
        agent_id: require_string(input.get("agentId"), "agentId", IDENTIFIER_LIMIT)?,
        operation_id: operation_id.transpose()?,
        member_id: None,
    })
}

/// `#duplicateAgent(sourceAgentId, operationId)` (`src/main/team-api-server.ts`): the same operation again gives the
/// copy of the first request.
pub async fn duplicate_requested(host: &Arc<AgentHost>, request: &Request) -> AgentResult<Value> {
    let Some(operation_id) = &request.operation_id else {
        return duplicate_as(host, &request.agent_id, &crate::files::random_uuid(), request.member_id.as_deref()).await;
    };
    let _turn = host.lifecycle().duplicate_requests.lock().await;
    match host.store()?.committed_agent_duplication(operation_id, &request.agent_id)? {
        Some(copy) => Ok(json!({ "agent": copy["agent"], "layout": crate::admin::sidebar_layout_snapshot(host)? })),
        None => duplicate_as(host, &request.agent_id, operation_id, request.member_id.as_deref()).await,
    }
}

/// `duplicateAgentIntoLayout(service, sidebarLayout, sourceAgentId, undefined, copyAgentAccess)`: the copy is placed
/// after its source in the sidebar and committed; a failure deletes the copy and its sidebar place again.
pub async fn duplicate_into_layout(host: &Arc<AgentHost>, source_agent_id: &str) -> AgentResult<Value> {
    duplicate_as(host, source_agent_id, &crate::files::random_uuid(), None).await
}

async fn duplicate_as(
    host: &Arc<AgentHost>,
    source_agent_id: &str,
    operation_id: &str,
    member_id: Option<&str>,
) -> AgentResult<Value> {
    let agent = duplicate(host, source_agent_id, operation_id, member_id).await?;
    let copy_id = crate::store::agent::id(&agent).to_string();
    let committed = place_and_commit(host, source_agent_id, &copy_id);
    let Err(failure) = committed else { return committed };
    let deleted = removal::delete_agent(host, &copy_id).await;
    let removed = crate::admin::remove_agent_from_layout(host, &copy_id);
    if deleted.is_err() || removed.is_err() {
        return Err(AgentError::text("error.agent.duplicateCleanupFailed"));
    }
    Err(failure)
}
