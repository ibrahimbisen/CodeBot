use super::*;
use crate::acp_failure::failure_text;
use crate::acp_flavor::{has_lost_turns, hermes_lost_turns, session_still_active};
use crate::acp_turn::ToolFacts;
use crate::process::{SpawnTarget, batch_argument};

pub const SESSION_ID_ARGUMENT: &str = "{sessionId}";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunCommand {
    pub executable: String,
    pub args: Vec<String>,
    pub windows_verbatim: bool,
}

impl RunCommand {
    pub fn for_session(&self, session: &str) -> SpawnTarget {
        let (placeholder, value) = if self.windows_verbatim {
            (batch_argument(SESSION_ID_ARGUMENT), batch_argument(session))
        } else {
            (SESSION_ID_ARGUMENT.to_string(), session.to_string())
        };
        SpawnTarget {
            command: self.executable.clone(),
            args: self.args.iter().map(|argument| argument.replace(&placeholder, &value)).collect(),
            windows_verbatim: self.windows_verbatim,
        }
    }
}

pub(super) struct TurnRef {
    thread: Arc<Mutex<Thread>>,
    serial: u64,
}

impl TurnRef {
    pub(super) fn is(&self, held: &Arc<Mutex<Thread>>, serial: u64) -> bool {
        self.serial == serial && Arc::ptr_eq(&self.thread, held)
    }

    fn ended(&self) -> bool {
        let guard = self.thread.lock().unwrap();
        guard.turn_serial != self.serial || guard.mapper.as_ref().is_none_or(|mapper| mapper.is_stopped() || mapper.is_completing())
    }

    pub(super) fn answered(&self) {
        let mut guard = self.thread.lock().unwrap();
        if guard.turn_serial == self.serial {
            guard.waiting = guard.waiting.saturating_sub(1);
            guard.last_activity = Instant::now();
        }
    }

    fn allowed(&self, call: &Value) {
        let mut guard = self.thread.lock().unwrap();
        if guard.turn_serial == self.serial
            && let Some(mapper) = guard.mapper.as_mut()
        {
            mapper.call_allowed(call);
        }
    }
}

pub(super) enum PermissionStep {
    Cancel,
    Allow(Value),
    Ask(crate::acp_callbacks::ApprovalRequest, Option<TurnRef>),
}

pub(super) type Started = tokio::sync::watch::Receiver<Option<Result<String, ClientError>>>;

impl AcpFacade {
    pub(super) fn turn_open(held: &Arc<Mutex<Thread>>, serial: u64) -> bool {
        let guard = held.lock().unwrap();
        guard.turn_serial == serial && guard.mapper.as_ref().is_some_and(|mapper| !mapper.is_completing())
    }

    pub(super) fn turn_running(held: &Arc<Mutex<Thread>>, serial: u64) -> bool {
        let guard = held.lock().unwrap();
        guard.turn_serial == serial && guard.mapper.as_ref().is_some_and(|mapper| !mapper.is_completing() && !mapper.is_stopped())
    }

    pub(super) fn recovering(held: &Arc<Mutex<Thread>>) -> bool {
        let guard = held.lock().unwrap();
        guard.needs_resume && guard.mapper.is_none()
    }

    pub(super) fn begin_turn(guard: &mut Thread, mapper: TurnMapper) -> u64 {
        guard.mapper = Some(mapper);
        guard.turn_serial += 1;
        guard.waiting = 0;
        guard.model_retries = 0;
        guard.turn_serial
    }

    pub(super) fn tracked(held: &Arc<Mutex<Thread>>, guard: &mut Thread, reply: Reply) -> Reply {
        guard.open_prompts += 1;
        let (forward, tracked) = oneshot::channel();
        let held = held.clone();
        tokio::spawn(async move {
            let answer = reply.await;
            {
                let mut guard = held.lock().unwrap();
                guard.open_prompts = guard.open_prompts.saturating_sub(1);
            }
            if let Ok(answer) = answer {
                let _ = forward.send(answer);
            }
        });
        tracked
    }

