//! Ending turns outside the normal `turn/completed` path (`src/backend/agent/turn-lifecycle.ts`): `interruptTurnsOf`,
//! `settleOrphanedTurn`, and the requeue helpers of `#completeTurn` (`#requeueTurn`, `#retryRefusedTurn`,
//! `#backgroundWork`, `#requestsBehindTurn`, `#countSessionFailure`, `#dropSafetyBlockedTurn`, `#showKeptSafetyBlock`).
use super::complete::{delivery_id, delivery_of, has_channel, is_empty_attempt_text, join_steps, sender_agent, sender_kind, unique};
use super::notify::sync_call;
use super::subagents::{mark_incomplete_media_generation, normalize_completion_status, stop_running_subagents};
use super::texts::safety_block_text;
use super::util::{ga, gs, iso, messages, messages_mut, set};
use super::{ENDED_TURN_LIMIT, REQUEST_SEARCH_TURN_LIMIT, Res, RunningTurn, SourceInfo, TurnError, TurnLifecycle, TurnPorts, call, call_bool};
use crate::thread_registry::OrderedMap;
use serde_json::{Value, json};

const SESSION_FAILURE_LIMIT: i64 = 2;
const SAFETY_BLOCK_REVERT_TIMEOUT_MS: i64 = 10_000;

/// What runs after a completion that waited for its finish check has ended.
#[derive(Debug, Clone, PartialEq)]
pub enum After {
    Nothing,
    /// The rest of an `interruptTurnsOf` loop.
    Interrupt { client_id: String, keep_recoverable: bool, ended_children: Vec<String> },
}

impl TurnLifecycle {
    /// `interruptTurnsOf(client, { keepRecoverable })`: the client of these turns is gone. When a completion waits for its
    /// finish check, the loop goes on after the check ended (see [`TurnLifecycle::finish_check_done`]).
    pub fn interrupt_turns_of(&mut self, ports: &mut dyn TurnPorts, client_id: &str, keep_recoverable: bool, now: i64) -> Res<()> {
        self.now = now;
        let ended_children: Vec<String> = self.codex_child_turns.iter().filter(|(_, (_, client))| client.id == client_id).map(|(t, _)| t.to_string()).collect();
        for thread in &ended_children {
            self.codex_child_turns.delete(thread);
        }
        let lost: Vec<(String, String)> = self.waiting_threads.iter().filter(|(_, w)| w.client.id == client_id).map(|(t, w)| (t.to_string(), w.agent_id.clone())).collect();
        for (thread, agent) in &lost {
            self.lose_background_work(ports, thread, agent, None)?;
        }
        if !lost.is_empty() {
            call(ports, "hooks.emitRuntimeSnapshot", &[])?;
        }
        self.continue_interrupt(ports, client_id, keep_recoverable, ended_children)
    }

