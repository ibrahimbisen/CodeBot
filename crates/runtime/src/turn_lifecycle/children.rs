//! Plans, subagent cards and Codex child threads of a turn: `#applyPlan`, `#clearPlan`, `#applySubagents`,
//! `#trackSubagents`, `#subagentsWork`, `#applyCodexSubagents`, `#applyCodexSubagentActivity`, `workingCodexChildren`,
//! `#endCodexChild`, `codexSubagentParent`, `#applyCodexChildItem`, and `#recordSkillLoads`.
use super::file_history::SkillLoad;
use super::subagents::{
    CONVERSATION_PLAN_ITEM_TYPE, CONVERSATION_SUBAGENTS_ITEM_TYPE, clamp_conversation_subagents, conversation_plan_text, conversation_subagents_text, end_codex_child, fold_codex_child_item,
    fold_codex_subagent_item, subagent_states,
};
use super::util::{ga, gs, iso, messages, messages_mut, new_assistant_message, parse_any_iso, set};
use super::{CodexParent, Res, SourceInfo, SubagentTurn, TurnLifecycle, TurnPorts, call};
use serde_json::{Value, json};

/// `oldestStart(subagents, fallback)`.
fn oldest_start(subagents: &[&Value], fallback: i64) -> i64 {
    subagents.iter().filter_map(|s| gs(s, "startedAt").and_then(parse_any_iso)).min().unwrap_or(fallback)
}

impl TurnLifecycle {
    /// `#applyPlan(agentId, threadId, turnId, plan)`.
    pub(crate) fn apply_plan(&mut self, ports: &mut dyn TurnPorts, agent_id: &str, thread_id: &str, turn_id: &str, plan: Value) -> Res<()> {
        let mut snapshot = self.ensure_snapshot(ports, agent_id, thread_id)?;
        let id = format!("{turn_id}:plan");
        let at = match super::util::find_message(&snapshot, &id) {
            Some(at) => at,
            None => {
                messages_mut(&mut snapshot).push(new_assistant_message(&id, turn_id, &iso(self.now)));
                messages(&snapshot).len() - 1
            }
        };
        let message = &mut messages_mut(&mut snapshot)[at];
        set(message, "itemType", json!(CONVERSATION_PLAN_ITEM_TYPE));
        set(message, "text", json!(conversation_plan_text(&plan)));
        set(message, "plan", plan);
        set(message, "status", json!("streaming"));
        self.item_turns.set(&id, turn_id.to_string());
        self.emit_conversation(ports, agent_id, thread_id, &snapshot, None, None)
    }

    /// `#clearPlan(agentId, threadId, turnId)`.
    pub(crate) fn clear_plan(&mut self, ports: &mut dyn TurnPorts, agent_id: &str, thread_id: &str, turn_id: &str) -> Res<()> {
        let mut snapshot = self.ensure_snapshot(ports, agent_id, thread_id)?;
        let id = format!("{turn_id}:plan");
        let Some(at) = super::util::find_message(&snapshot, &id) else { return Ok(()) };
        messages_mut(&mut snapshot).remove(at);
        self.item_turns.delete(&id);
        self.emit_conversation(ports, agent_id, thread_id, &snapshot, None, None)
    }

