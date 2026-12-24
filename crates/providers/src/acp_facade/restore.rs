use super::*;
use crate::acp_flavor::{load_instead_of_resume_missing, lost_server_until_restart, refuses_until_restart, server_lost, session_busy};
use crate::acp_opencode::{RestoreFailure, restore_failure};

const START_RETRY: Duration = Duration::from_millis(2_000);
const LIST_RETRY: Duration = Duration::from_millis(500);
const LIST_PAGES: usize = 50;
const EXIT_REPORT_WAIT: Duration = Duration::from_millis(2_000);

#[derive(PartialEq, Eq)]
enum Listing {
    Listed,
    Absent,
    Unknown,
}

fn missing(thread_id: &str) -> ClientError {
    message_error(format!("ACP session not found: {thread_id}"))
}

impl AcpFacade {
    /// `#whileProcessWrites`: a session may take long to open, because the agent can load a long chat. Only an agent that
    /// wrote nothing for the stall limit, while no turn waits for a tool or the user, is ended.
    pub(super) async fn while_agent_writes(&self, method: &str, params: Value) -> Result<Value, ClientError> {
        let mut reply = self.inner.client.send_request(method, params)?;
        let limit = self.inner.options.turn_stall.unwrap_or(DEFAULT_TURN_STALL);
        let started = tokio::time::Instant::now();
        loop {
            let silent = started.max(self.inner.client.last_output()).elapsed();
            if silent >= limit && !self.a_turn_waits() {
                break;
            }
            tokio::select! {
                answer = &mut reply => {
                    return Ok(answer.map_err(|_| RpcError::Closed("closed".into()))??);
                }
                () = tokio::time::sleep(if silent < limit { limit - silent } else { limit }) => {}
            }
        }
        let message = text::with_provider(text::UNRESPONSIVE, &self.inner.label);
        self.emit(FacadeEvent::Diagnostic(format!("{} wrote nothing during {method}; ending its process.", self.inner.label)));
        self.end_agent_process(message.clone());
        Err(ClientError::Rpc(RpcError::TimedOut(message)))
    }

    /// A running turn waits for a tool or for the user, so a silent agent is no sign of a problem.
    fn a_turn_waits(&self) -> bool {
        let threads: Vec<_> = self.inner.threads.lock().unwrap().values().cloned().collect();
        threads.iter().any(|thread| {
            let guard = thread.lock().unwrap();
            guard.mapper.as_ref().is_some_and(|mapper| guard.waiting > 0 || mapper.open_tool_count() > 0)
        })
    }

    /// `#restoreSession`: open a stored session again, with the recovery that the agent needs.
    pub(super) async fn restore(&self, thread_id: &str, open: &OpenParams) -> Result<Value, ClientError> {
        let resumes = self.supports_session_resume();
        if !resumes && !self.loads_sessions() {
            return Err(message_error(format!("Unknown ACP session: {thread_id}")));
        }
        let method = if resumes { "session/resume" } else { "session/load" };
        let params = self.session_params(Some(thread_id), open);
        let failure = match self.while_agent_writes(method, params.clone()).await {
            Ok(response) if !resumes && self.loads_instead_of_resume() && load_instead_of_resume_missing(&response) => return Err(missing(thread_id)),
            Ok(response) => return Ok(response),
            Err(error) => error,
        };
        if self.not_found(&failure, thread_id) {
            return Err(missing(thread_id));
        }
        let Some(request) = request_error(&failure) else { return Err(failure) };
        if session_busy(self.inner.flavor, &FlavorError::Request(&request)) {
            return Err(ClientError::AcpSessionBusy(self.inner.label.clone()));
        }
        match self.restore_recovery(&request, resumes) {
            None => Err(failure),
            Some(RestoreFailure::WaitForStart) => {
                tokio::time::sleep(START_RETRY).await;
                self.while_agent_writes(method, params).await
            }
            Some(RestoreFailure::ConfirmMissing) => {
                let absent = self.session_listing(thread_id, &open.cwd).await == Listing::Absent;
                Err(if absent { missing(thread_id) } else { failure })
            }
            Some(RestoreFailure::ListSessions) => {
                if self.session_listing(thread_id, &open.cwd).await == Listing::Absent {
                    return Err(missing(thread_id));
                }
                tokio::time::sleep(LIST_RETRY).await;
                let again = self.while_agent_writes(method, params).await;
                let same = again
                    .as_ref()
                    .err()
                    .and_then(request_error)
                    .is_some_and(|request| self.restore_recovery(&request, resumes) == Some(RestoreFailure::ListSessions));
                if same { Err(message_error(crate::acp_opencode::text::SERVICE_FAILURE)) } else { again }
            }
        }
    }

