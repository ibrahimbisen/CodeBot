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
    pub(crate) async fn enqueue_message(&self, input: &Value) -> Res<Value> {
        let receipt = self.host.mailbox().enqueue(EnqueueInput::from_value(input), Io::Spawn).await.map_err(failed)?;
        // An agent wrote to other agents: a Message trigger of a workflow can listen to them.
        if input.pointer("/sender/kind").and_then(Value::as_str) == Some("agent") && input.get("channelId").is_none_or(Value::is_null) {
            let recipients: Vec<String> = input
                .get("recipientAgentIds")
                .and_then(Value::as_array)
                .map(|ids| ids.iter().filter_map(Value::as_str).map(str::to_owned).collect())
                .unwrap_or_default();
            let message_id = receipt.get("messageId").and_then(Value::as_str).unwrap_or_default();
            let origin = input.get("origin").filter(|origin| origin.is_object());
            if let Some(origin) = origin {
                crate::host::remember_message_origin(message_id, origin);
            }
            self.host.message_received(&recipients, None, message_id, input.get("text").and_then(Value::as_str).unwrap_or_default(), origin);
        }
        Ok(receipt)
    }

    /// `#steerAgentMessage(recipientAgentId, deliveryId, wait: true)`: a message to an agent whose turn runs joins that
    /// turn (`QueueControls.steer`) when the agent steers busy messages, its model steers, and the turn is not a
    /// person's own turn or a quiet one. Else the message waits in the queue; the answer says why.
    pub async fn steer_message(&self, recipient: &str, delivery_id: &str) -> Res<Option<String>> {
        let host = &self.host;
        let Ok(Some(agent)) = host.store().map(|store| store.get(recipient)) else { return Ok(None) };
        let agent = Value::Object(agent);
        if !self.mailbox(|mailbox| mailbox.joins_running_turn(delivery_id)).unwrap_or(false) {
            return Ok(None);
        }
        let task_id = self.mailbox(|mailbox| mailbox.task_id_for_delivery(delivery_id));
        let snapshot = match &task_id {
            None => self.sender_snapshot(recipient, text_of(&agent, "threadId")).ok(),
            Some(task) => {
                let thread = crate::threads::tasks::thread_id(host, task).ok().flatten();
                let working = host
                    .conversation()
                    .with(host, |runtime| runtime.working_task_snapshots(recipient))
                    .unwrap_or_default();
                thread.and_then(|thread| working.into_iter().find(|snapshot| text_of(snapshot, "threadId") == thread))
            }
        };
        let Some(snapshot) = snapshot else { return Ok(None) };
        let Some(turn_id) = snapshot.get("activeTurnId").and_then(Value::as_str).map(str::to_string) else {
            return Ok(None);
        };
        if self.person_turn(recipient, &turn_id, task_id.as_deref())?
            || self.notice_waits_for_quiet_turn(recipient, &turn_id, task_id.as_deref(), delivery_id)?
        {
            return Ok(None);
        }
        if host.delivery().stop_holds(host, recipient, task_id.as_deref(), &turn_id) {
            return Ok(None);
        }
        let mode = match agent.get("busyMessageMode").and_then(Value::as_str) {
            Some(mode) => mode.to_string(),
            None => super::app::call(host, "app:get-busy-message-mode", Value::Null)
                .await
                .ok()
                .and_then(|answer| answer.get("mode").and_then(Value::as_str).map(str::to_string))
                .unwrap_or_else(|| "steer".to_string()),
        };
        let model = crate::engine_routes::drain::model_for_turn(host, recipient, &turn_id)
            .ok()
            .flatten()
            .unwrap_or_else(|| text_of(&agent, "model").to_string());
        let provider = crate::providers::runtime::provider_for_agent(&agent);
        if !crate::queue_steer::agent_steers_turns(&provider, &model, &crate::status::list_models(host)) {
            return Ok(Some("provider-unsupported".into()));
        }
        let public = snapshot.get("threadId").and_then(Value::as_str).unwrap_or_else(|| text_of(&agent, "threadId")).to_string();
        let routine = !public.is_empty()
            && host.conversation().with(host, |runtime| runtime.registry.routine_session(recipient, &public)).ok().flatten().is_some();
        if routine {
            return Ok(Some("routine-run".into()));
        }
        if mode != "steer" {
            return Ok(Some("recipient-queues".into()));
        }
        let input = json!({ "agentId": recipient, "deliveryId": delivery_id, "expectedTurnId": turn_id });
        match crate::queue_steer::steer(host, &input, true).await {
            Ok(()) => Ok(Some("steered".into())),
            Err(failure) => {
                tracing::warn!(agent_id = recipient, error = %failure.message, "A message sent to steer the running turn waits in the queue.");
                let thread = (!public.is_empty()).then_some(public.as_str()).unwrap_or(text_of(&agent, "threadId"));
                let still = self.sender_snapshot(recipient, thread).ok();
                let active = still.as_ref().and_then(|snapshot| snapshot.get("activeTurnId")).and_then(Value::as_str);
                Ok((active == Some(turn_id.as_str())).then(|| "steer-failed".to_string()))
            }
        }
    }

    /// `#turnDeliveries(agentId, turnId, taskId)`.
    fn turn_deliveries(&self, agent_id: &str, turn_id: &str, task_id: Option<&str>) -> Res<Vec<Value>> {
        let linked = self.mailbox(|mailbox| mailbox.find_deliveries_by_turn(agent_id, turn_id)).map_err(failed)?;
        if !linked.is_empty() {
            return Ok(linked);
        }
        self.mailbox(|mailbox| mailbox.starting_deliveries_for_agent(agent_id, Some(task_id))).map_err(failed)
    }

    /// `#personTurn(agentId, turnId, taskId)`.
    fn person_turn(&self, agent_id: &str, turn_id: &str, task_id: Option<&str>) -> Res<bool> {
        let deliveries = self.turn_deliveries(agent_id, turn_id, task_id)?;
        if deliveries.is_empty() {
            return Ok(false);
        }
        for context in &deliveries {
            let delivery = &context["delivery"];
            if delivery.pointer("/sender/kind") != Some(&json!("user")) {
                return Ok(false);
            }
            let member = self.mailbox(|mailbox| mailbox.sender_member(text_of(delivery, "messageId")));
            if let Some(member) = member
                && self.host.services().host().channel_person_is_remote(text_of(&member, "id"))
            {
                return Ok(false);
            }
        }
        Ok(true)
    }

    /// `#noticeWaitsForQuietTurn(agentId, turnId, taskId, deliveryId)`.
    fn notice_waits_for_quiet_turn(&self, agent_id: &str, turn_id: &str, task_id: Option<&str>, delivery_id: &str) -> Res<bool> {
        use codebot_runtime::quiet_runs::{quiet_teammate_delivery, quiet_teammate_turn_delivery};
        let notice = self.mailbox(|mailbox| mailbox.get_delivery(delivery_id)).map_err(failed)?;
        let Some(notice) = notice.map(|context| context["delivery"].clone()) else { return Ok(false) };
        let follows = self.mailbox(|mailbox| mailbox.follows_up_own_answer(&notice));
        if !quiet_teammate_delivery(&notice, follows) {
            return Ok(false);
        }
        let deliveries = self.turn_deliveries(agent_id, turn_id, task_id)?;
        Ok(!deliveries.is_empty()
            && deliveries.iter().all(|context| {
                let delivery = &context["delivery"];
                let answered = self.mailbox(|mailbox| mailbox.has_own_reply_from(text_of(delivery, "id")));
                let follows = self.mailbox(|mailbox| mailbox.follows_up_own_answer(delivery));
                quiet_teammate_turn_delivery(delivery, answered, follows)
            }))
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
        audience_ids: &[String],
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
            "audienceIds": audience_ids,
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
