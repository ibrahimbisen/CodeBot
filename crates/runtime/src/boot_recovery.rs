//! Boot recovery (`src/backend/agent/boot-recovery.ts`): after a restart or a provider exit, close the turns and deliveries
//! that no live turn owns. Covered: `recoverPersistedTurns`, the orphan registry (`orphanDeliveriesOf`,
//! `orphanDeliveriesOfAgent`, `hasOrphanedOwnChatDelivery`) and `reconcileUnresolvedDeliveries` with the provider history
//! read. Not covered: `backfillProviderHistory` (imports through `provider-history-import`) and the six-hourly thread
//! event compaction; both stay on the TS side.
//!
//! Like the turn loop, everything outside this state goes through [`TurnPorts::call`], named `dep.method` as the recorder
//! (`tools/record-boot-recovery.ts`) logs it. A failed port call is an `Err(PortError)`; a failed history read whose error
//! the provider layer calls unreadable (`LineTooLongError`, a missing Codex rollout or a missing Pi session) carries the text
//! prefix [`UNREADABLE_HISTORY`].
use crate::js_text::js_trim;
use crate::turn_lifecycle::util::{ga, gr, gs, iso, is_agent_answer, messages, messages_mut, set, some_text};
use crate::turn_lifecycle::subagents::{mark_incomplete_media_generation, stop_running_subagents};
use crate::turn_lifecycle::texts::provider_name;
use crate::turn_lifecycle::{PortError, TurnError, TurnPorts};
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};

pub type Res<T> = Result<T, TurnError>;

/// Prefix of a failed history read that must not be tried again (`unreadableHistory(failure)` in TS).
pub const UNREADABLE_HISTORY: &str = "unreadable-history:";

const ANSWER_CUT_OFF: &str = "The agent stopped before it finished its answer, so the answer is not complete. Send the message again.";
const PROVIDER_EXIT_CONTINUES: &str = "The agent stopped before it finished its answer. The agent continues.";
const INTERRUPTED_REASON: &str = "CodeBot restarted before this delivery reached a confirmed terminal state.";
const RECOVERED_TURN_FAILED: &str = "The recovered Codex turn failed.";

fn call(ports: &mut dyn TurnPorts, name: &str, args: &[Value]) -> Res<Value> {
    Ok(ports.call(name, args)?)
}

fn call_bool(ports: &mut dyn TurnPorts, name: &str, args: &[Value]) -> Res<bool> {
    Ok(call(ports, name, args)?.as_bool().unwrap_or(false))
}

fn opt(value: Option<&str>) -> Value {
    value.map_or(Value::Null, |v| json!(v))
}

fn has(set: &[String], id: &str) -> bool {
    set.iter().any(|s| s == id)
}

fn add(set: &mut Vec<String>, id: &str) {
    if !has(set, id) {
        set.push(id.to_string());
    }
}

fn remove(set: &mut Vec<String>, id: &str) -> bool {
    let before = set.len();
    set.retain(|s| s != id);
    set.len() != before
}

fn delivery_of(context: &Value) -> &Value {
    context.get("delivery").unwrap_or(&Value::Null)
}

fn from_person(context: &Value) -> bool {
    !context.is_null() && gs(gr(delivery_of(context), "sender").unwrap_or(&Value::Null), "kind") == Some("user") && context.get("channelId").is_none_or(Value::is_null)
}

fn is_open(status: Option<&str>) -> bool {
    matches!(status, Some("starting" | "running"))
}

/// One recovery target: the agent, its thread and the streaming messages of the turn.
struct Target {
    agent: Value,
    thread_id: String,
    turn_id: Option<String>,
    streaming: Vec<Value>,
}

#[derive(Clone, Default)]
pub struct BootRecovery {
    orphaned: Vec<String>,
    lost: Vec<String>,
    unreadable: HashSet<String>,
    working_folders: HashMap<String, String>,
}

impl BootRecovery {
    pub fn new() -> Self {
        Self::default()
    }

    /// `agentWorkingDirectory(agent)` of each agent; an agent that is not in it works in its own folder.
    pub fn set_working_folders(&mut self, folders: HashMap<String, String>) {
        self.working_folders = folders;
    }