    pub(super) fn track(held: &Arc<Mutex<Thread>>, reply: Reply) -> Reply {
        let mut guard = held.lock().unwrap();
        Self::tracked(held, &mut guard, reply)
    }

    /// The answer to a prompt. A turn has no time limit: only the stall clock ends a turn that is silent.
    pub(super) async fn prompt_answer(&self, reply: Reply) -> Result<Value, ClientError> {
        let answer = reply.await.map_err(|_| RpcError::Closed("closed".into()))??;
        self.inner.prompt_answered.store(true, Ordering::SeqCst);
        Ok(answer)
    }

    /// `#endFailingProcess`: end the agent process after a failure that only a new process repairs, but not while
    /// another chat works with it. `answered_first`: only when this process answered a prompt before.
    pub(super) fn end_failing_process(&self, session: &str, message: &str, answered_first: bool) {
        let others = |ids: Vec<String>| ids.iter().any(|id| id != session);
        let working = |thread: &Arc<Mutex<Thread>>| thread.lock().unwrap().mapper.is_some();
        let running: Vec<String> =
            self.inner.threads.lock().unwrap().iter().filter(|(_, thread)| working(thread)).map(|(id, _)| id.clone()).collect();
        let opening: Vec<String> = self.inner.opening_turns.lock().unwrap().keys().cloned().collect();
        if (answered_first && !self.inner.prompt_answered.load(Ordering::SeqCst))
            || !self.inner.starting.lock().unwrap().is_empty()
            || others(opening)
            || others(running)
        {
            return;
        }
        self.end_agent_process(text::with_provider(message, &self.inner.label));
    }

    pub(super) fn abandon_turn(&self, session: &str, held: &Arc<Mutex<Thread>>, serial: u64, status: &str, error: Option<String>, cause: Option<&'static str>) {
        if !self.is_live(session, held) {
            return;
        }
        let reopens = self.supports_session_resume() || self.loads_sessions();
        let notes = {
            let mut guard = held.lock().unwrap();
            if guard.turn_serial != serial || !guard.mapper.as_ref().is_some_and(|mapper| !mapper.is_completing()) {
                return;
            }
            if reopens {
                guard.needs_resume = true;
                guard.abandoned_turn = true;
            }
            let Some(mut mapper) = guard.mapper.take() else { return };
            let notes = mapper.finish_abandoned(status, error, cause);
            guard.config_options = mapper.config_options().to_vec();
            guard.context_used = mapper.context_used();
            guard.steer_replies.clear();
            Self::note_turn_end(&mut guard, &notes);
            self.with_history(guard.started_at, &mapper, notes)
        };
        self.emit_turn_end(session, Some(held), notes);
        if self.is_current(session, held) {
            self.mark_idle(session);
        }
    }

    pub(super) fn abandon_after_grace(&self, session: &str, held: &Arc<Mutex<Thread>>, serial: u64) {
        let facade = self.clone();
        let (session, held) = (session.to_string(), held.clone());
        let grace = self.inner.options.stop_grace;
        let closed = self.inner.closed.clone();
        tokio::spawn(async move {
            tokio::select! {
                _ = closed.cancelled() => {}
                _ = tokio::time::sleep(grace) => facade.abandon_turn(&session, &held, serial, "interrupted", None, None),
            }
        });
    }

    pub(super) fn stop_tool_loop(&self, session: &str, held: &Arc<Mutex<Thread>>, serial: u64) {
        let _ = self.inner.client.cancel(session);
        let message = text::with_provider(text::TOOL_LOOP_STOPPED, &self.inner.label);
        self.abandon_turn(session, held, serial, "failed", Some(message), Some("turn_limit"));
    }

