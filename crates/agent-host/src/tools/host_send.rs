//! The host part of `send_message` and `interrupt_agent`: the mailbox send, the sender's snapshot and its emit, and
//! the stop of a turn that the caller started (`AgentInterruptTool`, `#interruptTurn(..., mayStop)`).
use super::env::Res;
use super::host_env::{HostEnv, failed};
use crate::error::AgentError;
use crate::mailbox::Io;
use crate::mailbox::ops::EnqueueInput;
use codebot_runtime::tools::{ToolError, tool_call_idempotency_key, tool_failure, tool_failure_with, tool_result};
use serde_json::{Map, Value, json};

fn text_of<'a>(value: &'a Value, key: &str) -> &'a str {
    value.get(key).and_then(Value::as_str).unwrap_or_default()
}

/// `sentBy(context, agentId)`.
fn sent_by(context: &Value, agent_id: &str) -> bool {
    let sender = context.pointer("/delivery/sender");
    sender.and_then(|s| s.get("kind")).and_then(Value::as_str) == Some("agent")
        && sender.and_then(|s| s.get("agentId")).and_then(Value::as_str) == Some(agent_id)
}

/// `ownedBy(deliveries, callerAgentId)`.
fn owned_by(deliveries: &[Value], caller: &str) -> bool {
    !deliveries.is_empty() && deliveries.iter().all(|context| sent_by(context, caller))
}

impl HostEnv {
    /// `mailbox.enqueue(input)`: the receipt.
    pub(super) async fn enqueue_message(&self, input: &Value) -> Res<Value> {
        self.host.mailbox().enqueue(EnqueueInput::from_value(input), Io::Spawn).await.map_err(failed)
    }

    /// `hooks.steerAgentMessage(recipientAgentId, deliveryId)`. The Rust host does not steer a running turn yet (see
    /// `delivery::steer_when_busy`): the message waits in the queue and the drain starts it after the turn.
    pub(super) fn steer_message(&self, _recipient: &str, _delivery_id: &str) -> Res<Option<String>> {
        Ok(None)
    }

    /// `conversation.ensureSnapshot(agentId, threadId)`.
    pub(super) fn sender_snapshot(&self, agent_id: &str, thread_id: &str) -> Res<Value> {
        self.host
            .conversation()
            .with(&self.host, |runtime| runtime.ensure_snapshot(agent_id, Some(thread_id)))
            .and_then(|found| found)
            .map_err(ToolError::Failed)
    }

    /// `mailboxSync.syncMailboxMessages(snapshot)` on a copy.
    pub(super) fn synced_snapshot(&self, snapshot: &Value) -> Value {
        let mut synced = snapshot.clone();
        crate::mailbox::sync::sync_mailbox_messages(&self.host, &mut synced);
        synced
    }

    /// `conversation.emitConversation(snapshot)`: the snapshot becomes the live one of its chat, then it is emitted.
    pub(super) fn emit_snapshot(&self, snapshot: &Value) -> Res<()> {
        let agent_id = text_of(snapshot, "agentId").to_string();
        let thread_id = snapshot.get("threadId").and_then(Value::as_str).map(str::to_string);
        let stored = snapshot.clone();
        self.host
            .conversation()
            .with(&self.host, |runtime| {
                let target = crate::conversation::live_target(runtime, &agent_id, thread_id.as_deref());
                runtime.edit_snapshot(&target, |live| *live = stored);
                runtime.emit_conversation(&target, None, None)
            })
            .and_then(|emitted| emitted)
            .map_err(ToolError::Failed)
    }