    fn working_directory(&self, agent: &Value) -> String {
        let id = gs(agent, "id").unwrap_or("");
        self.working_folders.get(id).cloned().unwrap_or_else(|| gs(agent, "workspacePath").unwrap_or("").to_string())
    }

    /// The agents plus the execution and task threads that have an own thread id (`threads()`).
    fn threads(&mut self, ports: &mut dyn TurnPorts) -> Res<Vec<Value>> {
        let agents = call(ports, "store.list", &[])?.as_array().cloned().unwrap_or_default();
        let mut out = agents.clone();
        for (hook, kind) in [("hooks.executionThreads", "execution"), ("hooks.taskThreads", "task")] {
            let contexts = call(ports, hook, &[])?.as_array().cloned().unwrap_or_default();
            for context in contexts {
                let Some(agent) = agents.iter().find(|a| gs(a, "id") == gs(&context, "id")) else { continue };
                if gs(agent, "threadId") == gs(&context, "threadId") {
                    continue;
                }
                let (id, thread) = (json!(gs(agent, "id").unwrap_or("")), json!(gs(&context, "threadId").unwrap_or("")));
                match (kind, some_text(gs(&context, "channelId"))) {
                    ("execution", Some(channel)) => call(ports, "conversation.registerChannelThread", &[id, thread.clone(), json!(channel)])?,
                    ("execution", None) => call(ports, "conversation.registerExecutionThread", &[id, thread.clone()])?,
                    _ => call(ports, "conversation.registerTaskThread", &[id, thread.clone()])?,
                };
                let mut moved = agent.clone();
                set(&mut moved, "threadId", thread);
                out.push(moved);
            }
        }
        Ok(out)
    }

    // ------------------------------------------------------------------ orphans

    /// `orphanDeliveriesOf(provider, runsOnOwnProcess)`.
    pub fn orphan_deliveries_of(&mut self, ports: &mut dyn TurnPorts, provider: &str, runs_on_own_process: &dyn Fn(&str) -> bool) -> Res<()> {
        let agents = call(ports, "store.list", &[])?.as_array().cloned().unwrap_or_default();
        let unresolved = call(ports, "mailbox.unresolvedDeliveries", &[])?.as_array().cloned().unwrap_or_default();
        for context in &unresolved {
            let delivery = delivery_of(context);
            let agent = agents.iter().find(|a| gs(a, "id") == gs(delivery, "recipientAgentId"));
            if let Some(agent) = agent
                && gs(agent, "provider") == Some(provider) && !runs_on_own_process(gs(agent, "id").unwrap_or("")) {
                    self.orphan_for_provider_exit(gs(delivery, "id").unwrap_or(""));
                }
        }
        Ok(())
    }

    /// `orphanDeliveriesOfAgent(agentId)`.
    pub fn orphan_deliveries_of_agent(&mut self, ports: &mut dyn TurnPorts, agent_id: &str) -> Res<()> {
        let unresolved = call(ports, "mailbox.unresolvedDeliveries", &[])?.as_array().cloned().unwrap_or_default();
        for context in &unresolved {
            let delivery = delivery_of(context);
            if gs(delivery, "recipientAgentId") == Some(agent_id) {
                self.orphan_for_provider_exit(gs(delivery, "id").unwrap_or(""));
            }
        }
        Ok(())
    }

    fn orphan_for_provider_exit(&mut self, id: &str) {
        if has(&self.orphaned, id) {
            return;
        }
        add(&mut self.orphaned, id);
        add(&mut self.lost, id);
    }

    /// `#inOwnChatOf(delivery, agentId)`.
    fn in_own_chat_of(&self, ports: &mut dyn TurnPorts, delivery: &Value, agent_id: &str) -> Res<bool> {
        Ok(gs(delivery, "recipientAgentId") == Some(agent_id) && call(ports, "mailbox.laneIdForDelivery", &[json!(gs(delivery, "id").unwrap_or(""))])?.is_null())
    }

    /// `#unreadableHistory.has(historyKey)` (`provider:externalSessionId`): the history of that session failed in a
    /// way that the next read fails too; the history backfill of the host skips it as well.
    pub fn history_unreadable(&self, history_key: &str) -> bool {
        self.unreadable.contains(history_key)
    }