    pub(super) fn end_stalled_turn(&self, session: &str, held: &Arc<Mutex<Thread>>, serial: u64, turn: &str, silent: Duration) {
        self.emit(FacadeEvent::Diagnostic(format!("{} sent nothing for {} ms; ending turn {turn}.", self.inner.label, silent.as_millis())));
        let _ = self.inner.client.cancel(session);
        let message = text::with_provider(text::TURN_STALLED, &self.inner.label);
        self.abandon_turn(session, held, serial, "failed", Some(message), Some("stalled"));
    }

    /// `#endIfUnresponsive`: a silent agent that does not answer a small request either is ended.
    pub(super) async fn end_if_unresponsive(&self) -> bool {
        if self.inner.probing.swap(true, Ordering::SeqCst) {
            return false;
        }
        let asked = json!({"cwd": self.inner.options.discovery_cwd});
        let answer = self.inner.client.request_with_timeout("session/list", asked, self.inner.options.request_timeout).await;
        self.inner.probing.store(false, Ordering::SeqCst);
        if !matches!(answer, Err(ClientError::Rpc(RpcError::Timeout { .. } | RpcError::TimedOut(_)))) || self.inner.closed.is_cancelled() {
            return false;
        }
        self.emit(FacadeEvent::Diagnostic(format!("{} did not answer session/list in time.", self.inner.label)));
        self.end_agent_process(text::with_provider(text::UNRESPONSIVE, &self.inner.label));
        true
    }

    /// `#endSilentTurn`: the agent lives, but the turn is silent for longer than any work takes.
    pub(super) fn end_silent_turn(&self, session: &str, held: &Arc<Mutex<Thread>>, serial: u64, turn: &str, started: std::time::SystemTime) -> bool {
        let limit = Duration::from_millis(flavor_value(self.inner.flavor, "silentTurnLimitMs").as_u64().unwrap_or(u64::MAX));
        let (silent, logged) = {
            let guard = held.lock().unwrap();
            let Some(mapper) = guard.mapper.as_ref().filter(|m| guard.turn_serial == serial && !m.is_completing() && !m.is_stopped()) else {
                return true;
            };
            if mapper.awaits_commands() {
                return false;
            }
            let silent = guard.last_activity.elapsed();
            if self.silence_limit(guard.waiting, mapper.open_tool_count(), guard.bridge_calls, limit).is_none_or(|limit| silent < limit) {
                return false;
            }
            (silent, mapper.silent_failure(started))
        };
        let Some(failure) = logged else {
            self.end_stalled_turn(session, held, serial, turn, silent);
            return true;
        };
        self.emit(FacadeEvent::Diagnostic(format!("{} sent nothing for {} ms; ending turn {turn}.", self.inner.label, silent.as_millis())));
        if let Some(line) = failure.logged {
            self.emit(FacadeEvent::Diagnostic(line));
        }
        let _ = self.inner.client.cancel(session);
        self.abandon_turn(session, held, serial, "failed", Some(failure.message), Some(failure.cause));
        true
    }

    pub(super) async fn discards_lost_turn(&self, result: &Result<Value, ClientError>, session: &str, held: &Arc<Mutex<Thread>>, serial: u64) -> bool {
        let Err(error) = result else { return false };
        if !has_lost_turns(self.inner.flavor) || !Self::turn_running(held, serial) {
            return false;
        }
        let Some(request) = request_error(error) else { return false };
        let (refused, unsent) = hermes_lost_turns(&failure_text(&FlavorError::Request(&request)));
        if !refused {
            return false;
        }
        let Some(command) = self.inner.options.lost_turns_command.as_ref() else { return false };
        if self.inner.client.run(&command.for_session(session), self.inner.options.request_timeout).await.is_err() {
            return false;
        }
        unsent && Self::turn_running(held, serial)
    }