    /// `#applySubagents(agentId, threadId, turnId, subagents)`.
    pub(crate) fn apply_subagents(&mut self, ports: &mut dyn TurnPorts, agent_id: &str, thread_id: &str, turn_id: &str, subagents: Vec<Value>) -> Res<()> {
        let mut snapshot = self.ensure_snapshot(ports, agent_id, thread_id)?;
        let snapshot_thread = snapshot.get("threadId").cloned().unwrap_or(Value::Null);
        let id = format!("{turn_id}:subagents");
        let mut at = super::util::find_message(&snapshot, &id);
        if at.is_none() && !self.running_turns.has(turn_id) {
            let stored = call(ports, "store.database.readConversationMessages", &[json!(agent_id), snapshot_thread.clone(), json!([id])])?;
            match stored.as_array().and_then(|a| a.first()).cloned() {
                Some(message) => {
                    messages_mut(&mut snapshot).push(message);
                    at = Some(messages(&snapshot).len() - 1);
                }
                None => {
                    ports.put_snapshot(agent_id, thread_id, &snapshot);
                    if self.track_subagents(agent_id, turn_id, snapshot_thread.as_str(), Some(&subagents)) {
                        call(ports, "hooks.emitRuntimeSnapshot", &[])?;
                    }
                    return Ok(());
                }
            }
        }
        let at = match at {
            Some(at) => at,
            None => {
                messages_mut(&mut snapshot).push(new_assistant_message(&id, turn_id, &iso(self.now)));
                self.item_turns.set(&id, turn_id.to_string());
                messages(&snapshot).len() - 1
            }
        };
        let previous: Option<Vec<Value>> = messages(&snapshot)[at].get("subagents").and_then(Value::as_array).cloned();
        let before = |sid: &str| previous.as_ref().and_then(|p| p.iter().find(|c| gs(c, "id") == Some(sid)));
        for subagent in &subagents {
            let sid = gs(subagent, "id").unwrap_or("");
            if gs(subagent, "status") == Some("running") && before(sid).is_some_and(|b| gs(b, "status") != Some("running")) {
                self.resumed_subagents.insert(sid.to_string());
            }
        }
        let running: Vec<(String, String)> = self.running_turns.iter().filter(|(_, r)| r.agent_id == agent_id).map(|(_, r)| (r.agent_id.clone(), r.thread_id.clone())).collect();
        let mut works_here = false;
        for (agent, thread) in running {
            let public = self.public_thread_id(ports, &agent, &thread)?;
            if snapshot_thread.as_str() == Some(public.as_str()) {
                works_here = true;
                break;
            }
        }
        if !works_here {
            let key = format!("{agent_id}\u{0}{}", snapshot_thread.as_str().unwrap_or("null"));
            for subagent in &subagents {
                let sid = gs(subagent, "id").unwrap_or("");
                if subagent.get("background") == Some(&json!(true))
                    && gs(subagent, "status") != Some("running")
                    && !self.resumed_subagents.contains(sid)
                    && before(sid).is_some_and(|b| gs(b, "status") == Some("running"))
                {
                    let mut reports = self.unread_reports.get(&key).cloned().unwrap_or_default();
                    reports.set(sid, turn_id.to_string());
                    self.unread_reports.set(&key, reports);
                }
            }
        }
        for subagent in &subagents {
            if gs(subagent, "status") != Some("running") {
                self.resumed_subagents.remove(gs(subagent, "id").unwrap_or(""));
            }
        }
        {
            let message = &mut messages_mut(&mut snapshot)[at];
            set(message, "itemType", json!(CONVERSATION_SUBAGENTS_ITEM_TYPE));
            set(message, "text", json!(conversation_subagents_text(&subagents)));
            set(message, "subagents", Value::Array(subagents.clone()));
        }
        if previous.as_ref().is_some_and(|p| subagent_states(p) == subagent_states(&subagents)) {
            ports.put_snapshot(agent_id, thread_id, &snapshot);
            call(ports, "conversation.emitReplacedMessage", &[snapshot.clone(), json!(id), json!("turn.subagents-updated")])?;
            return Ok(());
        }
        self.emit_conversation(ports, agent_id, thread_id, &snapshot, None, None)?;
        if self.track_subagents(agent_id, turn_id, snapshot_thread.as_str(), Some(&subagents)) {
            call(ports, "hooks.emitRuntimeSnapshot", &[])?;
        }
        let Some(public) = snapshot_thread.as_str().filter(|t| !t.is_empty()) else { return Ok(()) };
        let failed_before: Vec<&str> = previous.as_ref().map(|p| p.iter().filter(|s| gs(s, "status") == Some("failed")).filter_map(|s| gs(s, "id")).collect()).unwrap_or_default();
        for subagent in &subagents {
            let sid = gs(subagent, "id").unwrap_or("");
            if gs(subagent, "status") == Some("failed") && !failed_before.contains(&sid) {
                call(
                    ports,
                    "hooks.emit",
                    &[json!({ "type": "subagent-failed", "agentId": agent_id, "threadId": public, "turnId": turn_id, "subagentId": sid, "title": subagent.get("title").cloned().unwrap_or(Value::Null) })],
                )?;
            }
        }
        Ok(())
    }

