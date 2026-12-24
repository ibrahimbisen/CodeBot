use super::*;
use crate::acp_callbacks::{elicitation_questions, elicitation_response, user_input_request};
use crate::acp_flavor::{OwnQuestion, RetryNotice, own_question};
use lifecycle::{PermissionStep, TurnRef};

/// A request of the agent that waits for the user.
pub(super) enum Pending {
    Permission { acp_id: Value, options: Value, turn: Option<TurnRef> },
    Elicitation { acp_id: Value, params: Value, turn: Option<TurnRef> },
    Question { acp_id: Value, own: Option<OwnQuestion>, asked: Vec<Value>, call: Option<(String, String)>, turn: Option<TurnRef> },
}

impl Pending {
    fn turn(&self) -> Option<&TurnRef> {
        match self {
            Pending::Permission { turn, .. } | Pending::Elicitation { turn, .. } | Pending::Question { turn, .. } => turn.as_ref(),
        }
    }

    /// The answer when the user gives none: `(request id of the agent, answer)`.
    fn unanswered(self) -> (Value, Value) {
        if let Some(turn) = self.turn() {
            turn.answered();
        }
        match self {
            Pending::Permission { acp_id, .. } => (acp_id, json!({"outcome": {"outcome": "cancelled"}})),
            Pending::Elicitation { acp_id, .. } => (acp_id, json!({"action": "cancel"})),
            Pending::Question { acp_id, own, asked, .. } => (acp_id, own.map_or_else(|| json!({}), |own| own.reply(&asked, &Value::Null))),
        }
    }
}

fn ended_tool_call(update: &Value) -> Option<&str> {
    let text = |key: &str| update.get(key).and_then(Value::as_str);
    (matches!(text("sessionUpdate"), Some("tool_call" | "tool_call_update")) && matches!(text("status"), Some("completed" | "failed")))
        .then(|| text("toolCallId"))
        .flatten()
}

impl AcpFacade {
    /// `lastActivityAt` and `modelRetries` after an update of the agent.
    pub(super) fn note_activity(guard: &mut Thread, timeout_retry: bool) {
        guard.model_retries = if timeout_retry { guard.model_retries + 1 } else { 0 };
        if guard.model_retries <= 1 {
            guard.last_activity = Instant::now();
        }
    }

    pub(super) fn retry_noticed(&self, notice: &RetryNotice) {
        let Some(held) = self.thread(&notice.session_id) else { return };
        let notes = {
            let mut guard = held.lock().unwrap();
            let Some(notes) = guard.mapper.as_mut().map(|mapper| mapper.retry_noticed(notice)).filter(|notes| !notes.is_empty()) else {
                return;
            };
            Self::note_activity(&mut guard, false);
            notes
        };
        self.emit_all(notes);
    }

    pub(super) fn handle_request(&self, acp_id: Value, method: &str, params: Value) {
        let client = &self.inner.client;
        match method {
            "session/request_permission" => {
                let session = params.get("sessionId").and_then(Value::as_str).unwrap_or("").to_string();
                if let Some(option_id) = self.media_permission(&params) {
                    let _ = client.respond(acp_id, json!({"outcome": {"outcome": "selected", "optionId": option_id}}));
                    return;
                }
                if self.inner.options.profile_generation || self.replaying(&session) {
                    let _ = client.respond(acp_id, json!({"outcome": {"outcome": "cancelled"}}));
                    return;
                }
                let (request, turn) = match self.permission_step(self.thread(&session).as_ref(), &params) {
                    PermissionStep::Cancel => {
                        let _ = client.respond(acp_id, json!({"outcome": {"outcome": "cancelled"}}));
                        return;
                    }
                    PermissionStep::Allow(option_id) => {
                        let _ = client.respond(acp_id, json!({"outcome": {"outcome": "selected", "optionId": option_id}}));
                        return;
                    }
                    PermissionStep::Ask(request, turn) => (request, turn),
                };
                let options = params.get("options").cloned().unwrap_or(Value::Null);
                self.ask(request.method, request.params, Pending::Permission { acp_id, options, turn });
            }
            "elicitation/create" => {
                let session = params.get("sessionId").and_then(Value::as_str).map(str::to_string);
                let (turn_id, turn) = self.asking_turn(session.as_deref());
                let mut asked = params.as_object().cloned().unwrap_or_default();
                asked.insert("questions".into(), Value::Array(elicitation_questions(&params)));
                let request = user_input_request("session/elicitation", &Value::Object(asked), session.as_deref(), &turn_id);
                self.ask("item/tool/requestUserInput", request, Pending::Elicitation { acp_id, params, turn });
            }
            _ => self.ask_user(acp_id, method, params),
        }
    }

    /// The answer that lets a client for pictures and videos run one of Grok's media tools once.
    fn media_permission(&self, params: &Value) -> Option<Value> {
        let options = &self.inner.options;
        if !(options.media_generation && options.profile_generation && self.inner.flavor == Flavor::Grok) {
            return None;
        }
        crate::grok_media::tool_kind(params.get("toolCall")?)?;
        let once = |option: &&Value| option.get("kind").and_then(Value::as_str) == Some("allow_once");
        params.get("options")?.as_array()?.iter().find(once)?.get("optionId").cloned()
    }

