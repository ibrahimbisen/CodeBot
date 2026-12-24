use super::*;
use crate::acp_background::{
    ShownTail, is_tool_update, plan_background, replayed_text, same_js_value, shown_entry_id, starts_background_task, with_shown_text,
};
use crate::acp_failure::failure_text;
use crate::acp_flavor::kimi_starts_task;

const STOPPED_OUTPUT: Duration = Duration::from_secs(30);

/// `ACP_WORK_HOLD_MAX_MS`.
const WORK_HOLD_MAX_MS: f64 = 4.0 * 60.0 * 60_000.0;

pub(super) struct OpeningTurn {
    facade: AcpFacade,
    thread_id: String,
}

impl Drop for OpeningTurn {
    fn drop(&mut self) {
        let mut opening = self.facade.inner.opening_turns.lock().unwrap();
        if let Some(count) = opening.get_mut(&self.thread_id) {
            *count -= 1;
            if *count == 0 {
                opening.remove(&self.thread_id);
            }
        }
    }
}

struct ReplayRelease {
    facade: AcpFacade,
    session: String,
    held: Arc<Mutex<Thread>>,
    token: u64,
    done: tokio::sync::watch::Sender<bool>,
    waiters: tokio::sync::watch::Receiver<bool>,
}

impl ReplayRelease {
    fn stop_capture(&self) -> Vec<Value> {
        let mut replays = self.facade.inner.background_replays.lock().unwrap();
        if replays.get(&self.session).is_some_and(|(token, _)| *token == self.token) {
            return replays.remove(&self.session).map(|(_, captured)| captured).unwrap_or_default();
        }
        Vec::new()
    }

    fn finish(self) {
        self.stop_capture();
        {
            let mut guard = self.held.lock().unwrap();
            if guard.background_replay.as_ref().is_some_and(|current| current.same_channel(&self.waiters)) {
                guard.background_replay = None;
            }
        }
        let _ = self.done.send(true);
    }
}

fn replay_failure(error: &ClientError) -> String {
    match request_error(error) {
        Some(request) => failure_text(&FlavorError::Request(&request)),
        None => error.to_string(),
    }
}

impl AcpFacade {
    pub(super) fn open_turn(&self, thread_id: &str) -> OpeningTurn {
        *self.inner.opening_turns.lock().unwrap().entry(thread_id.to_string()).or_insert(0) += 1;
        OpeningTurn { facade: self.clone(), thread_id: thread_id.to_string() }
    }

    fn turn_opening(&self, thread_id: &str) -> bool {
        self.inner.opening_turns.lock().unwrap().contains_key(thread_id)
    }

    fn tracks_background(&self) -> bool {
        self.flag("unsentBackgroundTurns") == json!(true)
    }

    fn task_turns(&self) -> bool {
        self.flag("unsentTaskTurns") == json!(true)
    }

    pub(super) fn is_current(&self, session: &str, held: &Arc<Mutex<Thread>>) -> bool {
        self.thread(session).is_some_and(|thread| Arc::ptr_eq(&thread, held))
    }

    /// The thread is current, or the app closed it during the turn that still runs on it: the turn still ends
    /// (`#completeTurn` checks the turn, not the thread list).
    pub(super) fn is_live(&self, session: &str, held: &Arc<Mutex<Thread>>) -> bool {
        self.is_current(session, held) || self.inner.detached.lock().unwrap().iter().any(|(_, thread)| Arc::ptr_eq(thread, held))
    }