    fn continue_interrupt(&mut self, ports: &mut dyn TurnPorts, client_id: &str, keep_recoverable: bool, ended_children: Vec<String>) -> Res<()> {
        loop {
            let Some((turn_id, turn)) = self.running_turns.iter().find(|(_, t)| t.client.id == client_id).map(|(k, t)| (k.to_string(), t.clone())) else { break };
            self.running_turns.delete(&turn_id);
            self.turn_retries.delete(&turn_id);
            self.capacity_notices.remove(&turn_id);
            self.retry_notices.remove(&turn_id);
            let compaction_failure = self.compaction_failures.get(&turn_id).cloned();
            self.compaction_failures.delete(&turn_id);
            let quiet_stop = self.quiet_stops.contains(&turn_id) && !self.turn_errors.has(&turn_id);
            self.clear_quiet_end(ports, &turn_id)?;
            if keep_recoverable && !call_bool(ports, "conversation.isRoutineSession", &[json!(turn.thread_id)])? && self.has_live_delivery(ports, &turn.agent_id, &turn_id)? {
                self.traces.drop_turn(&turn_id);
                self.no_update_steps.delete(&turn_id);
                call(ports, "instructions.dropTurn", &[json!(turn.agent_id), json!(turn_id)])?;
                let public = self.public_thread_id(ports, &turn.agent_id, &turn.thread_id)?;
                call(ports, "browser.endControl", &[json!(public), json!(turn_id)])?;
                let failover = self.failover_turns.get(&turn_id).cloned();
                self.failover_turns.delete(&turn_id);
                if let Some(held) = failover.as_ref().or(compaction_failure.as_ref()) {
                    self.show_failover_error(ports, &turn.agent_id, &turn.thread_id, held, false)?;
                }
                self.show_kept_safety_block(ports, &turn.agent_id, &turn_id)?;
                continue;
            }
            call(ports, "attention.clearForTurn", &[json!(turn.thread_id), json!(turn_id), json!(false)])?;
            if self.observed_compactions.get(&turn.thread_id).map(String::as_str) == Some(turn_id.as_str()) {
                self.observed_compactions.delete(&turn.thread_id);
                self.clear_compaction_deadline(ports, &turn.thread_id)?;
            }
            call(ports, "compaction.abandonCompaction", &[json!(turn.thread_id)])?;
            self.keep_turn_timing(&turn_id, &turn);
            let after = After::Interrupt { client_id: client_id.to_string(), keep_recoverable, ended_children: ended_children.clone() };
            let result = self.complete_turn_then(ports, &turn.agent_id, &turn.thread_id, &turn_id, if quiet_stop { "completed" } else { "interrupted" }, after);
            if self.pending_checks.has(&turn_id) {
                // The loop goes on when the finish check of this turn ended.
                return Ok(());
            }
            self.report_completion_failure(ports, &turn.agent_id, result)?;
        }
        for child in ended_children {
            self.end_codex_child_turn(ports, &child, Some("interrupted"))?;
        }
        Ok(())
    }

    fn has_live_delivery(&mut self, ports: &mut dyn TurnPorts, agent_id: &str, turn_id: &str) -> Res<bool> {
        let deliveries = self.deliveries_of_turn(ports, agent_id, turn_id)?;
        Ok(deliveries.iter().any(|d| matches!(gs(delivery_of(d), "status"), Some("starting" | "running"))))
    }

    /// Runs what waited for a completion.
    pub(crate) fn run_after(&mut self, ports: &mut dyn TurnPorts, after: After) -> Res<()> {
        match after {
            After::Nothing => Ok(()),
            After::Interrupt { client_id, keep_recoverable, ended_children } => self.continue_interrupt(ports, &client_id, keep_recoverable, ended_children),
        }
    }

    /// `settleOrphanedTurn(agentId, threadId, turnId, terminal)`: ends a turn whose provider will not report its end.
    pub fn settle_orphaned_turn(&mut self, ports: &mut dyn TurnPorts, agent_id: &str, thread_id: Option<&str>, turn_id: &str, terminal: &str, now: i64) -> Res<()> {
        self.now = now;
        let running = self.running_turns.get(turn_id).cloned();
        let running_thread = running.as_ref().map(|r| r.thread_id.clone()).or_else(|| thread_id.map(str::to_string));
        if let Some(running) = &running {
            self.keep_turn_timing(turn_id, running);
        }
        self.show_kept_safety_block(ports, agent_id, turn_id)?;
        self.running_turns.delete(turn_id);
        self.turn_retries.delete(turn_id);
        self.capacity_notices.remove(turn_id);
        self.retry_notices.remove(turn_id);
        self.reported_failures.delete(turn_id);
        self.quiet_empty_answers.remove(turn_id);
        self.clear_quiet_end(ports, turn_id)?;
        self.mark_ended(turn_id);
        call(ports, "instructions.dropTurn", &[json!(agent_id), json!(turn_id)])?;
        let trace = self.traces.take(turn_id, &iso(self.now));
        self.no_update_steps.delete(turn_id);
        let deliveries = match self.deliveries_of_turn(ports, agent_id, turn_id) {
            Ok(found) => found,
            Err(e) => {
                self.report_settle_failure(ports, agent_id, e)?;
                Vec::new()
            }
        };
        for context in &deliveries {
            if let Err(e) = call(ports, "mailbox.markTerminal", &[json!(delivery_id(context)), json!(terminal), Value::Null]) {
                self.report_settle_failure(ports, agent_id, e)?;
            }
        }
        if let Err(e) = self.close_orphaned_snapshot(ports, agent_id, thread_id, turn_id, terminal, trace.as_ref(), &deliveries) {
            self.report_settle_failure(ports, agent_id, e)?;
        }
        let owned: Vec<String> = self.item_turns.iter().filter(|(_, t)| t.as_str() == turn_id).map(|(k, _)| k.to_string()).collect();
        for id in owned {
            self.item_turns.delete(&id);
        }
        if let Some(thread) = running_thread
            && call_bool(ports, "conversation.isRoutineSession", &[json!(thread)])? {
                let archive = !self.subagents_work(agent_id, turn_id);
                ports.call_forked("hooks.closeRoutineSession", &[json!(thread), json!(archive)]);
            }
        if let Err(e) = call(ports, "mailboxSync.emitQueue", &[json!(agent_id)]) {
            self.report_settle_failure(ports, agent_id, e)?;
        }
        let drains = (|| -> Res<()> {
            for context in &deliveries {
                let delivery = delivery_of(context);
                if sender_kind(delivery) == "agent" {
                    call(ports, "hooks.scheduleDrain", &[json!(sender_agent(delivery).unwrap_or(""))])?;
                }
            }
            call(ports, "hooks.scheduleDrain", &[json!(agent_id)])?;
            Ok(())
        })();
        if let Err(e) = drains {
            self.report_settle_failure(ports, agent_id, e)?;
        }
        Ok(())
    }