    /// `#trackSubagents(agentId, turnId, threadId, subagents)`.
    pub(crate) fn track_subagents(&mut self, agent_id: &str, turn_id: &str, thread_id: Option<&str>, subagents: Option<&[Value]>) -> bool {
        let running_list: Vec<&Value> = subagents.unwrap_or(&[]).iter().filter(|s| gs(s, "status") == Some("running")).collect();
        let running = running_list.len() as i64;
        let known = self.subagent_turns.get(agent_id).and_then(|t| t.get(turn_id));
        let since = oldest_start(&running_list, known.map_or(self.now, |k| k.since));
        if running == known.map_or(0, |k| k.running) && (running == 0 || Some(since) == known.map(|k| k.since)) {
            return false;
        }
        if running > 0 {
            let mut turns = self.subagent_turns.get(agent_id).cloned().unwrap_or_default();
            turns.set(turn_id, SubagentTurn { running, since, thread: thread_id.filter(|t| !t.is_empty()).map(str::to_string) });
            self.subagent_turns.set(agent_id, turns);
        } else if let Some(turns) = self.subagent_turns.get_mut(agent_id) {
            turns.delete(turn_id);
            if turns.iter().next().is_none() {
                self.subagent_turns.delete(agent_id);
            }
        }
        true
    }

    /// `#subagentsWork(agentId, turnId)`.
    pub(crate) fn subagents_work(&self, agent_id: &str, turn_id: &str) -> bool {
        if self.subagent_turns.get(agent_id).is_some_and(|t| t.has(turn_id)) {
            return true;
        }
        self.codex_children.iter().any(|(_, p)| p.turn_id == turn_id)
    }

    /// `#applyCodexSubagents(agentId, threadId, turnId, item)`.
    pub(crate) fn apply_codex_subagents(&mut self, ports: &mut dyn TurnPorts, agent_id: &str, thread_id: &str, turn_id: &str, item: &Value) -> Res<()> {
        let snapshot = self.ensure_snapshot(ports, agent_id, thread_id)?;
        let id = format!("{turn_id}:subagents");
        let current: Vec<Value> = messages(&snapshot).iter().find(|m| gs(m, "id") == Some(id.as_str())).map(|m| ga(m, "subagents").to_vec()).unwrap_or_default();
        let Some(folded) = fold_codex_subagent_item(&current, item, &iso(self.now)) else { return Ok(()) };
        let Some(clamped) = clamp_conversation_subagents(&folded) else { return Ok(()) };
        for subagent in &clamped {
            let sid = gs(subagent, "id").unwrap_or("");
            if gs(subagent, "status") == Some("running") {
                self.codex_children.set(sid, CodexParent { agent_id: agent_id.to_string(), thread_id: thread_id.to_string(), turn_id: turn_id.to_string() });
            } else {
                self.codex_children.delete(sid);
            }
        }
        self.apply_subagents(ports, agent_id, thread_id, turn_id, clamped)
    }

    /// `#applyCodexSubagentActivity(agentId, threadId, turnId, item)`.
    pub(crate) fn apply_codex_subagent_activity(&mut self, agent_id: &str, thread_id: &str, turn_id: &str, item: &Value) {
        let Some(child) = gs(item, "agentThreadId").filter(|c| !c.is_empty()) else { return };
        if matches!(gs(item, "kind"), Some("started" | "interacted")) {
            self.codex_children.set(child, CodexParent { agent_id: agent_id.to_string(), thread_id: thread_id.to_string(), turn_id: turn_id.to_string() });
        } else {
            self.codex_children.delete(child);
        }
    }