    pub(super) fn next_started_at(&self) -> f64 {
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs_f64()).unwrap_or(0.0);
        let mut last = self.inner.last_turn_started.lock().unwrap();
        *last = now.max(*last + 0.001);
        *last
    }

    pub(super) fn note_turn_end(guard: &mut Thread, notes: &[Notification]) {
        let stopped = notes.iter().any(|note| {
            note.method == "turn/completed" && note.params.pointer("/turn/status").and_then(Value::as_str) != Some("completed")
        });
        if stopped {
            guard.background_skip_until = Some(Instant::now() + STOPPED_OUTPUT);
        }
    }

    pub(super) fn apply_update(&self, session: &str, thread: &Arc<Mutex<Thread>>, guard: &mut Thread, update: &Value) -> Vec<Notification> {
        let Some(completing) = guard.mapper.as_ref().map(TurnMapper::is_completing) else { return Vec::new() };
        let kind = update.get("sessionUpdate").and_then(Value::as_str).unwrap_or("");
        let reaches_turn = !completing && !matches!(kind, "config_option_update" | "usage_update" | "compaction_update");
        let watch = reaches_turn && self.tracks_background() && self.note_shown(guard, update);
        let notes = guard.mapper.as_mut().map(|mapper| mapper.update(update)).unwrap_or_default();
        if watch {
            self.watch_background(session, thread, guard);
        }
        notes
    }

    fn note_shown(&self, guard: &mut Thread, update: &Value) -> bool {
        let task_turns = self.task_turns();
        match shown_entry_id(update, task_turns).filter(|id| !id.is_empty()) {
            None if task_turns => with_shown_text(&mut guard.shown_tail, update),
            None => {}
            Some(id) => {
                if task_turns && !guard.shown_ids.contains(&id) {
                    guard.shown_tail = ShownTail::default();
                }
                guard.shown_ids.insert(id);
            }
        }
        if !is_tool_update(update) {
            return false;
        }
        let completed = update.get("status").and_then(Value::as_str) == Some("completed");
        let tool_call = update.get("toolCallId").and_then(Value::as_str).unwrap_or("");
        (completed && starts_background_task(update.get("rawOutput")))
            || (task_turns && kimi_starts_task(tool_call, update.get("rawInput").unwrap_or(&Value::Null)))
    }

    fn watch_background(&self, session: &str, thread: &Arc<Mutex<Thread>>, guard: &mut Thread) {
        if !self.loads_sessions() {
            return;
        }
        let watching = guard.background_until.is_some();
        guard.background_until = Some(Instant::now() + self.inner.options.background_watch);
        if watching {
            return;
        }
        Self::hold_for_turn(guard);
        let facade = self.clone();
        let (session, held) = (session.to_string(), thread.clone());
        tokio::spawn(async move { facade.watch_background_turns(session, held).await });
    }

    /// `#runningBackgroundSubagents`: the start times of the background subagents that run in the chat.
    fn background_subagents(&self, thread_id: &str) -> Vec<String> {
        self.inner.subagents.lock().unwrap().running_background_starts(thread_id)
    }

    /// `#heldByBackgroundSubagent`: a background subagent keeps the chat open, for [`WORK_HOLD_MAX_MS`] at most.
    pub(super) fn held_by_background_subagent(&self, thread_id: &str) -> bool {
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() as f64).unwrap_or(0.0);
        let since = codebot_runtime::routine_timer::iso_ms(now - WORK_HOLD_MAX_MS);
        self.background_subagents(thread_id).into_iter().any(|started| started > since)
    }

    /// `runsBackgroundWork()`: work of a chat goes on after its turn. The app does not stop the agent process then.
    pub fn runs_background_work(&self) -> bool {
        let threads: Vec<_> = self.inner.threads.lock().unwrap().iter().map(|(id, thread)| (id.clone(), thread.clone())).collect();
        threads.iter().any(|(id, thread)| thread.lock().unwrap().background_until.is_some() || self.held_by_background_subagent(id))
    }

    async fn watch_background_turns(self, session: String, held: Arc<Mutex<Thread>>) {
        let stall = self.inner.options.turn_stall.unwrap_or(DEFAULT_TURN_STALL);
        loop {
            let kept = self.is_current(&session, &held);
            let subagent = kept && self.held_by_background_subagent(&session);
            {
                let mut guard = held.lock().unwrap();
                let watching = kept
                    && (subagent
                        || guard.background_until.is_some_and(|until| Instant::now() < until)
                        || guard.mapper.as_ref().is_some_and(TurnMapper::is_unprompted));
                if !watching {
                    guard.background_until = None;
                    guard.background_updated_at = None;
                    break;
                }
            }
            tokio::time::sleep(self.inner.options.background_poll).await;
            let (prompted, cwd) = {
                let guard = held.lock().unwrap();
                (guard.mapper.as_ref().is_some_and(|mapper| !mapper.is_unprompted()), guard.cwd.clone())
            };
            if prompted || self.turn_opening(&session) {
                continue;
            }
            let subagent_runs = !self.background_subagents(&session).is_empty();
            let updated_at = if subagent_runs { None } else { self.session_updated_at(&session, &cwd).await };
            if let Some(updated_at) = updated_at {
                let changed = held.lock().unwrap().background_updated_at.as_ref().is_none_or(|seen| !same_js_value(&updated_at, seen));
                if changed {
                    match self.replay_background(&session, &held).await {
                        Ok(true) => {
                            let mut guard = held.lock().unwrap();
                            guard.background_updated_at = Some(updated_at);
                            let until = Instant::now() + self.inner.options.background_watch;
                            guard.background_until = Some(guard.background_until.map_or(until, |current| current.max(until)));
                        }
                        Ok(false) => {}
                        Err(reason) => self.emit(FacadeEvent::Diagnostic(format!("ACP background replay failed: {reason}"))),
                    }
                }
            }
            self.end_quiet_background_turn(&session, &held, stall);
        }
        if self.is_current(&session, &held) && held.lock().unwrap().mapper.is_none() {
            self.mark_idle(&session);
        }
    }

    fn end_quiet_background_turn(&self, session: &str, held: &Arc<Mutex<Thread>>, stall: Duration) {
        let notes = {
            let mut guard = held.lock().unwrap();
            let quiet = guard.mapper.as_ref().is_some_and(|mapper| {
                let limit = if mapper.open_tool_count() > 0 { stall } else { self.inner.options.background_quiet };
                mapper.is_unprompted() && !mapper.is_completing() && guard.waiting == 0 && guard.last_activity.elapsed() >= limit
            });
            if !quiet {
                return;
            }
            self.complete_unprompted(&mut guard, "completed")
        };
        self.emit_thread(session, notes);
        if self.is_current(session, held) {
            self.mark_idle(session);
        }
    }

    pub(super) fn complete_unprompted(&self, guard: &mut Thread, status: &str) -> Vec<Notification> {
        let Some(mut mapper) = guard.mapper.take() else { return Vec::new() };
        let notes = mapper.finish_unprompted(status);
        guard.config_options = mapper.config_options().to_vec();
        guard.context_used = mapper.context_used();
        guard.steer_replies.clear();
        Self::note_turn_end(guard, &notes);
        self.with_history(guard.started_at, &mapper, notes)
    }

    async fn session_updated_at(&self, session: &str, cwd: &str) -> Option<Value> {
        let response = self
            .inner
            .client
            .request_with_timeout("session/list", json!({"cwd": cwd}), self.inner.options.request_timeout)
            .await
            .ok()?;
        response
            .get("sessions")?
            .as_array()?
            .iter()
            .find(|entry| entry.get("sessionId").and_then(Value::as_str) == Some(session))?
            .get("updatedAt")
            .filter(|value| !value.is_null())
            .cloned()
    }

    async fn replay_background(&self, session: &str, held: &Arc<Mutex<Thread>>) -> Result<bool, String> {
        let (done, waiters, open) = {
            let mut guard = held.lock().unwrap();
            if guard.background_replay.is_some()
                || self.turn_opening(session)
                || guard.mapper.as_ref().is_some_and(|mapper| !mapper.is_unprompted())
            {
                return Ok(false);
            }
            let (done, waiters) = tokio::sync::watch::channel(false);
            guard.background_replay = Some(waiters.clone());
            (done, waiters, guard.open.clone())
        };
        let token = self.inner.background_token.fetch_add(1, Ordering::SeqCst);
        self.inner.background_replays.lock().unwrap().insert(session.to_string(), (token, Vec::new()));
        let release = ReplayRelease { facade: self.clone(), session: session.to_string(), held: held.clone(), token, done, waiters };
        let mut reply = match self.inner.client.send_request("session/load", self.session_params(Some(session), &open)) {
            Ok(reply) => reply,
            Err(error) => {
                release.finish();
                return Err(replay_failure(&error));
            }
        };
        match tokio::time::timeout(self.inner.options.request_timeout, &mut reply).await {
            Ok(answer) => {
                self.settle().await;
                let captured = release.stop_capture();
                let outcome = match answer {
                    Ok(Ok(_)) => Ok(true),
                    Ok(Err(error)) => Err(replay_failure(&ClientError::Rpc(error))),
                    Err(_) => Err(RpcError::Closed("closed".into()).to_string()),
                };
                if outcome.is_ok() {
                    self.apply_background_entries(session, held, captured);
                }
                release.finish();
                outcome
            }
            Err(_) => {
                let facade = self.clone();
                tokio::spawn(async move {
                    let _ = reply.await;
                    facade.settle().await;
                    release.finish();
                });
                Err(format!("{} request timed out: session/load", self.inner.label))
            }
        }
    }

    fn apply_background_entries(&self, session: &str, held: &Arc<Mutex<Thread>>, loaded: Vec<Value>) {
        let task_turns = self.task_turns();
        let notes = {
            let mut guard = held.lock().unwrap();
            let Some(plan) = plan_background(loaded, task_turns, &guard.shown_ids, &guard.shown_tail) else { return };
            if guard.background_skip_until.is_some_and(|until| Instant::now() < until) {
                for id in plan.fresh.iter().filter(|id| !id.is_empty()) {
                    guard.shown_ids.insert(id.clone());
                }
                if task_turns && !plan.fresh.is_empty() {
                    guard.shown_tail = ShownTail::default();
                }
                return;
            }
            let open = guard.mapper.as_ref().filter(|mapper| mapper.is_unprompted());
            let growing = open.and_then(TurnMapper::text_message_id).map(str::to_string);
            let grown = growing.as_deref().map(|id| replayed_text(&plan.updates, id)).unwrap_or_default();
            let added = match open {
                Some(mapper) => grown.strip_prefix(mapper.shown_text()).unwrap_or("").to_string(),
                None => String::new(),
            };
            let open_tools = open.is_some_and(|mapper| mapper.open_tool_count() > 0);
            let was_open = open.is_some();
            if plan.fresh.is_empty() && !open_tools && added.is_empty() {
                return;
            }
            let mut notes = if was_open { Vec::new() } else { self.begin_unprompted(session, &mut guard) };
            if let Some(growing) = growing.filter(|_| !added.is_empty()) {
                let chunk = json!({"sessionUpdate": "agent_message_chunk", "messageId": growing, "content": {"type": "text", "text": added}});
                notes.extend(self.apply_update(session, held, &mut guard, &chunk));
            }
            for (update, id) in plan.updates.iter().zip(&plan.ids) {
                let Some(id) = id.as_deref().filter(|id| !id.is_empty()) else { continue };
                let item = if is_tool_update(update) { update.get("toolCallId").and_then(Value::as_str).unwrap_or(id) } else { id };
                let open_item = guard.mapper.as_ref().is_some_and(|mapper| mapper.has_tool_item(item));
                if plan.fresh.contains(id) || open_item {
                    notes.extend(self.apply_update(session, held, &mut guard, update));
                }
            }
            guard.last_activity = Instant::now();
            notes
        };
        self.emit_thread(session, notes);
    }

    fn begin_unprompted(&self, session: &str, guard: &mut Thread) -> Vec<Notification> {
        let mapper = TurnMapper::new_unprompted(TurnOptions {
            thread_id: session.to_string(),
            turn_id: uuid::Uuid::new_v4().to_string(),
            flavor: self.inner.flavor,
            label: self.inner.label.clone(),
            config_options: guard.config_options.clone(),
            context_used: guard.context_used,
            answer_optional: true,
        })
        .with_subagents(self.subagent_hook());
        let start = mapper.start();
        guard.started_at = self.next_started_at();
        Self::begin_turn(guard, mapper);
        Self::hold_for_turn(guard);
        guard.last_activity = Instant::now();
        guard.steer_replies.clear();
        start
    }

    pub fn turn_interrupt(&self, thread_id: &str, turn_id: Option<&str>) -> Result<Value, ClientError> {
        let not_running = if turn_id.is_some() { json!({"turnActive": false}) } else { json!({}) };
        if self.inner.released.lock().unwrap().contains_key(thread_id) && self.thread(thread_id).is_none() {
            return Ok(not_running);
        }
        let thread = self.thread(thread_id).ok_or_else(|| message_error(format!("Unknown ACP session: {thread_id}")))?;
        let mut guard = thread.lock().unwrap();
        let Some(mapper) = guard.mapper.as_mut().filter(|mapper| turn_id.is_none_or(|id| mapper.turn_id() == id)) else {
            return Ok(not_running);
        };
        mapper.mark_stopped();
        if !mapper.is_unprompted() {
            let serial = guard.turn_serial;
            drop(guard);
            let at_once = self.flag("cancelLocallyThenResume") == json!(true);
            if !at_once {
                self.abandon_after_grace(thread_id, &thread, serial);
            }
            let cancelled = self.inner.client.cancel(thread_id);
            self.cancel_requests(&thread, serial);
            if at_once {
                self.abandon_turn(thread_id, &thread, serial, "interrupted", None, None);
            }
            cancelled?;
            return Ok(json!({}));
        }
        mapper.abandon();
        let serial = guard.turn_serial;
        let _ = self.inner.client.cancel(thread_id);
        let notes = self.complete_unprompted(&mut guard, "interrupted");
        drop(guard);
        self.cancel_requests(&thread, serial);
        self.emit_thread(thread_id, notes);
        self.mark_idle(thread_id);
        Ok(json!({}))
    }
}