    /// `hasOrphanedOwnChatDelivery(agentId)`.
    pub fn has_orphaned_own_chat_delivery(&self, ports: &mut dyn TurnPorts, agent_id: &str) -> Res<bool> {
        for id in &self.orphaned {
            let found = call(ports, "mailbox.getDelivery", &[json!(id)])?;
            let delivery = delivery_of(&found);
            if !delivery.is_null() && is_open(gs(delivery, "status")) && self.in_own_chat_of(ports, delivery, agent_id)? {
                return Ok(true);
            }
        }
        Ok(false)
    }

    // ------------------------------------------------------------------ recoverPersistedTurns

    /// `recoverPersistedTurns()`: marks every delivery orphaned, and closes the turns that the database still shows active.
    pub fn recover_persisted_turns(&mut self, ports: &mut dyn TurnPorts, now: i64) -> Res<()> {
        let unresolved = call(ports, "mailbox.unresolvedDeliveries", &[])?.as_array().cloned().unwrap_or_default();
        for context in &unresolved {
            add(&mut self.orphaned, gs(delivery_of(context), "id").unwrap_or(""));
        }
        let running = call(ports, "store.database.readRunningTurnIds", &[])?;
        for agent in self.threads(ports)? {
            let Some(thread_id) = some_text(gs(&agent, "threadId")) else { continue };
            let agent_id = gs(&agent, "id").unwrap_or("");
            match recover_thread(ports, agent_id, thread_id, &running, now) {
                Err(TurnError::Port(message)) => {
                    call(ports, "hooks.emitError", &[json!("turn_recovery_failed"), json!({ "$error": message }), json!(agent_id)])?;
                }
                result => result?,
            }
        }
        Ok(())
    }

    // ------------------------------------------------------------------ reconcileUnresolvedDeliveries

    /// `reconcileUnresolvedDeliveries(ownChatAgentId?)`.
    pub fn reconcile_unresolved_deliveries(&mut self, ports: &mut dyn TurnPorts, own_chat_agent: Option<&str>, now: i64) -> Res<()> {
        let unresolved = call(ports, "mailbox.unresolvedDeliveries", &[])?.as_array().cloned().unwrap_or_default();
        let ids: Vec<String> = unresolved.iter().map(|c| gs(delivery_of(c), "id").unwrap_or("").to_string()).collect();
        self.orphaned.retain(|id| ids.contains(id));
        self.lost.retain(|id| ids.contains(id));
        let mut starts: Vec<(String, Vec<String>)> = Vec::new();
        for context in &unresolved {
            let delivery = delivery_of(context);
            if gs(delivery, "status") != Some("starting") || some_text(gs(delivery, "turnId")).is_some() {
                continue;
            }
            let lane = lane_of(ports, delivery)?;
            let mut batch = starts.iter().find(|(l, _)| *l == lane).map(|(_, b)| b.clone()).unwrap_or_default();
            add(&mut batch, gs(delivery, "id").unwrap_or(""));
            let lane = lane_of(ports, delivery)?;
            starts.retain(|(l, _)| *l != lane);
            starts.push((lane, batch));
        }
        for context in &unresolved {
            let delivery = delivery_of(context);
            if let Some(own) = own_chat_agent
                && !self.in_own_chat_of(ports, delivery, own)? {
                    continue;
                }
            let id = gs(delivery, "id").unwrap_or("").to_string();
            if !remove(&mut self.orphaned, &id) {
                continue;
            }
            let batch: Option<Vec<String>> = if some_text(gs(delivery, "turnId")).is_some() {
                None
            } else {
                let lane = lane_of(ports, delivery)?;
                starts.iter().find(|(l, _)| *l == lane).map(|(_, b)| b.clone())
            };
            match self.reconcile_orphaned_delivery(ports, delivery, batch.as_deref(), now) {
                Ok(()) => {}
                Err(TurnError::Port(message)) => {
                    add(&mut self.orphaned, &id);
                    call(ports, "hooks.emitError", &[json!("delivery_reconcile_failed"), json!({ "$error": message }), opt(gs(delivery, "recipientAgentId"))])?;
                }
                Err(unsupported) => return Err(unsupported),
            }
        }
        Ok(())
    }