    /// `workingCodexChildren(agentId, turnId)`: `(threadId, turnId, client)` of the child turns that still run.
    pub fn working_codex_children(&self, agent_id: &str, turn_id: &str) -> Vec<(String, String, SourceInfo)> {
        let mut turn_ids: Vec<String> = Vec::new();
        for (_, parent) in self.codex_children.iter() {
            if parent.agent_id == agent_id && !self.running_turns.has(&parent.turn_id) && !turn_ids.contains(&parent.turn_id) {
                turn_ids.push(parent.turn_id.clone());
            }
        }
        if !turn_ids.iter().any(|t| t == turn_id) {
            return vec![];
        }
        let children: Vec<(String, String, SourceInfo)> = turn_ids.iter().flat_map(|ended| self.working_children_of(ended)).collect();
        if children.iter().any(|(thread, _, _)| self.codex_children.get(thread).is_some_and(|p| p.turn_id == turn_id)) { children } else { vec![] }
    }

    /// `#workingCodexChildren(turnId)`.
    pub(crate) fn working_children_of(&self, turn_id: &str) -> Vec<(String, String, SourceInfo)> {
        self.codex_children
            .iter()
            .filter(|(_, p)| p.turn_id == turn_id)
            .filter_map(|(thread, _)| self.codex_child_turns.get(thread).map(|(t, c)| (thread.to_string(), t.clone(), c.clone())))
            .collect()
    }

    /// `codexSubagentParent(childThreadId)`.
    pub fn codex_subagent_parent(&self, child_thread_id: &str) -> Option<CodexParent> {
        self.codex_children.get(child_thread_id).cloned()
    }

    /// `#endCodexChild(childThreadId, turnStatus)`.
    pub(crate) fn end_codex_child_turn(&mut self, ports: &mut dyn TurnPorts, child: &str, status: Option<&str>) -> Res<()> {
        let Some(parent) = self.codex_children.get(child).cloned() else { return Ok(()) };
        if self.running_turns.has(&parent.turn_id) {
            return Ok(());
        }
        self.codex_children.delete(child);
        let snapshot = self.ensure_snapshot(ports, &parent.agent_id, &parent.thread_id)?;
        let id = format!("{}:subagents", parent.turn_id);
        let mut current: Option<Vec<Value>> = messages(&snapshot).iter().find(|m| gs(m, "id") == Some(id.as_str())).and_then(|m| m.get("subagents")).and_then(Value::as_array).cloned();
        if current.is_none() {
            let stored = call(ports, "store.database.readConversationMessages", &[json!(parent.agent_id), snapshot.get("threadId").cloned().unwrap_or(Value::Null), json!([id])])?;
            current = stored.as_array().and_then(|a| a.first()).and_then(|m| m.get("subagents")).and_then(Value::as_array).cloned();
        }
        let Some(current) = current else {
            let working = !self.working_children_of(&parent.turn_id).is_empty();
            if !working && self.track_subagents(&parent.agent_id, &parent.turn_id, None, Some(&[])) {
                call(ports, "hooks.emitRuntimeSnapshot", &[])?;
            }
            return Ok(());
        };
        if let Some(subagents) = end_codex_child(&current, child, status, &iso(self.now)) {
            self.apply_subagents(ports, &parent.agent_id, &parent.thread_id, &parent.turn_id, subagents)?;
        }
        Ok(())
    }

    /// `#applyCodexChildItem(childThreadId, item)`.
    pub(crate) fn apply_codex_child_item(&mut self, ports: &mut dyn TurnPorts, child: &str, item: Option<&Value>) -> Res<()> {
        let Some(parent) = self.codex_children.get(child).cloned() else { return Ok(()) };
        let Some(item) = item else { return Ok(()) };
        self.last_event_at.set(&parent.agent_id, self.now);
        let snapshot = self.ensure_snapshot(ports, &parent.agent_id, &parent.thread_id)?;
        let id = format!("{}:subagents", parent.turn_id);
        let Some(current) = messages(&snapshot).iter().find(|m| gs(m, "id") == Some(id.as_str())).and_then(|m| m.get("subagents")).and_then(Value::as_array).cloned() else { return Ok(()) };
        let Some(folded) = fold_codex_child_item(&current, child, item) else { return Ok(()) };
        let Some(clamped) = clamp_conversation_subagents(&folded) else { return Ok(()) };
        self.apply_subagents(ports, &parent.agent_id, &parent.thread_id, &parent.turn_id, clamped)
    }

