//! The session side of the thread lifecycle: the pending handoffs, releasing sessions (agent deleted, thread deleted,
//! idle), runtime refreshes and the busy checks, the session files (delete and reconcile), the work steps of a session
//! that is replaced, rotation and retirement, and the history handoff of a new session (`buildProviderHandoff`).
use super::ctx::{Client, Res, arr, effect, error_of, gs, hook_error, is_defect, js_order, missing_file, resolve_client, same_client, sha256_hex, sync, text_of, throw, truthy};
use super::handoff_history::{Steps, has_earlier_chat, read_handoff_history, render_provider_handoff, unsent_handoff};
use super::{HANDOFF_WRITES, PortDatabase, RefreshHold, ThreadLifecycle, idle_release, provider};
use crate::redaction::Redactor;
use crate::turn_lifecycle::{PortError, TurnError, TurnPorts};
use serde_json::{Map, Value, json};
use std::collections::{HashMap, HashSet};

/// `CAPTURE_READ_TIMEOUT_MS`: the host applies it to `handoffToolSteps.readCapturedSteps` (its fourth argument) and fails
/// with `TimeoutError` "The session to replace could not be read in time.".
const CAPTURE_READ_TIMEOUT_MS: u64 = 10_000;

fn port_error(PortError(text): PortError) -> TurnError {
    TurnError::Port(text)
}

/// `decodeCapturedSteps(text)`: the string entries of a JSON record, in JS property order. The error is the message
/// of the TS throw (a JSON syntax error starts with "JSON Parse error", like Bun's).
fn decode_captured_steps(text: &str) -> Result<Vec<(String, String)>, String> {
    let parsed: Value = serde_json::from_str(text).map_err(|e| format!("JSON Parse error: {e}"))?;
    let Value::Object(record) = parsed else { return Err("Invalid captured work steps.".into()) };
    Ok(js_order(record).into_iter().filter_map(|(k, v)| v.as_str().map(|s| (k, s.to_string()))).collect())
}

fn decrement(counts: &mut HashMap<String, u32>, agent_id: &str) {
    let remaining = counts.get(agent_id).copied().unwrap_or(1).saturating_sub(1);
    if remaining > 0 {
        counts.insert(agent_id.to_string(), remaining);
    } else {
        counts.remove(agent_id);
    }
}

fn steps_json(steps: &[(String, String)]) -> Value {
    Value::Object(steps.iter().map(|(k, v)| (k.clone(), json!(v))).collect::<Map<_, _>>())
}

impl ThreadLifecycle {
    // ------------------------------------------------------------------ pending handoffs

    /// `consumePendingHandoff(threadId)`: the handoff of a session that waits for its first turn.
    pub fn consume_pending_handoff(&self, thread_id: &str) -> Option<String> {
        self.state().pending_handoffs.get(thread_id).cloned()
    }

    /// The writer side of the table (`#pendingHandoffs.set`), for a host that keeps handoffs of its own.
    pub fn set_pending_handoff(&mut self, thread_id: &str, handoff: &str) {
        self.state().pending_handoffs.insert(thread_id.to_string(), handoff.to_string());
    }

    /// `deletePendingHandoff(threadId, sent)`: drop what the turn sent, in the table and in the handoff file.
    pub fn delete_pending_handoff(&mut self, ports: &mut dyn TurnPorts, thread_id: &str, sent: Option<&str>) -> Res<()> {
        let _writes = self.enter(ports, HANDOFF_WRITES);
        let Some(current) = self.consume_pending_handoff(thread_id) else { return Ok(()) };
        let rest = unsent_handoff(&current, sent);
        if rest.as_deref() == Some(current.as_str()) {
            return Ok(());
        }
        match rest {
            None => {
                effect(ports, "fs.rm", &[json!(self.handoff_path(thread_id)), json!({ "force": true })])?;
                self.state().pending_handoffs.remove(thread_id);
            }
            Some(rest) => {
                effect(ports, "fs.writeFile", &[json!(self.handoff_path(thread_id)), json!(rest), json!({ "mode": 0o600 })])?;
                self.state().pending_handoffs.insert(thread_id.to_string(), rest);
            }
        }
        Ok(())
    }

    // ------------------------------------------------------------------ releases

    /// `#releaseProviderSession(externalThreadId, client = openClientFor(externalThreadId), resumes = false)`. `None`
    /// is the TS `undefined`: the default parameter then asks for the open client.
    pub(super) fn release_provider_session(&mut self, ports: &mut dyn TurnPorts, external_thread_id: &str, client: Option<&Client>, resumes: bool) -> Res<()> {
        let client = match client {
            Some(client) => Some(client.clone()),
            None => Self::open_client_for(ports, external_thread_id)?,
        };
        self.state().given_turn_context.remove(external_thread_id);
        self.state().given_rules.remove(external_thread_id);
        let Some(client) = client.filter(|c| c.has("releaseThread")) else { return Ok(()) };
        if let Err(e) = effect(ports, "client.releaseThread", &[client.arg(), json!(external_thread_id), json!(resumes)]) {
            if is_defect(&e) {
                return Err(e);
            }
            sync(ports, "hooks.logReleaseFailure", &[json!(client.provider), hook_error(&error_of(&e))])?;
        }
        Ok(())
    }