    /// The first part of `#reconcileOrphanedDelivery`: what the provider history says about the delivery. Any failure
    /// means "interrupted".
    fn read_recovered(&mut self, ports: &mut dyn TurnPorts, delivery: &Value, batch: Option<&[String]>) -> Res<(String, Option<String>)> {
        let interrupted = ("interrupted".to_string(), Some(INTERRUPTED_REASON.to_string()));
        let agents = call(ports, "store.list", &[])?.as_array().cloned().unwrap_or_default();
        let agent = agents.into_iter().find(|a| gs(a, "id") == gs(delivery, "recipientAgentId"));
        let client = match &agent {
            Some(agent) => call(ports, "providers.clientForAgent", std::slice::from_ref(agent))?,
            None => Value::Null,
        };
        let hook_thread = call(ports, "hooks.deliveryThreadId", &[json!(gs(delivery, "id").unwrap_or(""))])?;
        let thread_id = hook_thread.as_str().map(str::to_string).or_else(|| agent.as_ref().and_then(|a| gs(a, "threadId")).map(str::to_string));
        let session = match (&agent, &thread_id) {
            (Some(agent), Some(thread)) => call(ports, "store.database.activeProviderSession", &[json!(thread), opt(gs(agent, "provider"))])?,
            _ => Value::Null,
        };
        let (Some(agent), false, false) = (agent, session.is_null(), client.is_null()) else { return Ok(interrupted) };
        let history_key = format!("{}:{}", gs(&session, "provider").unwrap_or(""), gs(&session, "externalSessionId").unwrap_or(""));
        if self.unreadable.contains(&history_key) || client.get("readsHistory") == Some(&json!(false)) {
            return Ok(interrupted);
        }
        let turn = some_text(gs(delivery, "turnId"));
        let request = json!({ "threadId": gs(&session, "externalSessionId").unwrap_or(""), "cwd": self.working_directory(&agent), "items": if turn.is_some() { "none" } else { "full" } });
        let fragments = match ports.call("client.readHistory", &[request]) {
            Ok(fragments) => fragments,
            Err(PortError(message)) => {
                if message.starts_with(UNREADABLE_HISTORY) {
                    self.unreadable.insert(history_key);
                }
                return Ok(interrupted);
            }
        };
        let own_id = gs(delivery, "id").unwrap_or("");
        let mut recovered: Option<(String, Option<String>)> = None;
        for fragment in fragments.as_array().map(Vec::as_slice).unwrap_or(&[]) {
            let by_turn = gs(fragment, "turnId") == gs(delivery, "turnId") && gs(fragment, "turnId").is_some();
            let by_client = ga(fragment, "items").iter().any(|item| {
                gs(item, "type") == Some("userMessage") && some_text(gs(item, "clientId")).is_some_and(|c| c == own_id || batch.is_some_and(|b| b.iter().any(|x| x == c)))
            });
            if by_turn || by_client {
                recovered = Some((gs(fragment, "turnId").unwrap_or("").to_string(), gs(fragment, "status").map(str::to_string)));
                break;
            }
        }
        if let Some((turn_id, _)) = &recovered
            && turn.is_none() && ports.call("mailbox.markRunning", &[json!(own_id), json!(turn_id)]).is_err() {
                return Ok(interrupted);
            }
        Ok(match recovered.and_then(|(_, status)| status).as_deref() {
            Some("completed") => ("completed".to_string(), None),
            Some("failed") => ("failed".to_string(), Some(RECOVERED_TURN_FAILED.to_string())),
            _ => interrupted,
        })
    }

    /// `#personTurnWithoutAnswer`.
    fn person_turn_without_answer(&self, ports: &mut dyn TurnPorts, delivery: &Value, agent_id: &str, thread_id: &str, turn_id: &str, batch: Option<&[String]>) -> Res<bool> {
        let mut found = Vec::new();
        for id in batch.unwrap_or(&[]) {
            found.push(call(ports, "mailbox.getDelivery", &[json!(id)])?);
        }
        let own = call(ports, "mailbox.getDelivery", &[json!(gs(delivery, "id").unwrap_or(""))])?;
        if !from_person(&own) {
            return Ok(false);
        }
        let by_turn = call(ports, "mailbox.findDeliveriesByTurn", &[json!(agent_id), json!(turn_id)])?;
        if !by_turn.as_array().map(Vec::as_slice).unwrap_or(&[]).iter().all(from_person) {
            return Ok(false);
        }
        if !found.iter().all(|c| !is_open(gs(delivery_of(c), "status")) || from_person(c)) {
            return Ok(false);
        }
        let snapshot = call(ports, "conversation.ensureSnapshot", &[json!(agent_id), json!(thread_id)])?;
        Ok(!messages(&snapshot).iter().any(|m| gs(m, "turnId") == Some(turn_id) && is_agent_answer(m)))
    }