    pub(super) async fn retry_unstarted(&self, session: &str, held: &Arc<Mutex<Thread>>, serial: u64, result: Result<Value, ClientError>, resend: &super::stale::Resend) -> Option<Result<Value, ClientError>> {
        let unstarted = {
            let mut guard = held.lock().unwrap();
            if guard.turn_serial != serial {
                return None;
            }
            let notes = match (&result, guard.mapper.as_ref()) {
                (_, None) => return None,
                (_, Some(mapper)) if mapper.is_completing() => return None,
                (Ok(response), Some(mapper)) if mapper.cancelled_unstarted(response) => Some(mapper.prompt_usage_notes(response)),
                _ => None,
            };
            if notes.is_some() {
                guard.last_activity = Instant::now();
            }
            notes
        };
        let Some(notes) = unstarted else { return Some(result) };
        self.emit_all(notes);
        let again = self.prompt_again(session, held, serial, resend).await;
        self.settle().await;
        let failed = {
            let mut guard = held.lock().unwrap();
            if guard.turn_serial != serial {
                return None;
            }
            let refused = match (&again, guard.mapper.as_ref()) {
                (_, None) => return None,
                (_, Some(mapper)) if mapper.is_completing() => return None,
                (Ok(response), Some(mapper)) => mapper.cancelled_unstarted(response) && !mapper.answer_optional(),
                _ => false,
            };
            if !refused {
                drop(guard);
                return Some(again);
            }
            let mut mapper = guard.mapper.take()?;
            let mut notes = again.as_ref().map(|response| mapper.prompt_usage_notes(response)).unwrap_or_default();
            notes.extend(mapper.finish_failed(text::with_provider(text::PROMPT_CANCELLED, &self.inner.label), "cancelled"));
            guard.config_options = mapper.config_options().to_vec();
            guard.context_used = mapper.context_used();
            guard.steer_replies.clear();
            Self::note_turn_end(&mut guard, &notes);
            self.with_history(guard.started_at, &mapper, notes)
        };
        self.emit_turn_end(session, Some(held), failed);
        if self.is_current(session, held) {
            self.mark_idle(session);
        }
        None
    }

    pub(super) fn permission_step(&self, held: Option<&Arc<Mutex<Thread>>>, params: &Value) -> PermissionStep {
        let confined = self.inner.options.confined;
        let Some(held) = held else {
            let turn_id = uuid::Uuid::new_v4().to_string();
            let context = PermissionContext { turn_id: &turn_id, facts: ToolFacts::default(), cwd: None, confine: confined };
            return PermissionStep::Ask(approval_request(params, &context), None);
        };
        let mut thread = held.lock().unwrap();
        thread.last_activity = Instant::now();
        if thread.needs_resume && thread.mapper.is_none() {
            return PermissionStep::Cancel;
        }
        let cwd = thread.cwd.clone();
        let (turn_id, facts) = match thread.mapper.as_ref() {
            None => {
                let turn_id = uuid::Uuid::new_v4().to_string();
                let context = PermissionContext { turn_id: &turn_id, facts: ToolFacts::default(), cwd: Some(&cwd), confine: confined };
                return PermissionStep::Ask(approval_request(params, &context), None);
            }
            Some(mapper) if mapper.is_stopped() || mapper.is_completing() => return PermissionStep::Cancel,
            Some(mapper) => {
                let id = params.get("toolCall").and_then(|c| c.get("toolCallId")).and_then(Value::as_str).unwrap_or("");
                (mapper.turn_id().to_string(), mapper.tool_facts(id))
            }
        };
        let call = params.get("toolCall").cloned().unwrap_or(Value::Null);
        let tool_kind = call.get("kind").and_then(Value::as_str).or(facts.kind.as_deref()).unwrap_or("");
        let kind = match tool_kind {
            "execute" => "command",
            "edit" | "delete" | "move" => "file-change",
            _ => "permissions",
        };
        let names_server = self.flag("mcpCallInputNamesServer") == json!(true);
        let without_card = ((confined || self.flag("bridgeToolsWithoutCard") == json!(true))
            && Self::calls_bridge_tool(&thread, &call, kind, &facts, names_server))
            || (confined && Self::runs_confined_command(&call, kind, &facts, names_server));
        if without_card
            && let Some(allow) = params
                .get("options")
                .and_then(Value::as_array)
                .and_then(|options| options.iter().find(|o| o.get("kind").and_then(Value::as_str) == Some("allow_once")))
        {
            return PermissionStep::Allow(allow.get("optionId").cloned().unwrap_or(Value::Null));
        }
        let request = approval_request(params, &PermissionContext { turn_id: &turn_id, facts, cwd: Some(&cwd), confine: confined });
        if let Some(mapper) = thread.mapper.as_mut() {
            mapper.mark_answered();
        }
        thread.waiting += 1;
        PermissionStep::Ask(request, Some(TurnRef { thread: held.clone(), serial: thread.turn_serial }))
    }