    /// The part of `AgentInterruptTool.handle` after the checks of the arguments and of the target.
    pub(super) async fn interrupt_agent_tool(
        &self,
        params: &Value,
        agent_id: &str,
        reason: Option<&str>,
        caller: &str,
        requester_ids: &[String],
    ) -> Res<Value> {
        let host = &self.host;
        let starting = || host.mailbox().with(|mailbox| mailbox.starting_delivery_for_agent(agent_id, Some(None)));
        if starting().map_err(failed)?.is_some() {
            if let Some(drained) = crate::engine_routes::drain::task_for(host) {
                drained.await;
            }
        }
        if starting().map_err(failed)?.is_some() {
            return Ok(tool_failure(&crate::texts::text("error.backend.interruptStarting")));
        }

        let cancelled = self.cancel_queued_from(agent_id, caller)?;
        let refuse = |message: String| {
            let mut details = Map::new();
            if cancelled > 0 {
                details.insert("cancelledMessages".into(), json!(cancelled));
            }
            Ok(tool_failure_with(&message, Some(&details)))
        };

        let turn_id = self.active_turn_id(agent_id)?;
        let mut deliveries = Vec::new();
        if let Some(turn_id) = &turn_id {
            deliveries = host.mailbox().with(|mailbox| mailbox.find_deliveries_by_turn(agent_id, turn_id)).map_err(failed)?;
            let execution = self
                .host
                .conversation()
                .with(host, |runtime| {
                    runtime.working_snapshot(agent_id).is_some_and(|snapshot| {
                        snapshot.get("activeTurnId").and_then(Value::as_str) == Some(turn_id.as_str())
                            && runtime.is_execution_thread(snapshot.get("threadId").and_then(Value::as_str))
                    })
                })
                .map_err(ToolError::Failed)?;
            let channels = crate::channels::store::store(host);
            let mut in_channel = false;
            for context in &deliveries {
                let id = context.pointer("/delivery/id").and_then(Value::as_str).unwrap_or_default();
                if channels.assignment_for_delivery(id).map_err(failed)?.is_some() {
                    in_channel = true;
                    break;
                }
            }
            if execution || in_channel {
                return refuse(crate::texts::text("error.backend.useChannelTaskControlsWork"));
            }
            if !owned_by(&deliveries, caller) {
                return refuse(crate::texts::text(if deliveries.iter().any(|context| sent_by(context, caller)) {
                    "error.backend.interruptSharedWork"
                } else {
                    "error.backend.interruptOtherWork"
                }));
            }
            let session = host.store().map_err(failed)?.active_provider_session(agent_id).map_err(failed)?;
            let routine = host
                .conversation()
                .with(host, |runtime| runtime.registry.has_routine_session(agent_id))
                .map_err(ToolError::Failed)?;
            if session.is_none() && !routine {
                return refuse(crate::texts::text("error.backend.interruptNoSession"));
            }
        }

        let Some(turn_id) = turn_id else {
            let (running_tasks, channel_tasks) = host
                .conversation()
                .with(host, |runtime| {
                    (runtime.working_task_snapshots(agent_id).len(), runtime.working_channel_snapshots(agent_id).len())
                })
                .map_err(ToolError::Failed)?;
            let mut result = Map::new();
            result.insert("interruptedTurnId".into(), Value::Null);
            result.insert("cancelledMessages".into(), json!(cancelled));
            if channel_tasks > 0 {
                if running_tasks > 0 {
                    result.insert("runningTasks".into(), json!(running_tasks));
                }
                result.insert("runningChannelTask".into(), json!(true));
                result.insert(
                    "note".into(),
                    json!("This agent still works on a channel task. This tool cannot stop it. Use the task controls in the channel."),
                );
            } else if running_tasks > 0 {
                result.insert("runningTasks".into(), json!(running_tasks));
                result.insert(
                    "note".into(),
                    json!("This agent still runs tasks. This tool cannot stop them. The user can stop a task with Stop in its tab in the agent's chat header."),
                );
            }
            return Ok(tool_result(&Value::Object(result)));
        };

        if !self.stop_owned_turn(agent_id, &turn_id, caller).await.map_err(failed)? {
            return Ok(tool_result(&json!({ "interruptedTurnId": null, "cancelledMessages": cancelled })));
        }
        let message_id = deliveries.first().and_then(|context| context.pointer("/delivery/messageId")).and_then(Value::as_str);
        let mut lines = vec![match message_id {
            Some(id) => format!("I interrupted your turn for my message {id}."),
            None => "I interrupted the turn that you ran for my message.".to_string(),
        }];
        if let Some(reason) = reason {
            lines.push(format!("Reason: {reason}"));
        }
        lines.push(
            "Do not resume that work unless I send you a new request. I do not need a result for it, and I do not need a reply to this notice."
                .to_string(),
        );
        let key = tool_call_idempotency_key(text_of(params, "threadId"), text_of(params, "turnId"), text_of(params, "callId"));
        let notice = json!({
            "sender": { "kind": "agent", "agentId": caller },
            "requesterIds": requester_ids,
            "recipientAgentIds": [agent_id],
            "text": lines.join("\n"),
            "replyToMessageId": null,
            "expectsReply": false,
            "idempotencyKey": key,
        });
        self.enqueue_message(&notice).await?;
        crate::mailbox::sync::emit_queue(host, agent_id);
        host.schedule_drain(agent_id);
        Ok(tool_result(&json!({ "interruptedTurnId": turn_id, "cancelledMessages": cancelled })))
    }