    /// `#reconcileOrphanedDelivery(delivery, batchIds)`.
    fn reconcile_orphaned_delivery(&mut self, ports: &mut dyn TurnPorts, delivery: &Value, batch: Option<&[String]>, now: i64) -> Res<()> {
        let delivery_id = gs(delivery, "id").unwrap_or("").to_string();
        let recipient = gs(delivery, "recipientAgentId").unwrap_or("").to_string();
        let recovered = match self.read_recovered(ports, delivery, batch) {
            Ok(found) => found,
            Err(TurnError::Port(_)) => ("interrupted".to_string(), Some(INTERRUPTED_REASON.to_string())),
            Err(other) => return Err(other),
        };
        // the target: agent, thread, turn and the streaming messages of the turn
        let agents = call(ports, "store.list", &[])?.as_array().cloned().unwrap_or_default();
        let agent = agents.into_iter().find(|a| gs(a, "id") == Some(recipient.as_str()));
        let hook_thread = call(ports, "hooks.deliveryThreadId", &[json!(delivery_id)])?;
        let thread = hook_thread.as_str().map(str::to_string).or_else(|| agent.as_ref().and_then(|a| gs(a, "threadId")).map(str::to_string));
        let target = match (agent, thread) {
            (Some(agent), Some(thread_id)) => {
                let agent_id = gs(&agent, "id").unwrap_or("").to_string();
                let turn_id = match some_text(gs(delivery, "turnId")) {
                    Some(t) => Some(t.to_string()),
                    None => some_text(gs(&call(ports, "store.database.readConversationRuntime", &[json!(agent_id), json!(thread_id)])?, "activeTurnId")).map(str::to_string),
                };
                let rows = call(ports, "store.database.readConversationRecoveryMessages", &[json!(agent_id), json!(thread_id), opt(turn_id.as_deref())])?;
                let streaming: Vec<Value> = rows.as_array().map(Vec::as_slice).unwrap_or(&[]).iter().filter(|m| gs(m, "turnId") == turn_id.as_deref() && gs(m, "status") == Some("streaming")).cloned().collect();
                Some(Target { agent, thread_id, turn_id, streaming })
            }
            _ => None,
        };
        let (mut terminal, mut reason) = recovered;
        let cut = terminal == "interrupted" && target.as_ref().is_some_and(|t| t.streaming.iter().any(|m| gs(m, "author") == Some("assistant") && !js_trim(gs(m, "text").unwrap_or("")).is_empty()));
        let stopped_before_answer: Option<String> = match &target {
            Some(t) if !cut && terminal == "interrupted" && has(&self.lost, &delivery_id) && t.turn_id.is_some() && Some(t.thread_id.as_str()) == gs(&t.agent, "threadId") => {
                let agent_id = gs(&t.agent, "id").unwrap_or("").to_string();
                if self.person_turn_without_answer(ports, delivery, &agent_id, &t.thread_id, t.turn_id.as_deref().unwrap_or(""), batch)? {
                    let name = provider_name(gs(&t.agent, "provider").unwrap_or(""));
                    Some(format!("{name} stopped before it answered. Send the message again."))
                } else {
                    None
                }
            }
            _ => None,
        };
        let ended = cut || stopped_before_answer.is_some();
        let own_chat = target.as_ref().filter(|t| ended && Some(t.thread_id.as_str()) == gs(&t.agent, "threadId"));
        let mut delivery_ids: Vec<String> = vec![delivery_id.clone()];
        if let (true, Some(t), Some(turn)) = (ended, &target, target.as_ref().and_then(|t| t.turn_id.as_deref())) {
            let agent_id = gs(&t.agent, "id").unwrap_or("");
            for context in call(ports, "mailbox.findDeliveriesByTurn", &[json!(agent_id), json!(turn)])?.as_array().map(Vec::as_slice).unwrap_or(&[]) {
                add(&mut delivery_ids, gs(delivery_of(context), "id").unwrap_or(""));
            }
            for id in batch.unwrap_or(&[]) {
                let status = call(ports, "mailbox.getDelivery", &[json!(id)])?;
                if is_open(gs(delivery_of(&status), "status")) {
                    add(&mut delivery_ids, id);
                }
            }
        }
        let mut continuation = Value::Null;
        if let (true, Some(chat)) = (cut, own_chat)
            && let Some(turn) = chat.turn_id.as_deref() {
                let agent_id = gs(&chat.agent, "id").unwrap_or("").to_string();
                if call_bool(ports, "hooks.continuesAfterProviderExit", &[json!(agent_id), json!(turn), json!(delivery_ids)])? {
                    let snapshot = call(ports, "conversation.ensureSnapshot", &[json!(agent_id), json!(chat.thread_id)])?;
                    let list = messages(&snapshot);
                    let plan_id = format!("{turn}:plan");
                    let plan = list.iter().find(|m| gs(m, "id") == Some(plan_id.as_str())).and_then(|m| m.get("plan")).filter(|p| !p.is_null()).cloned().unwrap_or(Value::Null);
                    let earlier = list.iter().rev().find(|m| gs(m, "itemType") == Some("plan") && gs(m, "turnId") != Some(turn)).and_then(|m| m.get("plan")).filter(|p| !p.is_null()).cloned().unwrap_or(Value::Null);
                    continuation = call(ports, "planContinuation.afterProviderExit", &[json!({ "agentId": agent_id, "taskId": null, "deliveryIds": delivery_ids, "plan": plan, "earlierPlan": earlier })])?;
                }
            }
        let continues = !continuation.is_null();
        if cut && !continues {
            terminal = "failed".to_string();
            reason = Some(ANSWER_CUT_OFF.to_string());
        } else if let Some(text) = &stopped_before_answer {
            terminal = "failed".to_string();
            reason = Some(text.clone());
        }
        let mut retries: Vec<String> = Vec::new();
        for id in &delivery_ids {
            if call(ports, "hooks.retriesAfterRestart", &[json!(id)])? == json!(true) {
                retries.push(id.clone());
            }
        }
        let own_turn = own_chat.and_then(|c| c.turn_id.clone());
        let mut requeued: Vec<String> = Vec::new();
        for id in &delivery_ids {
            if let (true, Some(turn)) = (continues, &own_turn) {
                call(ports, "mailbox.requeueForPlan", &[json!(id), json!(turn)])?;
            } else if terminal == "interrupted" && target.is_some() && call_bool(ports, "mailbox.requeueAfterRestart", &[json!(id), json!(has(&retries, id))])? {
                requeued.push(id.clone());
            } else {
                call(ports, "mailbox.markTerminal", &[json!(id), json!(terminal), opt(reason.as_deref())])?;
            }
            if *id != delivery_id {
                remove(&mut self.orphaned, id);
            }
            remove(&mut self.lost, id);
        }
        if !continues {
            for id in &delivery_ids {
                if has(&requeued, id) {
                    continue;
                }
                let requester = match ports.call("mailbox.answerFailedRequest", &[json!(id), Value::Null, Value::Null, json!(true), Value::Null]) {
                    Ok(v) => v,
                    Err(PortError(message)) => {
                        call(ports, "hooks.emitError", &[json!("failed_request_answer_failed"), json!({ "$error": message }), json!(recipient)])?;
                        Value::Null
                    }
                };
                if let Some(requester) = requester.as_str().filter(|r| !r.is_empty()) {
                    call(ports, "mailboxSync.emitQueue", &[json!(requester)])?;
                }
            }
        }
        if let (Some(chat), false) = (own_chat, continues) {
            let agent_id = gs(&chat.agent, "id").unwrap_or("").to_string();
            call(ports, "hooks.emitError", &[json!("agent_error"), opt(reason.as_deref()), json!(agent_id)])?;
            if let Some(turn) = &chat.turn_id {
                call(ports, "hooks.turnFailed", &[json!(agent_id), json!(turn)])?;
            }
        }
        if let Some(t) = &target {
            let agent_id = gs(&t.agent, "id").unwrap_or("").to_string();
            let mut changed: Vec<Value> = Vec::new();
            for message in &t.streaming {
                let mut copy = message.clone();
                set(&mut copy, "status", json!(terminal));
                mark_incomplete_media_generation(&mut copy, &terminal);
                changed.push(copy);
            }
            let line = if continues {
                let line = json!({ "id": format!("{}:plan-continuation", t.turn_id.as_deref().unwrap_or("")), "author": "system", "source": "system", "status": "completed", "createdAt": iso(now), "itemType": "plan-continuation", "text": PROVIDER_EXIT_CONTINUES });
                changed.push(line.clone());
                Some(line)
            } else {
                None
            };
            let revision = call(
                ports,
                "store.database.persistConversationChanges",
                &[json!({ "agentId": agent_id, "threadId": t.thread_id, "activeTurnId": null, "changedMessages": changed, "eventType": "turn.reconciled-after-restart", "detail": { "turnId": opt(gs(delivery, "turnId")), "status": terminal } })],
            )?;
            let mut snapshot = call(ports, "conversation.ensureSnapshot", &[json!(agent_id), json!(t.thread_id)])?;
            replace_changed(&mut snapshot, &changed);
            if let Some(line) = line {
                messages_mut(&mut snapshot).push(line);
            }
            set(&mut snapshot, "activeTurnId", Value::Null);
            set(&mut snapshot, "revision", revision);
            call(ports, "conversation.setSnapshot", &[json!(agent_id), snapshot.clone()])?;
            call(ports, "conversation.publishConversation", &[snapshot, Value::Null])?;
        }
        call(ports, "mailboxSync.emitQueue", &[json!(recipient)])?;
        if !continues {
            for id in &delivery_ids {
                if !has(&requeued, id) {
                    call(ports, "hooks.deliverySettled", &[json!(id), json!(terminal)])?;
                }
            }
        }
        Ok(())
    }
}