    /// `runsConfinedCommand`: a command of a process in a sandbox, not a call to an MCP server.
    fn runs_confined_command(call: &Value, kind: &str, facts: &ToolFacts, names_server: bool) -> bool {
        let input = call.get("rawInput").filter(|input| !input.is_null()).or(facts.raw_input.as_ref());
        kind == "command" && !(names_server && input.is_some_and(|input| input.get("ServerName").is_some()))
    }

    pub(super) fn question_turn(held: &Arc<Mutex<Thread>>) -> (Option<String>, Option<TurnRef>) {
        let mut thread = held.lock().unwrap();
        thread.last_activity = Instant::now();
        let Some(mapper) = thread.mapper.as_mut() else { return (None, None) };
        mapper.mark_answered();
        let turn_id = mapper.turn_id().to_string();
        thread.waiting += 1;
        (Some(turn_id), Some(TurnRef { thread: held.clone(), serial: thread.turn_serial }))
    }

    pub(super) fn permission_answer(turn: Option<&TurnRef>, asked: &Value, result: &Value) -> Value {
        let ended = turn.is_some_and(TurnRef::ended);
        if let Some(turn) = turn {
            turn.answered();
        }
        if ended {
            return json!({"outcome": {"outcome": "cancelled"}});
        }
        let outcome = permission_outcome(asked.get("options").unwrap_or(&Value::Null), Some(result));
        if let Some(turn) = turn
            && approval_accepted(Some(result))
            && outcome["outcome"]["outcome"] == "selected"
        {
            turn.allowed(asked.get("toolCall").unwrap_or(&Value::Null));
        }
        outcome
    }

    pub(super) async fn reopen_thread(&self, thread_id: &str, held: &Arc<Mutex<Thread>>) -> Result<String, ClientError> {
        let open = {
            let guard = held.lock().unwrap();
            OpenParams {
                developer_instructions: Some(guard.instructions.text.clone()),
                dynamic_tools: guard.dynamic_tools.clone(),
                workspace_roots: guard.workspace_roots.clone(),
                workspace_roots_given: true,
                computer_use_off: guard.computer_use_off,
                model: guard.current_model.clone(),
                effort: None,
                ..guard.open.clone()
            }
        };
        self.thread_resume(thread_id, &open).await
    }

    pub(super) async fn start_resumed(&self, thread_id: &str, held: Option<Arc<Mutex<Thread>>>, recovering: bool, open: &OpenParams) -> Result<String, ClientError> {
        let (done, started) = {
            let mut starting = self.inner.starting.lock().unwrap();
            if let Some(started) = starting.get(thread_id) {
                (None, started.clone())
            } else {
                let (done, started) = tokio::sync::watch::channel(None);
                starting.insert(thread_id.to_string(), started.clone());
                (Some(done), started)
            }
        };
        let Some(done) = done else {
            let mut started = started;
            return match started.wait_for(Option::is_some).await {
                Ok(result) => result.clone().unwrap_or_else(|| Err(ClientError::NotRunning(format!("Unknown ACP session: {thread_id}")))),
                Err(_) => Err(ClientError::NotRunning(format!("Unknown ACP session: {thread_id}"))),
            };
        };
        let facade = self.clone();
        let (id, open) = (thread_id.to_string(), open.clone());
        let task = tokio::spawn(async move {
            let result = facade.open_resumed(&id, held, recovering, &open).await;
            {
                let mut starting = facade.inner.starting.lock().unwrap();
                if starting.get(&id).is_some_and(|current| current.same_channel(&started)) {
                    starting.remove(&id);
                }
            }
            done.send_replace(Some(result.clone()));
            result
        });
        task.await.unwrap_or_else(|_| Err(ClientError::NotRunning(format!("Unknown ACP session: {thread_id}"))))
    }