    /// `releaseAgentSessions(agentId, recorded)`: the open sessions of a deleted agent, then the recorded ones that are
    /// not open. TS releases them concurrently; with the effects in order this is one after the other, in `Map` order.
    pub fn release_agent_sessions(&mut self, ports: &mut dyn TurnPorts, agent_id: &str, recorded: &[(String, Option<Client>)]) -> Res<()> {
        let open = sync(ports, "conversation.openAgentThreads", &[json!(agent_id)])?;
        let mut sessions: Vec<(String, Client)> = Vec::new();
        for pair in arr(&open) {
            let external = text_of(pair.get(0));
            let Some(client) = resolve_client(ports, pair.get(1).unwrap_or(&Value::Null))? else { continue };
            match sessions.iter_mut().find(|(id, _)| *id == external) {
                Some(slot) => slot.1 = client,
                None => sessions.push((external, client)),
            }
        }
        for (external, client) in recorded {
            if let Some(client) = client
                && !sessions.iter().any(|(id, _)| id == external)
            {
                sessions.push((external.clone(), client.clone()));
            }
        }
        for (external, client) in &sessions {
            if client.has("releaseThread")
                && let Err(e) = effect(ports, "client.releaseThread", &[client.arg(), json!(external)])
            {
                if is_defect(&e) {
                    return Err(e);
                }
                sync(ports, "hooks.logReleaseFailure", &[json!(client.provider), hook_error(&error_of(&e))])?;
            }
            self.archive_session(ports, client, external)?;
            sync(ports, "conversation.unloadThread", &[json!(external)])?;
        }
        Ok(())
    }

    /// `releaseDeletedSession(externalThreadId)`.
    pub fn release_deleted_session(&mut self, ports: &mut dyn TurnPorts, external_thread_id: &str) -> Res<()> {
        let Some(client) = Self::open_client_for(ports, external_thread_id)? else { return Ok(()) };
        self.release_provider_session(ports, external_thread_id, Some(&client), false)?;
        sync(ports, "conversation.unloadThread", &[json!(external_thread_id)])?;
        Ok(())
    }

    // ------------------------------------------------------------------ session files

    /// `deleteProviderSessionFiles(sessionId, databaseSessionId?)`.
    pub fn delete_provider_session_files(&mut self, ports: &mut dyn TurnPorts, session_id: &str, database_session_id: Option<&str>) -> Res<()> {
        let force = json!({ "force": true });
        effect(ports, "fs.rm", &[json!(self.handoff_path(session_id)), force.clone()])?;
        effect(ports, "fs.rm", &[json!(self.tool_manifest_path(session_id)), force.clone()])?;
        if let Some(database_session_id) = database_session_id.filter(|id| !id.is_empty()) {
            effect(ports, "fs.rm", &[json!(self.work_steps_path(database_session_id)), force.clone()])?;
        }
        let ids = sync(ports, "store.database.listProviderSessionIds", &[json!(session_id)])?;
        if !arr(&ids).iter().any(|id| id.as_str() != database_session_id) {
            effect(ports, "fs.rm", &[json!(self.legacy_work_steps_path(session_id)), force])?;
        }
        self.state().pending_handoffs.remove(session_id);
        Ok(())
    }