/// Closes the turn of one chat that the database still shows active. An error stays in this chat: the others go on.
fn recover_thread(ports: &mut dyn TurnPorts, agent_id: &str, thread_id: &str, running: &Value, now: i64) -> Res<()> {
    let runtime = call(ports, "store.database.readConversationRuntime", &[json!(agent_id), json!(thread_id)])?;
    let turn_id = some_text(gs(&runtime, "activeTurnId")).map(str::to_string);
    let stale = ga(running, thread_id).iter().filter(|t| t.as_str() != turn_id.as_deref()).count();
    let rows = call(ports, "store.database.readConversationRecoveryMessages", &[json!(agent_id), json!(thread_id), opt(turn_id.as_deref())])?;
    let mut changed_messages: Vec<Value> = Vec::new();
    for message in rows.as_array().map(Vec::as_slice).unwrap_or(&[]) {
        let mut changed = message.clone();
        let question = gr(&changed, "questionPrompt");
        if question.is_some_and(|q| q.get("resolution").is_some_and(Value::is_null)) {
            if let Some(prompt) = changed.get_mut("questionPrompt") {
                set(prompt, "resolution", json!({ "status": "expired" }));
            }
            if gs(gr(gr(&changed, "uiBlock").unwrap_or(&Value::Null), "state").unwrap_or(&Value::Null), "status") == Some("pending")
                && let Some(block) = changed.get_mut("uiBlock") {
                    set(block, "state", json!({ "status": "expired" }));
                }
        }
        if turn_id.is_some() && gs(&changed, "turnId") == turn_id.as_deref() && gs(&changed, "status") == Some("streaming") {
            set(&mut changed, "status", json!("interrupted"));
            mark_incomplete_media_generation(&mut changed, "interrupted");
        }
        let stopped = match changed.get_mut("subagents").and_then(Value::as_array_mut) {
            Some(subagents) => stop_running_subagents(Some(subagents), &iso(now), true, &[]),
            None => false,
        };
        let expired = gs(gr(gr(&changed, "questionPrompt").unwrap_or(&Value::Null), "resolution").unwrap_or(&Value::Null), "status") == Some("expired");
        if stopped || expired || gs(&changed, "status") == Some("interrupted") {
            changed_messages.push(changed);
        }
    }
    if turn_id.is_none() && changed_messages.is_empty() && stale == 0 {
        return Ok(());
    }
    let revision = call(
        ports,
        "store.database.persistConversationChanges",
        &[json!({ "agentId": agent_id, "threadId": thread_id, "activeTurnId": null, "changedMessages": changed_messages, "eventType": "turn.interrupted-by-restart", "detail": { "turnId": opt(turn_id.as_deref()) } })],
    )?;
    let mut snapshot = call(ports, "conversation.ensureSnapshot", &[json!(agent_id), json!(thread_id)])?;
    replace_changed(&mut snapshot, &changed_messages);
    set(&mut snapshot, "activeTurnId", Value::Null);
    set(&mut snapshot, "revision", revision);
    call(ports, "conversation.setSnapshot", &[json!(agent_id), snapshot])?;
    Ok(())
}

