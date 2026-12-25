//! `#sendPrompt`: the Antigravity CLI can lose a prompt: nothing comes for it, while it still answers other requests. The
//! prompt then goes out one more time, in the session that was opened again.
use super::stale::Resend;
use super::*;

impl AcpFacade {
    fn watches_for_lost_prompts(&self) -> bool {
        self.flag("promptOpenForBackgroundTasks") == json!(true) && self.supports_session_resume()
    }

    /// Sends the prompt of the turn again.
    pub(super) async fn prompt_again(&self, session: &str, held: &Arc<Mutex<Thread>>, serial: u64, resend: &Resend) -> Result<Value, ClientError> {
        let reply = self.send_again(held, serial, resend)?;
        self.prompt_answer_or_lost(session, held, serial, reply, resend).await
    }

    pub(super) fn send_again(&self, held: &Arc<Mutex<Thread>>, serial: u64, resend: &Resend) -> Result<Reply, ClientError> {
        let mut guard = held.lock().unwrap();
        guard.last_activity = Instant::now();
        guard.sent.prompt();
        if self.watches_for_lost_prompts()
            && guard.turn_serial == serial
            && let Some(mapper) = guard.mapper.as_mut()
        {
            mapper.await_answer();
        }
        Ok(Self::tracked(held, &mut guard, self.inner.client.send_request("session/prompt", resend.prompt.clone())?))
    }

    /// The answer to a prompt that is on its way. After two lost ones the turn ends here.
    pub(super) async fn prompt_answer_or_lost(
        &self,
        session: &str,
        held: &Arc<Mutex<Thread>>,
        serial: u64,
        reply: Reply,
        resend: &Resend,
    ) -> Result<Value, ClientError> {
        if !self.watches_for_lost_prompts() {
            return self.prompt_answer(reply).await;
        }
        let limit = self.inner.options.first_update;
        let mut reply = reply;
        let mut again = true;
        loop {
            {
                let answer = self.prompt_answer(reply);
                tokio::pin!(answer);
                tokio::select! {
                    answer = &mut answer => return answer,
                    () = tokio::time::sleep(limit) => {}
                }
                if !Self::waits_for_first_update(held, serial) {
                    return answer.await;
                }
            }
            self.emit(FacadeEvent::Diagnostic(format!("{} sent nothing for a message in {} ms.", self.inner.label, limit.as_millis())));
            let _ = self.inner.client.cancel(session);
            let opened = again && self.open_again(session, resend).await;
            if !Self::turn_running(held, serial) {
                return Ok(json!({"stopReason": "cancelled"}));
            }
            if !opened {
                let message = text::with_provider(text::TURN_STALLED, &self.inner.label);
                self.abandon_turn(session, held, serial, "failed", Some(message.clone()), Some("stalled"));
                return Err(message_error(message));
            }
            again = false;
            reply = self.send_again(held, serial, resend)?;
        }
    }

    fn waits_for_first_update(held: &Arc<Mutex<Thread>>, serial: u64) -> bool {
        Self::turn_running(held, serial) && held.lock().unwrap().mapper.as_ref().is_some_and(|mapper| !mapper.answered())
    }

    async fn open_again(&self, session: &str, resend: &Resend) -> bool {
        let limit = self.inner.options.request_timeout;
        match tokio::time::timeout(limit, self.resume_with_turn_settings(session, &resend.params)).await {
            Ok(Ok(())) => return true,
            Ok(Err(error)) if !matches!(error, ClientError::Rpc(RpcError::Timeout { .. } | RpcError::TimedOut(_))) => {
                self.emit(FacadeEvent::Diagnostic(format!("{} did not open the chat again: {error}", self.inner.label)));
            }
            _ => {
                let facade = self.clone();
                tokio::spawn(async move { facade.end_if_unresponsive().await });
            }
        }
        false
    }
}