    /// `#activeTurnId(agentId)`.
    fn active_turn_id(&self, agent_id: &str) -> Res<Option<String>> {
        let host = &self.host;
        let from_snapshot = host
            .conversation()
            .with(host, |runtime| {
                runtime
                    .working_snapshot(agent_id)
                    .and_then(|snapshot| snapshot.get("activeTurnId").and_then(Value::as_str).map(str::to_string))
            })
            .map_err(ToolError::Failed)?
            .filter(|turn| !turn.is_empty());
        if from_snapshot.is_some() {
            return Ok(from_snapshot);
        }
        host.mailbox().with(|mailbox| {
            let unresolved = mailbox.unresolved_deliveries().map_err(failed)?;
            Ok(unresolved.iter().find_map(|context| {
                let delivery = context.get("delivery")?;
                let turn = delivery.get("turnId").and_then(Value::as_str).filter(|turn| !turn.is_empty())?;
                let id = delivery.get("id").and_then(Value::as_str)?;
                (delivery.get("recipientAgentId").and_then(Value::as_str) == Some(agent_id)
                    && mailbox.lane_id_for_delivery(id).is_none())
                .then(|| turn.to_string())
            }))
        })
    }

    /// `#cancelQueuedFrom(agentId, callerAgentId)`: the caller's queued messages to the agent (not its quiet replies).
    fn cancel_queued_from(&self, agent_id: &str, caller: &str) -> Res<usize> {
        let host = &self.host;
        let queue = host.mailbox().with(|mailbox| mailbox.list_queue(agent_id)).map_err(failed)?;
        let ids: Vec<String> = queue
            .get("deliveries")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter(|delivery| {
                let sender = delivery.get("sender");
                text_of(delivery, "status") == "queued"
                    && sender.and_then(|s| s.get("kind")).and_then(Value::as_str) == Some("agent")
                    && sender.and_then(|s| s.get("agentId")).and_then(Value::as_str) == Some(caller)
                    && !(delivery.get("replyToMessageId").and_then(Value::as_str).is_some_and(|id| !id.is_empty())
                        && delivery.get("expectsReply") == Some(&Value::Bool(false)))
            })
            .filter_map(|delivery| delivery.get("id").and_then(Value::as_str).map(str::to_string))
            .collect();
        let mut result = Ok(ids.len());
        for id in &ids {
            if let Err(error) = host.mailbox().with(|mailbox| mailbox.cancel_now(agent_id, id)) {
                result = Err(failed(error));
                break;
            }
        }
        if !ids.is_empty() {
            crate::mailbox::sync::emit_queue(host, agent_id);
        }
        result
    }

    /// `#interruptTurn(agentId, turnId, undefined, mayStop)`: the turn stops only while every message of it is the
    /// caller's. False when there is nothing to stop.
    async fn stop_owned_turn(&self, agent_id: &str, turn_id: &str, caller: &str) -> Result<bool, AgentError> {
        let host = &self.host;
        let agent = host.store()?.existing(agent_id)?;
        let client = host
            .providers()
            .require_ready_client_for_agent(&Value::Object(agent.clone()))
            .map_err(AgentError::from)?;
        let snapshot = host
            .conversation()
            .with(host, |runtime| {
                runtime.active_snapshots().into_iter().find(|(id, snapshot)| {
                    id == agent_id && codebot_runtime::snapshot_cache::active_turn_id(snapshot) == Some(turn_id)
                })
            })
            .map_err(AgentError::new)?
            .map(|(_, snapshot)| snapshot);
        let Some(snapshot) = snapshot else { return Ok(false) };
        let deliveries = host.mailbox().with(|mailbox| mailbox.find_deliveries_by_turn(agent_id, turn_id))?;
        if !owned_by(&deliveries, caller) {
            return Ok(false);
        }
        let thread_id = snapshot.get("threadId").and_then(Value::as_str);
        let Some(session) = crate::delivery::running_session(host, &agent, thread_id)? else { return Ok(false) };
        host.images().interrupt(host, agent_id, &session, turn_id);
        crate::delivery::provider_request(host, &client, "turn/interrupt", json!({ "threadId": session, "turnId": turn_id }))
            .await?;
        Ok(true)
    }
}