/// `${delivery.recipientAgentId}\0${laneIdForDelivery(delivery.id) ?? ""}`.
fn lane_of(ports: &mut dyn TurnPorts, delivery: &Value) -> Res<String> {
    let lane = call(ports, "mailbox.laneIdForDelivery", &[json!(gs(delivery, "id").unwrap_or(""))])?;
    Ok(format!("{}\u{0}{}", gs(delivery, "recipientAgentId").unwrap_or(""), lane.as_str().unwrap_or("")))
}

/// `snapshot.messages = snapshot.messages.map((m) => changedById.get(m.id) ?? m)`.
fn replace_changed(snapshot: &mut Value, changed: &[Value]) {
    for message in messages_mut(snapshot) {
        if let Some(replacement) = changed.iter().find(|c| gs(c, "id") == gs(message, "id")) {
            *message = replacement.clone();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn registry_keeps_insertion_order_and_sets() {
        let mut ids = vec![];
        add(&mut ids, "b");
        add(&mut ids, "a");
        add(&mut ids, "b");
        assert_eq!(ids, ["b", "a"]);
        assert!(remove(&mut ids, "b"));
        assert!(!remove(&mut ids, "b"));
    }

    #[derive(Default)]
    struct BrokenChat {
        written: Vec<Value>,
        errors: Vec<Value>,
    }

    impl TurnPorts for BrokenChat {
        fn call(&mut self, name: &str, args: &[Value]) -> crate::turn_lifecycle::PortResult {
            Ok(match name {
                "store.list" => json!([{ "id": "a1", "threadId": "t1" }, { "id": "a2", "threadId": "t2" }]),
                "store.database.readConversationRuntime" if args[0] == "a1" => return Err(PortError("broken".into())),
                "store.database.readConversationRuntime" => json!({ "activeTurnId": "turn" }),
                "store.database.persistConversationChanges" => {
                    self.written.push(args[0]["threadId"].clone());
                    json!(1)
                }
                "conversation.ensureSnapshot" => json!({ "messages": [] }),
                "hooks.emitError" => {
                    self.errors.push(json!(args));
                    Value::Null
                }
                _ => Value::Null,
            })
        }

        fn put_snapshot(&mut self, _agent_id: &str, _thread_id: &str, _snapshot: &Value) {}
    }

    #[test]
    fn a_chat_that_cannot_be_read_does_not_stop_the_others() {
        let mut ports = BrokenChat::default();
        BootRecovery::new().recover_persisted_turns(&mut ports, 0).unwrap();
        assert_eq!(ports.written, [json!("t2")]);
        assert_eq!(ports.errors, [json!(["turn_recovery_failed", { "$error": "broken" }, "a1"])]);
    }

    #[test]
    fn people_are_user_deliveries_without_a_channel() {
        assert!(from_person(&json!({"delivery": {"sender": {"kind": "user"}}})));
        assert!(!from_person(&json!({"delivery": {"sender": {"kind": "user"}}, "channelId": "c"})));
        assert!(!from_person(&json!({"delivery": {"sender": {"kind": "agent"}}})));
        assert!(!from_person(&Value::Null));
    }
}