    fn restore_recovery(&self, error: &RequestError, resumes: bool) -> Option<RestoreFailure> {
        let view = FlavorError::Request(error);
        match self.inner.flavor {
            Flavor::OpenCode if !self.inner.options.opencode_remote => restore_failure(&view, if resumes { "resume" } else { "load" }),
            Flavor::Grok => {
                let code = error.data.as_ref().and_then(|data| data.get("code")).and_then(Value::as_str);
                (error.code == -32603 && code == Some("FS_NOT_FOUND")).then_some(RestoreFailure::ConfirmMissing)
            }
            _ => None,
        }
    }

    /// `#sessionListing`: whether the agent still lists the session of this folder.
    async fn session_listing(&self, thread_id: &str, cwd: &str) -> Listing {
        if self.capability(&["agentCapabilities", "sessionCapabilities", "list"]).is_none_or(|list| list == json!(false)) {
            return Listing::Unknown;
        }
        let mut cursor: Option<String> = None;
        for _ in 0..LIST_PAGES {
            let mut params = json!({"cwd": cwd});
            if let Some(cursor) = &cursor {
                params["cursor"] = json!(cursor);
            }
            let Ok(response) = self.inner.client.request("session/list", params).await else { return Listing::Unknown };
            let Some(sessions) = response.get("sessions").and_then(Value::as_array) else { return Listing::Unknown };
            if sessions.iter().any(|entry| entry.get("sessionId").and_then(Value::as_str) == Some(thread_id)) {
                return Listing::Listed;
            }
            cursor = response.get("nextCursor").and_then(Value::as_str).filter(|next| !next.is_empty()).map(str::to_string);
            if cursor.is_none() {
                return Listing::Absent;
            }
        }
        Listing::Unknown
    }

    /// `#explainEnd` of a lost server: true when the agent process ends right after it said so.
    pub(super) async fn server_ended(&self, result: &Result<Value, ClientError>) -> bool {
        let lost = result
            .as_ref()
            .err()
            .and_then(request_error)
            .is_some_and(|request| server_lost(self.inner.flavor, &FlavorError::Request(&request)));
        if !lost || self.inner.options.opencode_remote {
            return false;
        }
        let deadline = Instant::now() + EXIT_REPORT_WAIT;
        while self.inner.client.is_running() && Instant::now() < deadline {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        !self.inner.client.is_running()
    }

    /// `refusesUntilRestart` and `lostServerUntilRestart`: the text for the end of a process that a new one must replace,
    /// and whether this process must have answered a prompt before.
    pub(super) fn failing_process(&self, error: &ClientError) -> Option<(&'static str, bool)> {
        let request = request_error(error)?;
        let view = FlavorError::Request(&request);
        if refuses_until_restart(self.inner.flavor, &view) {
            return Some((text::REFUSED_UNTIL_RESTART, true));
        }
        lost_server_until_restart(self.inner.flavor, &view).then_some((text::SERVER_LOST_ENDED, false))
    }

    /// `#forgetMissingSession(sessionId)`: the agent does not have the chat any more, so its next message opens a new one.
    pub(super) fn forget_missing_session(&self, session: &str) {
        let held = self.inner.threads.lock().unwrap().remove(session);
        self.inner.released.lock().unwrap().remove(session);
        self.inner.idle_stopped.lock().unwrap().remove(session);
        self.inner.contexts.lock().unwrap().forget(session);
        self.forget_stopped_prompts(session);
        if let Some(held) = held {
            Self::hold_for_turn(&mut held.lock().unwrap());
            self.stop_thread_subagents(session);
        }
    }

    /// A chat that cannot start a turn, because the agent does not have it any more.
    pub(super) fn lost_session(&self, session: &str, error: ClientError) -> ClientError {
        if !self.not_found(&error, session) || self.thread(session).is_some_and(|thread| thread.lock().unwrap().mapper.is_some()) {
            return error;
        }
        self.forget_missing_session(session);
        missing(session)
    }

    /// A chat that cannot open or start a turn, because the agent lost its server: the process ends, so that the next
    /// message starts a new one.
    pub(super) fn lost_server(&self, session: &str, error: ClientError) -> ClientError {
        let lost = request_error(&error).is_some_and(|request| lost_server_until_restart(self.inner.flavor, &FlavorError::Request(&request)));
        if !lost || self.thread(session).is_some_and(|thread| thread.lock().unwrap().mapper.is_some()) {
            return error;
        }
        self.end_failing_process(session, text::SERVER_LOST_ENDED, false);
        message_error(text::with_provider(text::ACP_SERVER_LOST, &self.inner.label))
    }
}