    /// `reconcileProviderSessionFiles()`: removes the session files whose session the database no longer has.
    pub fn reconcile_provider_session_files(&mut self, ports: &mut dyn TurnPorts) -> Res<()> {
        let hashes = |ids: &Value| -> HashSet<String> { arr(ids).iter().map(|id| sha256_hex(&text_of(Some(id)))).collect() };
        let recorded = sync(ports, "store.database.listExternalSessionIds", &[]).map_err(super::ctx::as_failure)?;
        let recorded = hashes(&recorded);
        let captured = hashes(&sync(ports, "store.database.listProviderSessionIds", &[])?);
        for name in ["provider-handoffs", "provider-toolsets", "provider-work-steps", "provider-work-steps/v2"] {
            let retained = if name == "provider-work-steps/v2" { &captured } else { &recorded };
            let directory = self.path(&[&self.config.user_data_path, name]);
            let files = match effect(ports, "fs.readdir", &[json!(directory), json!({ "withFileTypes": true })]) {
                Ok(files) => files,
                Err(e) if !is_defect(&e) && missing_file(&e) => json!([]),
                Err(e) => return Err(e),
            };
            for file in arr(&files) {
                let name = gs(file, "name").unwrap_or("");
                let hashed = name.len() == 64 && name.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b));
                if file.get("isFile") == Some(&json!(true)) && hashed && !retained.contains(name) {
                    effect(ports, "fs.rm", &[json!(self.path(&[&directory, name])), json!({ "force": true })])?;
                }
            }
        }
        Ok(())
    }

    /// `dispose()`.
    pub fn dispose(&mut self) {
        let mut state = self.state();
        state.pending_handoffs.clear();
        state.pending_rewinds.clear();
        state.pending_runtime_refreshes.clear();
        state.mcp_runtime_refreshes.clear();
        state.pending_starts.clear();
        state.pending_main_starts.clear();
    }

    // ------------------------------------------------------------------ runtime refresh holds

    /// `holdRuntimeRefresh(agentId, sideThread)`: a session start of the agent is under way. Release the hold with
    /// [`Self::release_runtime_refresh`].
    pub fn hold_runtime_refresh(&mut self, agent_id: &str, side_thread: bool) -> RefreshHold {
        *self.state().pending_starts.entry(agent_id.to_string()).or_insert(0) += 1;
        if !side_thread {
            *self.state().pending_main_starts.entry(agent_id.to_string()).or_insert(0) += 1;
        }
        RefreshHold { agent_id: agent_id.to_string(), side_thread, released: false }
    }

    /// The function that `holdRuntimeRefresh` returns: only its first call counts.
    pub fn release_runtime_refresh(&mut self, hold: &mut RefreshHold) {
        if hold.released {
            return;
        }
        hold.released = true;
        decrement(&mut self.state().pending_starts, &hold.agent_id);
        if !hold.side_thread {
            decrement(&mut self.state().pending_main_starts, &hold.agent_id);
        }
    }

    /// `Effect.acquireUseRelease(hold, use, release)` (uninterruptible in TS): the hold is released when `run` returns,
    /// and also when it panics, so that a panic of one request cannot leave the agent held until the app restarts
    /// (the engine lock survives a panic, and so does this state).
    pub(super) fn with_runtime_refresh_hold<T>(&mut self, agent_id: &str, side_thread: bool, run: impl FnOnce(&mut Self) -> T) -> T {
        let mut hold = self.hold_runtime_refresh(agent_id, side_thread);
        let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| run(&mut *self)));
        self.release_runtime_refresh(&mut hold);
        outcome.unwrap_or_else(|panic| std::panic::resume_unwind(panic))
    }

    /// A hold kept under a handle of the caller: the handle names the release function. A handle that is used again
    /// before its release drops the earlier release function, and that hold stays, like a TS caller that loses it.
    pub(super) fn hold_by_handle(&mut self, handle: String, agent_id: &str, side_thread: bool) {
        let hold = self.hold_runtime_refresh(agent_id, side_thread);
        self.state().holds.insert(handle, hold);
    }

    /// A new handle for a hold of a caller that names none.
    pub(super) fn new_hold_handle(&mut self) -> Value {
        let mut state = self.state();
        state.next_hold += 1;
        json!({ "$hold": state.next_hold })
    }

    pub(super) fn release_by_handle(&mut self, handle: &str) {
        let hold = self.state().holds.remove(handle);
        if let Some(mut hold) = hold {
            self.release_runtime_refresh(&mut hold);
        }
    }

    // ------------------------------------------------------------------ idle release

    /// `#activeTurnOf(agentId, threadId)`: the active turn id, `null` for none.
    fn active_turn_of(ports: &mut dyn TurnPorts, agent_id: &Value, thread_id: &Value) -> Res<Value> {
        let snapshots = sync(ports, "conversation.activeSnapshots", &[])?;
        let snapshot = arr(&snapshots)
            .iter()
            .find(|pair| pair.get(0) == Some(agent_id) && pair.get(1).and_then(|s| s.get("threadId")) == Some(thread_id))
            .and_then(|pair| pair.get(1));
        match snapshot.and_then(|s| s.get("activeTurnId")).filter(|turn| !turn.is_null()) {
            Some(turn) => Ok(turn.clone()),
            None => sync(ports, "store.database.readActiveTurnId", &[agent_id.clone(), thread_id.clone()]),
        }
    }

    /// `#idleSessionState(externalThreadId, client, held)`; `held` is the port `caller.held [agentId]`.
    fn idle_session_state(&self, ports: &mut dyn TurnPorts, external_thread_id: &str, client: &Client) -> Res<&'static str> {
        let loaded = sync(ports, "conversation.loadedClientFor", &[json!(external_thread_id)])?;
        if !same_client(&loaded, client) {
            return Ok("gone");
        }
        let agent_id = sync(ports, "conversation.agentForThread", &[json!(external_thread_id)])?;
        if !truthy(Some(&agent_id)) || truthy(Some(&sync(ports, "conversation.isRoutineSession", &[json!(external_thread_id)])?)) {
            return Ok("gone");
        }
        let public = Self::public_thread_id(ports, &agent_id, external_thread_id)?;
        let session = sync(ports, "store.database.activeProviderSession", &[json!(public), json!(client.provider)])?;
        if gs(&session, "externalSessionId") != Some(external_thread_id) {
            return Ok("gone");
        }
        let id = text_of(Some(&agent_id));
        let held = truthy(Some(&sync(ports, "caller.held", std::slice::from_ref(&agent_id))?))
            || self.state().pending_starts.contains_key(&id)
            || !truthy(Some(&sync(ports, "compaction.mayDrain", std::slice::from_ref(&agent_id))?))
            || !arr(&sync(ports, "mailbox.startingDeliveriesForAgent", std::slice::from_ref(&agent_id))?).is_empty()
            || !Self::active_turn_of(ports, &agent_id, &json!(public))?.is_null();
        Ok(if held { "held" } else { "idle" })
    }

    /// `releaseIdleSession(externalThreadId, client, held)`: `"released"`, `"held"` or `"gone"`.
    pub fn release_idle_session(&mut self, ports: &mut dyn TurnPorts, external_thread_id: &str, client: &Client) -> Res<&'static str> {
        let before = self.idle_session_state(ports, external_thread_id, client)?;
        if before != "idle" {
            return Ok(before);
        }
        if !client.has("holdsBackgroundWork") || !client.has("releaseThread") {
            return Ok("held");
        }
        match effect(ports, "client.holdsBackgroundWork", &[client.arg(), json!(external_thread_id)]) {
            Ok(background) if !truthy(Some(&background)) => {}
            Err(e) if is_defect(&e) => return Err(e),
            _ => return Ok("held"),
        }
        let after = self.idle_session_state(ports, external_thread_id, client)?;
        if after != "idle" {
            return Ok(after);
        }
        let _releasing = self.enter(ports, &idle_release(external_thread_id));
        sync(ports, "conversation.unloadThread", &[json!(external_thread_id)])?;
        self.release_provider_session(ports, external_thread_id, Some(client), true)?;
        Ok("released")
    }

    // ------------------------------------------------------------------ runtime refresh

    /// `runtimeRefreshPending(agentId)`.
    pub fn runtime_refresh_pending(&self, agent_id: &str) -> bool {
        self.state().pending_runtime_refreshes.contains(agent_id)
    }

    /// `refreshAgentRuntime(agentId)`.
    pub fn refresh_agent_runtime(&mut self, ports: &mut dyn TurnPorts, agent_id: &str) -> Res<()> {
        let Some(agent) = Self::agent_of(ports, agent_id)? else { return Err(throw(provider::SELECTED_GONE)) };
        self.state().pending_runtime_refreshes.insert(agent_id.to_string());
        self.apply_pending_runtime_refresh(ports, &agent, None)
    }

    /// `refreshAllAgentRuntimes(timing)`: `timing` is `"now"` or `"after-background-work"`.
    pub fn refresh_all_agent_runtimes(&mut self, ports: &mut dyn TurnPorts, timing: &str) -> Res<()> {
        let agents = sync(ports, "store.list", &[])?;
        for agent in arr(&agents) {
            let id = text_of(agent.get("id"));
            self.state().pending_runtime_refreshes.insert(id.clone());
            if timing == "now" {
                self.state().mcp_runtime_refreshes.insert(id);
            }
            self.apply_pending_runtime_refresh(ports, agent, None)?;
        }
        Ok(())
    }

    /// `applyPendingRuntimeRefresh(agent, startingDeliveryIds)`.
    pub fn apply_pending_runtime_refresh(&mut self, ports: &mut dyn TurnPorts, agent: &Value, starting_delivery_ids: Option<&[Value]>) -> Res<()> {
        let agent_id = agent.get("id").cloned().unwrap_or(Value::Null);
        let id = text_of(Some(&agent_id));
        let identity = provider::session_settings_identity(agent);
        let current = Self::agent_of(ports, &id)?;
        if arr(current.as_ref().and_then(|a| a.get("sessionSettingResets")).unwrap_or(&Value::Null)).iter().any(|reset| reset.as_str() == Some(identity.as_str())) {
            self.state().pending_runtime_refreshes.insert(id.clone());
        }
        if !self.state().pending_runtime_refreshes.contains(&id) {
            return Ok(());
        }
        if !truthy(Some(&sync(ports, "compaction.mayDrain", std::slice::from_ref(&agent_id))?)) {
            return Ok(());
        }
        if self.state().pending_starts.contains_key(&id) {
            return Ok(());
        }
        let unconfirmed = sync(ports, "mailbox.startingDeliveriesForAgent", std::slice::from_ref(&agent_id))?;
        let starting: HashSet<&str> = starting_delivery_ids.unwrap_or(&[]).iter().filter_map(Value::as_str).collect();
        if arr(&unconfirmed).iter().any(|one| !one.get("delivery").and_then(|d| gs(d, "id")).is_some_and(|delivery| starting.contains(delivery))) {
            return Ok(());
        }
        let mut deferred = false;
        let threads = sync(ports, "store.database.activeProviderSessionThreads", std::slice::from_ref(&agent_id))?;
        let provider = gs(agent, "provider").unwrap_or("");
        let reload = provider::runtime_reloaded_on_resume(provider).then_some(provider);
        let waits_for_background = reload.is_some() && !self.state().mcp_runtime_refreshes.contains(&id);
        for thread in arr(&threads) {
            if truthy(Some(&Self::active_turn_of(ports, &agent_id, thread)?)) || (waits_for_background && Self::runs_background_work(ports, thread, None)?) {
                deferred = true;
            } else {
                self.refresh_thread_runtime(ports, thread, reload)?;
            }
        }
        if !deferred {
            self.state().pending_runtime_refreshes.remove(&id);
            self.state().mcp_runtime_refreshes.remove(&id);
            sync(ports, "store.clearSessionSettingReset", &[agent_id, json!(identity)])?;
        }
        Ok(())
    }

    /// `mainRunsBackgroundWork(agent)`.
    pub fn main_runs_background_work(&mut self, ports: &mut dyn TurnPorts, agent: &Value) -> Res<bool> {
        match agent.get("threadId") {
            Some(Value::Null) => Ok(false),
            thread => Self::runs_background_work(ports, thread.unwrap_or(&Value::Null), Some(&["claude"][..])),
        }
    }

    /// `#runsBackgroundWork(threadId, providers?)`.
    fn runs_background_work(ports: &mut dyn TurnPorts, thread_id: &Value, providers: Option<&[&str]>) -> Res<bool> {
        let sessions = sync(ports, "store.database.listProviderSessions", std::slice::from_ref(thread_id))?;
        for session in arr(&sessions) {
            if gs(session, "state") != Some("active") || providers.is_some_and(|list| !list.contains(&gs(session, "provider").unwrap_or(""))) {
                continue;
            }
            let external = text_of(session.get("externalSessionId"));
            let Some(client) = Self::open_client_for(ports, &external)?.filter(|c| c.has("holdsBackgroundWork")) else { continue };
            match effect(ports, "client.holdsBackgroundWork", &[client.arg(), json!(external)]) {
                Ok(background) if !truthy(Some(&background)) => {}
                Err(e) if is_defect(&e) => return Err(e),
                _ => return Ok(true),
            }
        }
        Ok(false)
    }

    /// `providerContextBusy(agent)`.
    pub fn provider_context_busy(&self, ports: &mut dyn TurnPorts, agent: &Value) -> Res<bool> {
        let agent_id = agent.get("id").cloned().unwrap_or(Value::Null);
        if !truthy(Some(&sync(ports, "compaction.mayDrain", std::slice::from_ref(&agent_id))?)) || self.state().pending_starts.contains_key(&text_of(Some(&agent_id))) {
            return Ok(true);
        }
        if !arr(&sync(ports, "mailbox.startingDeliveriesForAgent", std::slice::from_ref(&agent_id))?).is_empty() {
            return Ok(true);
        }
        Self::main_thread_busy(ports, agent, &agent_id)
    }

    /// `agent.threadId !== null && this.#activeTurnOf(agent.id, agent.threadId) !== null`.
    fn main_thread_busy(ports: &mut dyn TurnPorts, agent: &Value, agent_id: &Value) -> Res<bool> {
        match agent.get("threadId") {
            Some(Value::Null) => Ok(false),
            thread => Ok(!Self::active_turn_of(ports, agent_id, thread.unwrap_or(&Value::Null))?.is_null()),
        }
    }

    /// `mainContextBusy(agent)`.
    pub fn main_context_busy(&self, ports: &mut dyn TurnPorts, agent: &Value) -> Res<bool> {
        let agent_id = agent.get("id").cloned().unwrap_or(Value::Null);
        if self.state().pending_main_starts.contains_key(&text_of(Some(&agent_id))) {
            return Ok(true);
        }
        let held = sync(ports, "compaction.heldThreads", std::slice::from_ref(&agent_id))?;
        let mut main_compacts = false;
        for external in arr(&held) {
            let public = Self::public_thread_id(ports, &agent_id, &text_of(Some(external)))?;
            if !truthy(Some(&sync(ports, "conversation.isSideThread", &[json!(public)])?)) {
                main_compacts = true;
                break;
            }
        }
        if main_compacts || !arr(&sync(ports, "mailbox.startingDeliveriesForAgent", &[agent_id.clone(), Value::Null])?).is_empty() {
            return Ok(true);
        }
        Self::main_thread_busy(ports, agent, &agent_id)
    }

    /// `endThreadContext(threadId)`.
    pub fn end_thread_context(&mut self, ports: &mut dyn TurnPorts, thread_id: &str) -> Res<()> {
        self.state().pending_rewinds.remove(thread_id);
        self.refresh_thread_runtime(ports, &json!(thread_id), None)
    }

    /// `#refreshThreadRuntime(threadId, reloadProvider)`.
    fn refresh_thread_runtime(&mut self, ports: &mut dyn TurnPorts, thread_id: &Value, reload_provider: Option<&str>) -> Res<()> {
        let sessions = sync(ports, "store.database.listProviderSessions", std::slice::from_ref(thread_id))?;
        let active: Vec<String> = arr(&sessions).iter().filter(|s| gs(s, "state") == Some("active")).map(|s| text_of(s.get("externalSessionId"))).collect();
        let providers: Vec<&str> = arr(&sessions).iter().filter(|s| gs(s, "state") == Some("active")).map(|s| gs(s, "provider").unwrap_or("")).collect();
        if let Some(reload) = reload_provider.filter(|p| !p.is_empty())
            && !active.is_empty()
            && providers.iter().all(|p| *p == reload)
        {
            for external in &active {
                self.release_provider_session(ports, external, None, true)?;
                sync(ports, "conversation.unloadThread", &[json!(external)])?;
            }
            return Ok(());
        }
        sync(ports, "store.database.deactivateProviderSessions", std::slice::from_ref(thread_id))?;
        for external in &active {
            self.release_provider_session(ports, external, None, false)?;
            sync(ports, "conversation.unbindThread", &[json!(external)])?;
            sync(ports, "conversation.unloadThread", &[json!(external)])?;
            effect(ports, "compaction.forgetThread", &[json!(external)])?;
            self.state().pending_handoffs.remove(external);
        }
        Ok(())
    }

    // ------------------------------------------------------------------ work steps

    /// `capturedWorkSteps(session)`: the work steps saved for a replaced session (turn id → text), `None` when there
    /// are none or they cannot be read (logged).
    pub fn captured_work_steps(&self, ports: &mut dyn TurnPorts, session: &Value) -> Res<Option<Vec<(String, String)>>> {
        let id = text_of(session.get("id"));
        let external = text_of(session.get("externalSessionId"));
        let provider = session.get("provider").cloned().unwrap_or(Value::Null);
        let text = match effect(ports, "fs.readFile", &[json!(self.work_steps_path(&id)), json!("utf8")]) {
            Err(e) if !is_defect(&e) && missing_file(&e) => {
                let ids = sync(ports, "store.database.listProviderSessionIds", &[json!(external)])?;
                let session_id = session.get("id").unwrap_or(&Value::Null);
                if arr(&ids).iter().all(|one| one == session_id) {
                    effect(ports, "fs.readFile", &[json!(self.legacy_work_steps_path(&external)), json!("utf8")])
                } else {
                    Err(e)
                }
            }
            other => other,
        };
        let text = match text {
            Ok(text) => text,
            Err(e) if is_defect(&e) => return Err(e),
            Err(e) if missing_file(&e) => return Ok(None),
            Err(e) => {
                sync(ports, "hooks.logHandoffReadFailure", &[provider, hook_error(&error_of(&e))])?;
                return Ok(None);
            }
        };
        match decode_captured_steps(&text_of(Some(&text))) {
            Ok(steps) => Ok(Some(steps)),
            Err(message) => {
                sync(ports, "hooks.logHandoffReadFailure", &[provider, json!({ "$error": message })])?;
                Ok(None)
            }
        }
    }

    /// The JSON of [`Self::captured_work_steps`] (`plain(Map)`: a record).
    pub(super) fn captured_work_steps_json(steps: Option<&[(String, String)]>) -> Value {
        steps.map_or(Value::Null, steps_json)
    }

    /// `readWorkSteps(session)`: the work steps of a session that is replaced, read from its provider while it is
    /// loaded; the JSON text of the record, or `None`.
    pub fn read_work_steps(&self, ports: &mut dyn TurnPorts, session: &Value) -> Res<Option<String>> {
        let external = text_of(session.get("externalSessionId"));
        let provider = session.get("provider").cloned().unwrap_or(Value::Null);
        let loaded = sync(ports, "conversation.loadedClientFor", &[json!(external)])?;
        let Some(client) = resolve_client(ports, &loaded)?.filter(|c| Some(c.provider.as_str()) == provider.as_str()) else { return Ok(None) };
        match effect(ports, "handoffToolSteps.readCapturedSteps", &[client.arg(), json!(external), Value::Null, json!(CAPTURE_READ_TIMEOUT_MS)]) {
            Ok(steps) => Ok(Some(Value::Object(js_order(steps.as_object().cloned().unwrap_or_default())).to_string())),
            Err(e) if is_defect(&e) => Err(e),
            Err(e) => {
                sync(ports, "hooks.logHandoffReadFailure", &[provider, hook_error(&error_of(&e))])?;
                Ok(None)
            }
        }
    }

    /// `saveWorkSteps(session, captured)`: a failure is only logged.
    pub fn save_work_steps(&self, ports: &mut dyn TurnPorts, session: &Value, captured: &str) -> Res<()> {
        let written = effect(ports, "fs.mkdir", &[json!(self.work_steps_directory()), json!({ "recursive": true, "mode": 0o700 })])
            .and_then(|_| effect(ports, "fs.writeFile", &[json!(self.work_steps_path(&text_of(session.get("id")))), json!(captured), json!({ "mode": 0o600 })]));
        match written {
            Ok(_) => Ok(()),
            Err(e) if is_defect(&e) => Err(e),
            Err(e) => {
                sync(ports, "hooks.logHandoffReadFailure", &[session.get("provider").cloned().unwrap_or(Value::Null), hook_error(&error_of(&e))])?;
                Ok(())
            }
        }
    }

    // ------------------------------------------------------------------ rotation

    /// `#channelThread` or the agent's own thread: only those rotate. The public thread id, or `None`.
    fn rotating_thread(ports: &mut dyn TurnPorts, agent: &Value, agent_id: &str, external_thread_id: &str) -> Res<Option<String>> {
        let public = Self::public_thread_id(ports, &json!(agent_id), external_thread_id)?;
        if agent.get("threadId") != Some(&json!(public)) && !truthy(Some(&sync(ports, "options.channelThread", &[json!(public)])?)) {
            return Ok(None);
        }
        Ok(Some(public))
    }

    /// `rotatesSession(agentId, externalThreadId)`.
    pub fn rotates_session(&self, ports: &mut dyn TurnPorts, agent_id: &str, external_thread_id: &str) -> Res<bool> {
        let Some(agent) = Self::agent_of(ports, agent_id)? else { return Ok(false) };
        let Some(public) = Self::rotating_thread(ports, &agent, agent_id, external_thread_id)? else { return Ok(false) };
        let session = sync(ports, "store.database.activeProviderSession", &[json!(public), agent.get("provider").cloned().unwrap_or(Value::Null)])?;
        Ok(gs(&session, "externalSessionId") == Some(external_thread_id))
    }

    /// `rotateProviderSession(agentId, client, externalThreadId)` needs the client and the redactor: this older
    /// signature has neither, so it refuses before any call. Use [`Self::rotate_provider_session_with`] or the
    /// `threads.rotateProviderSession` port ([`Self::call`]).
    pub fn rotate_provider_session(&mut self, _ports: &mut dyn TurnPorts, _agent_id: &str, _client_provider: &str, _external_thread_id: &str) -> Res<Option<String>> {
        Err(throw("rotateProviderSession needs the client: call threads.rotateProviderSession with {agentId, client, externalThreadId}."))
    }

    /// `rotateProviderSession(agentId, client, externalThreadId)`: the id of the new external session, or `None` when
    /// the session is not the active one of the agent's own thread or of a channel thread.
    pub fn rotate_provider_session_with(&mut self, ports: &mut dyn TurnPorts, redactor: &Redactor, agent_id: &str, client: &Client, external_thread_id: &str) -> Res<Option<String>> {
        let Some(agent) = Self::agent_of(ports, agent_id)? else { return Ok(None) };
        let Some(public) = Self::rotating_thread(ports, &agent, agent_id, external_thread_id)? else { return Ok(None) };
        let session = sync(ports, "store.database.activeProviderSession", &[json!(public), json!(client.provider)])?;
        if gs(&session, "externalSessionId") != Some(external_thread_id) {
            return Ok(None);
        }
        if let Some(steps) = self.read_work_steps(ports, &session)? {
            self.save_work_steps(ports, &session, &steps)?;
        }
        self.release_provider_session(ports, external_thread_id, None, false)?;
        self.retire_provider_session(ports, &agent, external_thread_id)?;
        self.start_provider_thread(ports, redactor, &agent, client, &public, None).map(Some)
    }

    /// `retireProviderSession(agent, externalThreadId)`. The budget is told without waiting (`Effect.runFork`): its
    /// failure does not reach the caller.
    pub fn retire_provider_session(&mut self, ports: &mut dyn TurnPorts, agent: &Value, external_thread_id: &str) -> Res<()> {
        let public = Self::public_thread_id(ports, agent.get("id").unwrap_or(&Value::Null), external_thread_id)?;
        let session = sync(ports, "store.database.activeProviderSession", &[json!(public), agent.get("provider").cloned().unwrap_or(Value::Null)])?;
        if gs(&session, "externalSessionId") != Some(external_thread_id) {
            return Ok(());
        }
        sync(ports, "store.database.deactivateProviderSessions", &[json!(public)])?;
        sync(ports, "conversation.unbindThread", &[json!(external_thread_id)])?;
        sync(ports, "conversation.unloadThread", &[json!(external_thread_id)])?;
        self.state().given_turn_context.remove(external_thread_id);
        self.state().given_rules.remove(external_thread_id);
        let _forked = effect(ports, "compaction.forgetThread", &[json!(external_thread_id)]);
        self.state().pending_handoffs.remove(external_thread_id);
        Ok(())
    }

    /// `dropRefusedProviderSession(agentId, externalThreadId)`.
    pub fn drop_refused_provider_session(&mut self, ports: &mut dyn TurnPorts, agent_id: &str, external_thread_id: &str) -> Res<()> {
        let Some(agent) = Self::agent_of(ports, agent_id)? else { return Ok(()) };
        self.release_provider_session(ports, external_thread_id, None, false)?;
        self.retire_provider_session(ports, &agent, external_thread_id)?;
        sync(ports, "hooks.logRecovery", &[json!(agent_id), agent.get("provider").cloned().unwrap_or(Value::Null), json!("replaced")])?;
        Ok(())
    }

    /// `logRecovery(agentId, provider, outcome)`.
    pub fn log_recovery(&self, ports: &mut dyn TurnPorts, agent_id: &Value, provider: &Value, outcome: &Value) -> Res<()> {
        sync(ports, "hooks.logRecovery", &[agent_id.clone(), provider.clone(), outcome.clone()])?;
        Ok(())
    }

    // ------------------------------------------------------------------ handoff

    /// `buildProviderHandoff(agentId, threadId)`: the history packet for the first turn of a new provider session, or `None`.
    pub fn build_provider_handoff(&self, ports: &mut dyn TurnPorts, redactor: &Redactor, agent_id: &str, thread_id: &str) -> Res<Option<String>> {
        let thread = json!(thread_id);
        if truthy(Some(&sync(ports, "conversation.isExecutionThread", std::slice::from_ref(&thread))?)) && !truthy(Some(&sync(ports, "conversation.isTaskThread", std::slice::from_ref(&thread))?)) {
            return Ok(None);
        }
        let sessions = sync(ports, "store.database.listProviderSessions", std::slice::from_ref(&thread))?;
        let branch = truthy(Some(&sync(ports, "conversation.isTaskThread", std::slice::from_ref(&thread))?)) && truthy(Some(&sync(ports, "options.branchThread", std::slice::from_ref(&thread))?));
        if arr(&sessions).is_empty() && !branch && !truthy(Some(&sync(ports, "options.importedHistory", &[thread])?)) {
            return Ok(None);
        }
        let names = Self::agent_names(ports)?;
        let history = read_handoff_history(redactor, &mut PortDatabase { ports: &mut *ports }, agent_id, thread_id, &names).map_err(port_error)?;
        let mut captures: HashMap<String, Option<Vec<(String, String)>>> = HashMap::new();
        let mut steps: Steps = HashMap::new();
        let mut turns: HashSet<String> = HashSet::new();
        for row in &history.recent {
            let provider_session = row.get("providerSessionId");
            let Some(session) = arr(&sessions).iter().find(|candidate| provider_session.is_some() && candidate.get("id") == provider_session) else { continue };
            let Some(turn_id) = row["message"].get("turnId").filter(|t| truthy(Some(*t))).map(|t| text_of(Some(t))) else { continue };
            let session_id = text_of(session.get("id"));
            if !turns.insert(format!("{session_id}:{turn_id}")) {
                continue;
            }
            if !captures.contains_key(&session_id) {
                let captured = self.captured_work_steps(ports, session)?;
                captures.insert(session_id.clone(), captured);
            }
            let text = captures.get(&session_id).and_then(Option::as_ref).and_then(|map| map.iter().find(|(turn, _)| *turn == turn_id)).map(|(_, text)| text.clone());
            if let Some(text) = text.filter(|t| !t.is_empty()) {
                steps.insert(text_of(row["message"].get("id")), text);
            }
        }
        let earlier_chat = has_earlier_chat(&mut PortDatabase { ports: &mut *ports }, agent_id, thread_id, history.reset_message_id.as_deref()).map_err(port_error)?;
        render_provider_handoff(redactor, &history, &names, &steps, branch, earlier_chat).map_err(|message| throw(&message))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn captured_step_files() {
        assert_eq!(decode_captured_steps(r#"{"t2":"b","1":"a","x":3}"#), Ok(vec![("1".into(), "a".into()), ("t2".into(), "b".into())]));
        assert_eq!(decode_captured_steps("[1]"), Err("Invalid captured work steps.".into()));
        assert!(decode_captured_steps("{").unwrap_err().starts_with("JSON Parse error"));
    }

    fn counts(lifecycle: &ThreadLifecycle, agent_id: &str) -> (u32, u32) {
        let state = lifecycle.state();
        (state.pending_starts.get(agent_id).copied().unwrap_or(0), state.pending_main_starts.get(agent_id).copied().unwrap_or(0))
    }

    fn holds_nothing(lifecycle: &ThreadLifecycle) -> bool {
        let state = lifecycle.state();
        state.pending_starts.is_empty() && state.pending_main_starts.is_empty()
    }

    /// `holdRuntimeRefresh`: nested holds count, a side thread holds only the start count, a second call of a release
    /// function does nothing, and a count that reaches 0 is removed (the TS maps delete the key).
    #[test]
    fn refresh_holds_count_like_ts() {
        let mut lifecycle = ThreadLifecycle::default();
        let mut main = lifecycle.hold_runtime_refresh("a1", false);
        let mut side = lifecycle.hold_runtime_refresh("a1", true);
        let mut other = lifecycle.hold_runtime_refresh("a2", false);
        assert_eq!(counts(&lifecycle, "a1"), (2, 1));
        lifecycle.release_runtime_refresh(&mut main);
        lifecycle.release_runtime_refresh(&mut main);
        assert_eq!(counts(&lifecycle, "a1"), (1, 0));
        assert!(!lifecycle.state().pending_main_starts.contains_key("a1"));
        lifecycle.release_runtime_refresh(&mut side);
        assert!(!lifecycle.state().pending_starts.contains_key("a1"));
        assert_eq!(counts(&lifecycle, "a2"), (1, 1));
        lifecycle.release_runtime_refresh(&mut other);
        assert!(holds_nothing(&lifecycle));
    }

    /// Holds by handle: a release of an unknown handle does nothing; a handle used again before its release loses the
    /// earlier hold, which stays (a TS caller that drops a release function).
    #[test]
    fn refresh_holds_by_handle() {
        let mut lifecycle = ThreadLifecycle::default();
        lifecycle.hold_by_handle("h1".into(), "a1", false);
        lifecycle.release_by_handle("nope");
        assert_eq!(counts(&lifecycle, "a1"), (1, 1));
        lifecycle.hold_by_handle("h1".into(), "a1", true);
        assert_eq!(counts(&lifecycle, "a1"), (2, 1));
        lifecycle.release_by_handle("h1");
        lifecycle.release_by_handle("h1");
        assert_eq!(counts(&lifecycle, "a1"), (1, 1));
        assert_ne!(lifecycle.new_hold_handle(), lifecycle.new_hold_handle());
    }

    /// Answers `conversation.isSideThread`; every other call fails (a defect) or panics.
    struct FailingPorts {
        panic: bool,
        calls: Vec<String>,
    }
    impl TurnPorts for FailingPorts {
        fn call(&mut self, name: &str, _args: &[Value]) -> crate::turn_lifecycle::PortResult {
            self.calls.push(name.to_string());
            if name == "conversation.isSideThread" {
                return Ok(json!(false));
            }
            if self.panic {
                panic!("port {name} panicked");
            }
            Err(crate::turn_lifecycle::PortError("{\"kind\":\"Error\",\"message\":\"host gone\"}".into()))
        }
        fn put_snapshot(&mut self, _agent_id: &str, _thread_id: &str, _snapshot: &Value) {}
    }

    /// `startProviderThread` releases its hold when the start fails and when it panics (`acquireUseRelease`), so the
    /// agent is not left "held" for idle release and runtime refreshes.
    #[test]
    fn a_failed_or_panicking_start_releases_its_hold() {
        let redactor = crate::redaction::Redactor::new();
        let agent = json!({ "id": "a1", "provider": "codex", "threadId": "pub-a1" });
        let client = Client::from_json(&json!({ "$client": "c1", "provider": "codex", "turnContext": true, "methods": [] })).unwrap();
        let mut lifecycle = ThreadLifecycle::default();
        let mut ports = FailingPorts { panic: false, calls: Vec::new() };
        let failed = lifecycle.start_provider_thread(&mut ports, &redactor, &agent, &client, "pub-a1", None);
        assert!(failed.is_err_and(|e| is_defect(&e)));
        assert!(ports.calls.len() > 1, "{:?}", ports.calls);
        assert!(holds_nothing(&lifecycle));

        let mut ports = FailingPorts { panic: true, calls: Vec::new() };
        let panicked = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| lifecycle.start_provider_thread(&mut ports, &redactor, &agent, &client, "pub-a1", None)));
        assert!(panicked.is_err());
        assert!(holds_nothing(&lifecycle));
    }
}