    /// `#recordSkillLoads(agentId, threadId, turnId, itemId, cwd, loads, source)`.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn record_skill_loads(&mut self, ports: &mut dyn TurnPorts, agent_id: &str, thread_id: &str, turn_id: &str, item_id: &str, cwd: Option<&str>, loads: &[SkillLoad], source: &SourceInfo) -> Res<()> {
        let Some((agent, session)) = self.usage_session(ports, agent_id, thread_id, source)? else { return Ok(()) };
        let mut sizes: Vec<Value> = Vec::new();
        let place = json!({ "cwd": cwd, "workspace": agent.get("workspacePath").filter(|w| !w.is_null()).cloned().unwrap_or(Value::Null), "provider": session.get("provider").cloned().unwrap_or(Value::Null) });
        for load in loads {
            sizes.push(call(ports, "skillLoads.skillLoadTokens", &[json!({ "skill": load.skill, "path": load.path }), place.clone()])?);
        }
        let Some((agent, session)) = self.usage_session(ports, agent_id, thread_id, source)? else { return Ok(()) };
        let agent_key = agent.get("id").cloned().unwrap_or(Value::Null);
        let session_id = session.get("id").cloned().unwrap_or(Value::Null);
        let model = call(ports, "store.database.usage.turnModel", &[agent_key.clone(), session_id.clone(), json!(turn_id)])?;
        let model = if model.is_null() { agent.get("model").cloned().unwrap_or(Value::Null) } else { model };
        let occurred_at = iso(self.now);
        for (index, load) in loads.iter().enumerate() {
            let record = json!({
                "agentId": agent_key,
                "sessionId": session_id,
                "turnId": turn_id,
                "itemId": item_id,
                "provider": session.get("provider").cloned().unwrap_or(Value::Null),
                "model": model,
                "skill": load.skill,
                "tokens": sizes.get(index).cloned().unwrap_or(Value::Null),
                "occurredAt": occurred_at,
            });
            if ports.call("store.database.usage.recordSkillLoad", &[record]).is_err() {
                call(ports, "hooks.emitError", &[json!("usage_collection_failed"), json!({ "$error": "Usage data could not be saved." }), json!(agent_id)])?;
                break;
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cards(running: usize) -> Vec<Value> {
        (0..running).map(|n| json!({ "id": format!("s{n}"), "status": "running" })).collect()
    }

    #[test]
    fn each_thread_keeps_its_own_subagent_count() {
        let mut lifecycle = TurnLifecycle::new("/home", false, false);
        let agents = ["a".to_string()];
        assert!(lifecycle.track_subagents("a", "t1", Some("main"), Some(&cards(2))));
        assert!(lifecycle.track_subagents("a", "t2", Some("side"), Some(&cards(1))));
        assert!(lifecycle.track_subagents("a", "t3", Some("side"), Some(&cards(2))));
        let turns = lifecycle.subagent_turns(&agents);
        assert_eq!(turns[0]["running"], 5);
        assert_eq!(turns[0]["threads"], json!([{ "threadId": "main", "running": 2 }, { "threadId": "side", "running": 3 }]));
        assert!(lifecycle.track_subagents("a", "t2", Some("side"), Some(&[])));
        assert!(lifecycle.track_subagents("a", "t3", Some("side"), None));
        let turns = lifecycle.subagent_turns(&agents);
        assert_eq!(turns[0]["running"], 2);
        assert_eq!(turns[0]["threads"], json!([{ "threadId": "main", "running": 2 }]));
    }
}