    /// `#requestUserInput` for the agent's own question methods (Grok) and for any method that carries `questions`.
    fn ask_user(&self, acp_id: Value, method: &str, params: Value) {
        let own = own_question(self.inner.flavor, method);
        let asked = match own {
            Some(own) => own.asked(&params),
            None => params.get("questions").and_then(Value::as_array).cloned().unwrap_or_default(),
        };
        if own.is_none() && !asked.iter().any(Value::is_object) {
            let _ = self.inner.client.respond_error(acp_id, -32601, "Method not found");
            return;
        }
        let session = params
            .get("sessionId")
            .and_then(Value::as_str)
            .map(str::to_string)
            .or_else(|| self.inner.threads.lock().unwrap().keys().next().cloned());
        if asked.is_empty() || session.as_deref().is_some_and(|session| self.replaying(session)) {
            let reply = own.map_or_else(|| json!({}), |own| own.reply(&asked, &Value::Null));
            let _ = self.inner.client.respond(acp_id, reply);
            return;
        }
        let (turn_id, turn) = self.asking_turn(session.as_deref());
        let call = params
            .get("toolCallId")
            .and_then(Value::as_str)
            .filter(|_| own.is_some())
            .and_then(|call| session.clone().map(|session| (session, call.to_string())));
        let mut request = params.as_object().cloned().unwrap_or_default();
        request.insert("questions".into(), Value::Array(asked.clone()));
        let request = user_input_request(method, &Value::Object(request), session.as_deref(), &turn_id);
        self.ask("item/tool/requestUserInput", request, Pending::Question { acp_id, own, asked, call, turn });
    }

    fn replaying(&self, session: &str) -> bool {
        self.inner.replays.lock().unwrap().contains_key(session)
    }

    fn asking_turn(&self, session: Option<&str>) -> (String, Option<TurnRef>) {
        let (turn_id, turn) = session.and_then(|session| self.thread(session)).map_or((None, None), |held| Self::question_turn(&held));
        (turn_id.unwrap_or_else(|| uuid::Uuid::new_v4().to_string()), turn)
    }

    fn ask(&self, method: &str, params: Value, pending: Pending) {
        let id = format!("acp-request-{}", self.inner.next_request.fetch_add(1, Ordering::Relaxed));
        self.inner.pending.lock().unwrap().insert(id.clone(), pending);
        self.emit(FacadeEvent::Request { id, method: method.into(), params });
    }

    /// Answer a [`FacadeEvent::Request`]. The result has the shape of the matching app answer
    /// (`{decision}` or `{permissions}` for approvals, `{answers}` for questions).
    pub fn respond(&self, request_id: &str, result: &Value) -> Result<(), ClientError> {
        let Some(pending) = self.inner.pending.lock().unwrap().remove(request_id) else {
            return Err(ClientError::NotRunning(format!("No open request {request_id}.")));
        };
        match pending {
            Pending::Permission { acp_id, options, turn } => {
                let outcome = Self::permission_answer(turn.as_ref(), &options, result);
                self.inner.client.respond(acp_id, outcome)
            }
            Pending::Elicitation { acp_id, params, turn } => {
                if let Some(turn) = &turn {
                    turn.answered();
                }
                self.inner.client.respond(acp_id, elicitation_response(&params, result))
            }
            Pending::Question { acp_id, own, asked, turn, .. } => {
                if let Some(turn) = &turn {
                    turn.answered();
                }
                let reply = match own {
                    Some(own) => own.reply(&asked, result.get("answers").unwrap_or(&Value::Null)),
                    None if result.is_object() => result.clone(),
                    None => json!({}),
                };
                self.inner.client.respond(acp_id, reply)
            }
        }
    }

    /// The tool call of a question ended, so the agent does not wait for the answer (`#openQuestionToolCalls`).
    pub(super) fn question_call_ended(&self, session: &str, update: &Value) {
        let Some(ended) = ended_tool_call(update) else { return };
        self.give_up(true, |pending| {
            matches!(pending, Pending::Question { call: Some((thread, call)), .. } if thread == session && call == ended)
        });
    }

    /// The user stopped the turn: the agent gets an answer for each open request of the turn, as ACP asks for.
    pub(super) fn cancel_requests(&self, held: &Arc<Mutex<Thread>>, serial: u64) {
        self.give_up(false, |pending| pending.turn().is_some_and(|turn| turn.is(held, serial)));
    }

    /// The agent ended: nobody waits for the open questions any more.
    pub(super) fn cancel_all_requests(&self) {
        self.give_up(false, |_| true);
    }

    fn give_up(&self, provider_stopped_waiting: bool, ended: impl Fn(&Pending) -> bool) {
        let open: Vec<(String, Pending)> = {
            let mut pending = self.inner.pending.lock().unwrap();
            let ids: Vec<String> = pending.iter().filter(|(_, pending)| ended(pending)).map(|(id, _)| id.clone()).collect();
            ids.into_iter().filter_map(|id| pending.remove(&id).map(|pending| (id, pending))).collect()
        };
        for (id, pending) in open {
            let (acp_id, answer) = pending.unanswered();
            let _ = self.inner.client.respond(acp_id, answer);
            self.emit(FacadeEvent::RequestCancelled { id, provider_stopped_waiting });
        }
    }
}