    fn report_settle_failure(&mut self, ports: &mut dyn TurnPorts, agent_id: &str, failure: TurnError) -> Res<()> {
        match failure {
            TurnError::Port(message) => {
                call(ports, "hooks.emitError", &[json!("turn_completion_failed"), json!({ "$error": message }), json!(agent_id)])?;
                Ok(())
            }
            other => Err(other),
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn close_orphaned_snapshot(&mut self, ports: &mut dyn TurnPorts, agent_id: &str, thread_id: Option<&str>, turn_id: &str, terminal: &str, trace: Option<&Value>, deliveries: &[Value]) -> Res<()> {
        let owner = call(ports, "conversation.snapshotWithTurn", &[json!(agent_id), json!(turn_id)])?;
        if owner.is_null() && deliveries.is_empty() {
            let Some(thread) = thread_id else { return Ok(()) };
            let public = self.public_thread_id(ports, agent_id, thread)?;
            let active = call(ports, "store.database.readActiveTurnId", &[json!(agent_id), json!(public)])?;
            if active.as_str() != Some(turn_id) {
                return Ok(());
            }
        }
        let snapshot = if owner.is_null() { call(ports, "conversation.ensureSnapshot", &[json!(agent_id), thread_id.map_or(Value::Null, |t| json!(t))])? } else { owner };
        let Some(public) = gs(&snapshot, "threadId").filter(|t| !t.is_empty()).map(str::to_string) else { return Ok(()) };
        let mut closed = snapshot;
        let mut changed: Vec<String> = Vec::new();
        let status = normalize_completion_status(terminal);
        let now = iso(self.now);
        let count = messages(&closed).len();
        for at in 0..count {
            let message = &messages(&closed)[at];
            if gs(message, "status") != Some("streaming") {
                continue;
            }
            let id = gs(message, "id").unwrap_or("").to_string();
            if gs(message, "turnId") != Some(turn_id) && self.item_turns.get(&id).map(String::as_str) != Some(turn_id) {
                continue;
            }
            let message = &mut messages_mut(&mut closed)[at];
            let has_subagents = message.get("subagents").is_some_and(|s| !s.is_null());
            if let Some(list) = message.get_mut("subagents").and_then(Value::as_array_mut) {
                stop_running_subagents(Some(list), &now, false, &[]);
            }
            if has_subagents {
                let list: Vec<Value> = ga(message, "subagents").to_vec();
                if self.track_subagents(agent_id, turn_id, Some(&public), Some(&list)) {
                    call(ports, "hooks.emitRuntimeSnapshot", &[])?;
                }
            }
            let message = &mut messages_mut(&mut closed)[at];
            set(message, "status", json!(status));
            mark_incomplete_media_generation(message, status);
            if !changed.contains(&id) {
                changed.push(id);
            }
        }
        for context in deliveries {
            let id = delivery_id(context).to_string();
            sync_call(ports, "mailboxSync.syncDeliveryMessage", &mut closed, &[json!(id)])?;
            if !changed.contains(&id) {
                changed.push(id);
            }
        }
        if let Some(trace) = trace
            && let Some(at) = self.attach_trace(ports, &mut closed, agent_id, turn_id, trace)? {
                let id = gs(&messages(&closed)[at], "id").unwrap_or("").to_string();
                if !changed.contains(&id) {
                    changed.push(id);
                }
            }
        if gs(&closed, "activeTurnId") == Some(turn_id) {
            set(&mut closed, "activeTurnId", Value::Null);
        }
        let changed_messages: Vec<Value> = messages(&closed).iter().filter(|m| gs(m, "id").is_some_and(|id| changed.iter().any(|c| c == id))).cloned().collect();
        let revision = call(
            ports,
            "store.database.persistConversationChanges",
            &[json!({
                "agentId": agent_id,
                "threadId": public,
                "activeTurnId": closed.get("activeTurnId").cloned().unwrap_or(Value::Null),
                "changedMessages": changed_messages,
                "eventType": "turn.completed",
                "detail": { "turnId": turn_id, "status": terminal },
            })],
        )?;
        set(&mut closed, "revision", revision);
        call(ports, "conversation.setSnapshot", &[json!(agent_id), closed.clone()])?;
        ports.put_snapshot(agent_id, &public, &closed);
        call(ports, "conversation.publishConversation", &[closed])?;
        let origin = deliveries.first().map(|d| sender_kind(delivery_of(d)).to_string()).filter(|k| !k.is_empty()).unwrap_or_else(|| "unknown".to_string());
        call(ports, "hooks.emit", &[json!({ "type": "turn-completed", "agentId": agent_id, "threadId": public, "turnId": turn_id, "status": terminal, "origin": origin })])?;
        Ok(())
    }

    /// `#countSessionFailure(running, threadId, status, count)`: whether an Antigravity session failed often enough to
    /// be dropped.
    pub(crate) fn count_session_failure(&mut self, running: &RunningTurn, thread_id: &str, status: &str, count: bool) -> bool {
        if running.client.provider != "antigravity" {
            return false;
        }
        if status == "completed" {
            self.session_failures.delete(thread_id);
        }
        if status != "failed" || !count {
            return false;
        }
        let failures = self.session_failures.get(thread_id).copied().unwrap_or(0) + 1;
        if failures >= SESSION_FAILURE_LIMIT {
            self.session_failures.delete(thread_id);
            return true;
        }
        self.session_failures.set(thread_id, failures);
        if self.session_failures.iter().count() > ENDED_TURN_LIMIT {
            let oldest = self.session_failures.iter().next().map(|(k, _)| k.to_string());
            if let Some(oldest) = oldest {
                self.session_failures.delete(&oldest);
            }
        }
        false
    }

    /// `#dropSafetyBlockedTurn(client, threadId, turnId, reason)`: asks Codex to drop the blocked turn and answers the
    /// text to show.
    pub(crate) fn drop_safety_blocked_turn(&mut self, ports: &mut dyn TurnPorts, client: Option<&SourceInfo>, thread_id: &str, turn_id: &str, reason: &str) -> Res<String> {
        let dropped = match client {
            Some(client) => ports.call("client.request", &[client.arg(), json!("thread/revert"), json!({ "threadId": thread_id, "beforeTurnId": turn_id }), json!(SAFETY_BLOCK_REVERT_TIMEOUT_MS)]).is_ok(),
            None => false,
        };
        Ok(safety_block_text(reason, dropped))
    }

    /// `#showKeptSafetyBlock(agentId, turnId)`.
    pub(crate) fn show_kept_safety_block(&mut self, ports: &mut dyn TurnPorts, agent_id: &str, turn_id: &str) -> Res<()> {
        if !self.safety_blocked_turns.remove(turn_id) {
            return Ok(());
        }
        let text = safety_block_text(self.turn_errors.get(turn_id).map_or("", String::as_str), false);
        call(ports, "hooks.emitError", &[json!("agent_error"), json!(text), json!(agent_id), json!({ "causeCode": "content_blocked", "provider": "codex", "turnId": turn_id })])?;
        Ok(())
    }

    /// `#retryRefusedTurn`.
    pub(crate) fn retry_refused_turn(&mut self, ports: &mut dyn TurnPorts, agent_id: &str, thread_id: &str, turn_id: &str, snapshot: &mut Value, deliveries: &[Value]) -> Res<()> {
        for context in deliveries {
            self.refused_retries.insert(delivery_id(context).to_string());
        }
        self.requeue_turn(ports, agent_id, thread_id, turn_id, snapshot, deliveries, None, None, None)?;
        call(ports, "hooks.dropRefusedSession", &[json!(agent_id), json!(thread_id)])?;
        call(ports, "hooks.scheduleDrain", &[json!(agent_id)])?;
        Ok(())
    }

    /// `#requeueTurn(agentId, threadId, turnId, snapshot, deliveries, resumeAfterUsageLimit?, failureReports?, finished?)`.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn requeue_turn(
        &mut self,
        ports: &mut dyn TurnPorts,
        agent_id: &str,
        thread_id: &str,
        turn_id: &str,
        snapshot: &mut Value,
        deliveries: &[Value],
        resume: Option<&Value>,
        failure_reports: Option<&[String]>,
        finished: Option<&Vec<(String, Value)>>,
    ) -> Res<()> {
        if resume.is_none() {
            let list = messages_mut(snapshot);
            let mut index = list.len();
            while index > 0 {
                index -= 1;
                let message = &list[index];
                let reported = failure_reports.is_some_and(|r| gs(message, "id").is_some_and(|id| r.iter().any(|x| x == id)));
                if is_empty_attempt_text(message, turn_id) || reported {
                    list.remove(index);
                }
            }
        }
        for context in deliveries {
            let id = delivery_id(context).to_string();
            let earlier = context.get("resumeAfterUsageLimit").filter(|v| !v.is_null());
            let earlier_ids: Vec<Value> = earlier.map(|e| ga(e, "previousTurnIds").to_vec()).unwrap_or_default();
            let finished_work = finished.and_then(|f| f.iter().find(|(k, _)| *k == id)).map(|(_, v)| v);
            let continuation = if let Some(work) = finished_work {
                let mut out = work.clone();
                let ids = unique(earlier_ids.iter().cloned().chain(ga(work, "previousTurnIds").iter().cloned()).collect());
                out["previousTurnIds"] = Value::Array(ids);
                out
            } else if let Some(resume) = resume {
                let mut out = resume.clone();
                let ids = unique(earlier_ids.iter().cloned().chain(ga(resume, "previousTurnIds").iter().cloned()).collect());
                out["previousTurnIds"] = Value::Array(ids);
                out["workSteps"] = json!(join_steps(&[earlier.and_then(|e| gs(e, "workSteps")), gs(resume, "workSteps")]));
                out
            } else {
                Value::Null
            };
            call(ports, "mailbox.requeueRefused", &[json!(id), continuation, json!(finished_work.is_some())])?;
            sync_call(ports, "mailboxSync.syncDeliveryMessage", snapshot, &[json!(id)])?;
        }
        let snapshot_thread = gs(snapshot, "threadId").unwrap_or(thread_id).to_string();
        let current = snapshot.clone();
        self.emit_conversation(ports, agent_id, &snapshot_thread, &current, Some("turn.completed"), Some(json!({ "turnId": turn_id, "status": "interrupted" })))?;
        if let Err(failure) = ports.call("mailboxSync.emitQueue", &[json!(agent_id)]) {
            call(ports, "hooks.emitError", &[json!("delivery_reconciliation_pending"), json!({ "$error": failure.0 }), json!(agent_id)])?;
            call(ports, "mailboxSync.retryDeliveryReconciliation", &[json!(agent_id)])?;
        }
        let public = self.public_thread_id(ports, agent_id, thread_id)?;
        let origin = deliveries.first().map(|d| sender_kind(delivery_of(d)).to_string()).filter(|k| !k.is_empty()).unwrap_or_else(|| "unknown".to_string());
        call(ports, "hooks.emit", &[json!({ "type": "turn-completed", "agentId": agent_id, "threadId": public, "turnId": turn_id, "status": "interrupted", "origin": origin })])?;
        Ok(())
    }

    /// `#backgroundWork(agentId, turnId, snapshot, unread)`: the requests behind the background subagents whose reports
    /// a stopped unprompted turn was reading.
    #[allow(clippy::type_complexity)]
    pub(crate) fn resumed_background_work(&mut self, ports: &mut dyn TurnPorts, agent_id: &str, turn_id: &str, snapshot: &Value, unread: &OrderedMap<String>) -> Res<Option<(Vec<Value>, Vec<(String, Value)>)>> {
        let mut reports: Vec<(String, Vec<String>)> = Vec::new();
        for (subagent_id, earlier) in unread.iter() {
            let message_id = format!("{earlier}:subagents");
            let Some(subagent) = messages(snapshot).iter().find(|m| gs(m, "id") == Some(message_id.as_str())).and_then(|m| ga(m, "subagents").iter().find(|s| gs(s, "id") == Some(subagent_id))) else { continue };
            let text = ga(subagent, "steps").iter().rev().find(|s| gs(s, "kind") == Some("text")).and_then(|s| gs(s, "text"));
            let status = gs(subagent, "status").unwrap_or("");
            let report = if status == "completed" { text } else { gs(subagent, "error").or(text) };
            let tail = match report.filter(|r| !r.is_empty()) {
                Some(r) => format!(": {r}"),
                None => ".".to_string(),
            };
            let line = self.redact(&format!("Background subagent \"{}\" {status}{tail}", gs(subagent, "title").unwrap_or("")));
            match reports.iter_mut().find(|(k, _)| k == earlier) {
                Some((_, lines)) => lines.push(line),
                None => reports.push((earlier.clone(), vec![line])),
            }
        }
        let mut deliveries: Vec<Value> = Vec::new();
        let mut continuations: Vec<(String, Value)> = Vec::new();
        for (earlier, lines) in reports {
            let (requests, turns) = self.requests_behind_turn(ports, agent_id, &earlier)?;
            for context in requests {
                if has_channel(&context) || sender_kind(delivery_of(&context)) == "routine" {
                    continue;
                }
                let id = delivery_id(&context).to_string();
                let known = continuations.iter().position(|(k, _)| *k == id);
                let known_value = known.map(|at| continuations[at].1.clone());
                let first_ids: Vec<Value> = match &known_value {
                    Some(k) => ga(k, "previousTurnIds").to_vec(),
                    None => vec![delivery_of(&context).get("turnId").filter(|t| t.is_string()).cloned().unwrap_or_else(|| json!(earlier))],
                };
                let ids = unique(first_ids.into_iter().chain(turns.iter().map(|t| json!(t))).chain(std::iter::once(json!(turn_id))).collect());
                let mut parts: Vec<Option<&str>> = vec![known_value.as_ref().and_then(|k| gs(k, "workSteps"))];
                parts.extend(lines.iter().map(|l| Some(l.as_str())));
                let value = json!({
                    "turnId": known_value.as_ref().and_then(|k| k.get("turnId")).cloned().unwrap_or_else(|| json!(earlier)),
                    "previousTurnIds": ids,
                    "workSteps": join_steps(&parts),
                });
                match known {
                    Some(at) => continuations[at].1 = value,
                    None => {
                        deliveries.push(context.clone());
                        continuations.push((id, value));
                    }
                }
            }
        }
        Ok(if deliveries.is_empty() { None } else { Some((deliveries, continuations)) })
    }

    /// `#requestsBehindTurn(agentId, turnId)`: the requests a turn (or the turns that started it) answered.
    pub(crate) fn requests_behind_turn(&mut self, ports: &mut dyn TurnPorts, agent_id: &str, turn_id: &str) -> Res<(Vec<Value>, Vec<String>)> {
        let mut requests: Vec<Value> = Vec::new();
        let mut turns: Vec<String> = Vec::new();
        let mut pending = vec![turn_id.to_string()];
        while !pending.is_empty() && turns.len() < REQUEST_SEARCH_TURN_LIMIT {
            let mut origins: Vec<String> = Vec::new();
            for candidate in pending {
                if turns.contains(&candidate) {
                    continue;
                }
                turns.push(candidate.clone());
                let found = call(ports, "mailbox.completedDeliveriesOfTurn", &[json!(agent_id), json!(candidate)])?;
                let found = found.as_array().cloned().unwrap_or_default();
                if found.is_empty() {
                    origins.extend(self.self_started_origins.get(&candidate).cloned().unwrap_or_default());
                } else {
                    requests.extend(found);
                }
            }
            pending = origins;
        }
        Ok((requests, turns))
    }
}