    async fn open_resumed(&self, thread_id: &str, held: Option<Arc<Mutex<Thread>>>, recovering: bool, open: &OpenParams) -> Result<String, ClientError> {
        let watching = held.as_ref().is_some_and(|held| held.lock().unwrap().background_until.is_some());
        let forced = self.forced_close().get("_meta").is_some();
        let released = self.inner.released.lock().unwrap().contains_key(thread_id);
        if (recovering && self.closes_sessions() && !self.supports_session_resume() && !watching)
            || (held.is_none() && self.loads_sessions() && forced && !released)
        {
            self.stop_thread_subagents(thread_id);
            self.close_session_now(thread_id).await;
        }
        let opened = self.open_session(Some(thread_id), open).await;
        match (opened, held.as_ref().filter(|_| recovering)) {
            (Err(error), Some(held)) if self.refused_as_active(held, open, &error) => self.reopen_active_session(thread_id, held, open).await,
            (opened, _) => opened,
        }
    }

    fn refused_as_active(&self, held: &Arc<Mutex<Thread>>, open: &OpenParams, error: &ClientError) -> bool {
        let Some(request) = request_error(error) else { return false };
        let guard = held.lock().unwrap();
        let roots_changed = self.accepts_additional_directories()
            && open.workspace_roots_given
            && guard.workspace_roots.join("\n") != open.workspace_roots.join("\n");
        guard.abandoned_turn
            && guard.computer_use_off == open.computer_use_off
            && !roots_changed
            && session_still_active(self.inner.flavor, &FlavorError::Request(&request))
    }

    async fn reopen_active_session(&self, thread_id: &str, held: &Arc<Mutex<Thread>>, open: &OpenParams) -> Result<String, ClientError> {
        if held.lock().unwrap().background_until.is_some() {
            return self.keep_active_session(thread_id, held, open).await;
        }
        self.stop_thread_subagents(thread_id);
        let _ = self.inner.client.cancel(thread_id);
        self.close_session_now(thread_id).await;
        match self.open_session(Some(thread_id), open).await {
            Err(error) if self.refused_as_active(held, open, &error) => self.keep_active_session(thread_id, held, open).await,
            opened => opened,
        }
    }

    async fn keep_active_session(&self, thread_id: &str, held: &Arc<Mutex<Thread>>, open: &OpenParams) -> Result<String, ClientError> {
        {
            let mut guard = held.lock().unwrap();
            if guard.open_prompts > 0 {
                return Err(ClientError::AcpSessionBusy(self.inner.label.clone()));
            }
            if let Some(text) = &open.developer_instructions {
                guard.instructions.text = text.clone();
            }
        }
        self.apply_config(held, thread_id, open.model.as_deref(), open.effort.as_deref(), false).await?;
        let mut guard = held.lock().unwrap();
        guard.needs_resume = false;
        guard.abandoned_turn = false;
        Ok(thread_id.to_string())
    }

    async fn close_session_now(&self, thread_id: &str) {
        let mut params = json!({"sessionId": thread_id});
        if let Some(extra) = self.forced_close().as_object() {
            params.as_object_mut().unwrap().extend(extra.clone());
        }
        let _ = self.inner.client.request_with_timeout("session/close", params, self.inner.options.request_timeout).await;
    }
}
