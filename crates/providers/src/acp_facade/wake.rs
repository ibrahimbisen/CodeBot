//! `wakesAfterPromptEnds`: the Antigravity CLI ends its prompt while a long command, a subagent or a timer of the agent
//! still runs. A current CLI goes on by itself when that work ends, with no prompt open. An older one is silent and gets a
//! prompt that asks for the result. In the agent's own chat this is a new turn; a run of a routine waits for the command.
use super::stale::Resend;
use super::*;
use crate::acp_background::same_js_value;
use crate::acp_context::{BACKGROUND_WAKE_NOTE, SELF_WAKE_NOTE};
use crate::acp_turn::{OwnReply, WorkLeft, own_reply_step};

/// `ACP_OWN_REPLY_WAIT_MS`: how long the agent has to go on by itself after its session changed.
const OWN_REPLY_WAIT: Duration = Duration::from_secs(30);
/// `ACP_OWN_REPLY_SETTLE_MS`: a reply of its own ends this long after the usage that follows it.
const OWN_REPLY_SETTLE: Duration = Duration::from_secs(3);
/// `ACP_OWN_REPLY_QUIET_MS`: the same without a usage.
const OWN_REPLY_QUIET: Duration = Duration::from_secs(2 * 60);
/// `ACP_WORK_HOLD_POLL_MS`.
const HOLD_POLL: Duration = Duration::from_secs(60);
/// `ACP_WORK_HOLD_MAX_MS`.
const HOLD_LIMIT: Duration = Duration::from_secs(4 * 60 * 60);

/// What goes on in a chat after its prompt ended.
#[derive(Default)]
pub(super) struct AfterPrompt {
    /// `wakesAfterCommands`: the end of a command shows as a new turn. Other turns wait for their commands.
    pub(super) ends_with_commands: bool,
    wake: Option<Wake>,
    hold: Option<Hold>,
    /// `showsCommandWait`: the app shows that the chat waits.
    waits: bool,
    last_number: u64,
}

/// `selfWakes`: the work that wakes the agent when it ends.
struct Wake {
    number: u64,
    left: usize,
    until: Instant,
    commands: Vec<String>,
    names: Vec<(String, String)>,
}

/// `workHold`: the session stays open, because work of it can still run.
struct Hold {
    number: u64,
    since: Instant,
    changed: Instant,
}

enum Change {
    Steered,
    /// Nothing more comes.
    Nothing,
    /// The agent went on by itself, and its reply is over.
    Replied,
    /// The work ended, and the agent does not go on by itself.
    Silent,
    /// The agent process ended.
    Ended,
}

enum Watch {
    Idle,
    /// A turn runs: what changes meanwhile is no news.
    Turn,
    /// The session is gone or opens again at the next message.
    Closed,
    /// Another watch took over, or nothing is awaited any more.
    Over,
}

impl AfterPrompt {
    pub(super) fn holds(&self) -> bool {
        self.hold.is_some()
    }

    /// The commands of earlier turns that can still run.
    pub(super) fn commands(&self) -> &[(String, String)] {
        self.wake.as_ref().map_or(&[], |wake| wake.names.as_slice())
    }

    fn next_number(&mut self) -> u64 {
        self.last_number += 1;
        self.last_number
    }
}

fn agent_ended() -> Result<Value, ClientError> {
    Err(RpcError::Closed("closed".into()).into())
}

impl AcpFacade {
    fn goes_on_after_prompts(&self) -> bool {
        self.flag("wakesAfterPromptEnds") == json!(true)
    }

    fn wakes_after_prompts(&self) -> bool {
        self.goes_on_after_prompts() && self.steers_by_prompt()
    }

    /// `wakesAfterBackgroundWork`: a command of the chat still runs, and its end starts a new turn.
    pub fn wakes_after_background_work(&self, thread_id: &str) -> bool {
        self.thread(thread_id).is_some_and(|thread| thread.lock().unwrap().after_prompt.waits)
    }

    /// `#showCommandWait`.
    pub(super) fn show_wait(session: &str, guard: &mut Thread, shown: bool) -> Option<Notification> {
        if std::mem::replace(&mut guard.after_prompt.waits, shown) == shown {
            return None;
        }
        Some(Notification { method: "codebot/background-work".into(), params: json!({"threadId": session, "running": shown}) })
    }

    /// Nothing goes on in the chat any more: its session closes, or its agent process ended.
    pub(super) fn forget_work(&self, session: &str, held: &Arc<Mutex<Thread>>) {
        let note = {
            let mut guard = held.lock().unwrap();
            guard.after_prompt.wake = None;
            guard.after_prompt.hold = None;
            Self::show_wait(session, &mut guard, false)
        };
        self.emit_all(note.into_iter().collect());
    }

    pub(super) fn forget_all_work(&self) {
        let threads: Vec<_> = self.inner.threads.lock().unwrap().iter().map(|(id, thread)| (id.clone(), thread.clone())).collect();
        for (session, held) in threads {
            self.forget_work(&session, &held);
        }
    }

    pub(super) fn forget_wake(guard: &mut Thread) {
        guard.after_prompt.wake = None;
    }

    /// The last answer of the turn: each message that joined it has an answer of its own, and a turn that waits for its
    /// commands goes on when they end. `None`: the turn ended meanwhile.
    pub(super) async fn last_answer(
        &self,
        session: &str,
        held: &Arc<Mutex<Thread>>,
        serial: u64,
        first: Result<Value, ClientError>,
        resend: &Resend,
    ) -> Option<Result<Value, ClientError>> {
        let mut result = first;
        let mut stale = false;
        loop {
            result = self.answer_after_steers(held, serial, result).await?;
            let Ok(response) = &result else { return Some(result) };
            let running = if stale { Vec::new() } else { self.commands_to_await(held, serial, response)? };
            if running.is_empty() {
                return Some(result);
            }
            let change = self.await_session_change(session, held, serial).await;
            if !Self::end_wait(held, serial) {
                return None;
            }
            match change {
                Change::Steered => continue,
                Change::Nothing => return Some(result),
                Change::Ended => return Some(agent_ended()),
                Change::Replied => {}
                Change::Silent => {
                    self.report_usage(held, response);
                    result = self.prompt_again(session, held, serial, &self.wake_prompt(session, BACKGROUND_WAKE_NOTE, resend.params.clone())).await;
                    self.settle().await;
                    if !Self::turn_open(held, serial) {
                        return None;
                    }
                }
            }
            let mut guard = held.lock().unwrap();
            guard.sent.prompt_again();
            stale = guard.mapper.as_ref().map(TurnMapper::running_commands).as_ref() == Some(&running);
        }
    }

    /// Messages sent into the running turn (steering by prompt): the turn ends with the last answer.
    async fn answer_after_steers(&self, held: &Arc<Mutex<Thread>>, serial: u64, first: Result<Value, ClientError>) -> Option<Result<Value, ClientError>> {
        let mut result = first;
        while let Ok(response) = &result {
            let next = {
                let mut guard = held.lock().unwrap();
                if guard.turn_serial != serial || !guard.mapper.as_ref().is_some_and(|mapper| !mapper.is_completing()) {
                    return None;
                }
                let steer = guard.steer_replies.pop_front();
                if steer.is_some() {
                    guard.sent.prompt_again();
                }
                steer
            };
            let Some((_, steer)) = next else { break };
            let run = prompt_run(self.inner.flavor, response);
            if run.is_none() {
                self.report_usage(held, response);
            }
            let again = self.prompt_answer(steer).await;
            self.settle().await;
            if let Some(run) = &run {
                let same = again.as_ref().is_ok_and(|answer| prompt_run(self.inner.flavor, answer).as_ref() == Some(run));
                if !same {
                    self.report_usage(held, response);
                }
            }
            if !Self::turn_open(held, serial) {
                return None;
            }
            result = again;
        }
        Some(result)
    }

    /// The commands that keep the turn open after its prompt ended. `None`: the turn ended meanwhile.
    fn commands_to_await(&self, held: &Arc<Mutex<Thread>>, serial: u64, response: &Value) -> Option<Vec<String>> {
        let waits = self.wakes_after_prompts() && response.get("stopReason").and_then(Value::as_str) == Some("end_turn");
        let mut guard = held.lock().unwrap();
        let (open, own_chat) = (guard.turn_serial == serial, guard.after_prompt.ends_with_commands);
        let mapper = guard.mapper.as_mut().filter(|mapper| open && !mapper.is_completing())?;
        let running = if waits && !own_chat { mapper.running_commands() } else { Vec::new() };
        if !running.is_empty() {
            mapper.await_commands(true);
        }
        Some(running)
    }

    /// The turn does not wait for a command any more. False: it ended meanwhile.
    fn end_wait(held: &Arc<Mutex<Thread>>, serial: u64) -> bool {
        let mut guard = held.lock().unwrap();
        let open = guard.turn_serial == serial;
        let Some(mapper) = guard.mapper.as_mut().filter(|mapper| open && !mapper.is_completing()) else { return false };
        mapper.await_commands(false);
        true
    }

    /// `#awaitSessionChange`: a turn without an open prompt waits until the agent goes on by itself, or until its session
    /// changed and it stays silent.
    async fn await_session_change(&self, session: &str, held: &Arc<Mutex<Thread>>, serial: u64) -> Change {
        let until = Instant::now() + self.inner.options.background_watch;
        let cwd = held.lock().unwrap().cwd.clone();
        let mut before: Option<Value> = None;
        let mut changed: Option<Instant> = None;
        while Instant::now() < until {
            tokio::time::sleep(self.inner.options.background_poll).await;
            let own = {
                let guard = held.lock().unwrap();
                let open = guard.turn_serial == serial;
                let Some(mapper) = guard.mapper.as_ref().filter(|mapper| open && !mapper.is_completing() && !mapper.is_stopped()) else {
                    return Change::Nothing;
                };
                if !guard.steer_replies.is_empty() {
                    return Change::Steered;
                }
                mapper.own_reply().map(|reply| (reply, Self::own_reply_over(&guard, mapper, reply)))
            };
            if !self.inner.client.is_running() {
                return Change::Ended;
            }
            if let Some((reply, over)) = own {
                match (over, reply) {
                    (false, _) => continue,
                    (true, OwnReply::Reported) => return Change::Silent,
                    (true, _) => return Change::Replied,
                }
            }
            if let Some(changed) = changed {
                if changed.elapsed() >= OWN_REPLY_WAIT {
                    return Change::Silent;
                }
                continue;
            }
            match self.read_updated_at(session, &cwd).await {
                Err(_) => {}
                Ok(None) => return Change::Nothing,
                Ok(Some(now)) => {
                    if before.as_ref().is_some_and(|seen| !same_js_value(&now, seen)) {
                        changed = Some(Instant::now());
                    }
                    before = Some(now);
                }
            }
        }
        Change::Nothing
    }

    /// `ownReplyQuiet`. Only a command can stay open after a reply.
    fn own_reply_over(guard: &Thread, mapper: &TurnMapper, reply: OwnReply) -> bool {
        let quiet = if reply == OwnReply::Ended { OWN_REPLY_SETTLE } else { OWN_REPLY_QUIET };
        guard.waiting == 0 && guard.last_activity.elapsed() >= quiet && mapper.only_commands_run()
    }

    /// `#sessionUpdatedAt`: when the agent last changed the session. `None`: it does not say so.
    pub(super) async fn read_updated_at(&self, session: &str, cwd: &str) -> Result<Option<Value>, ClientError> {
        let timeout = self.inner.options.request_timeout;
        let answer = self.inner.client.request_with_timeout("session/list", json!({"cwd": cwd}), timeout).await?;
        let sessions = answer.get("sessions").and_then(Value::as_array);
        let entry = sessions.and_then(|list| list.iter().find(|entry| entry.get("sessionId").and_then(Value::as_str) == Some(session)));
        Ok(entry.and_then(|entry| entry.get("updatedAt")).filter(|value| !value.is_null()).cloned())
    }

    fn wake_prompt(&self, session: &str, note: &str, params: TurnParams) -> Resend {
        Resend { prompt: json!({"sessionId": session, "prompt": [{"type": "text", "text": note}]}), params }
    }

    pub(super) fn work_left(guard: &Thread, mapper: &TurnMapper) -> WorkLeft {
        mapper.work_left(guard.after_prompt.wake.as_ref().map_or(&[], |wake| wake.commands.as_slice()))
    }

    /// `#completeTurn` for work that goes on after the turn. `left`: [`Self::work_left`] before the turn ended. The app asks
    /// at the end of the turn whether the chat waits, so its note goes out before that.
    pub(super) fn keep_work(
        &self,
        session: &str,
        held: &Arc<Mutex<Thread>>,
        guard: &mut Thread,
        mapper: &TurnMapper,
        left: WorkLeft,
        notes: &mut Vec<Notification>,
    ) {
        let earlier = guard.after_prompt.wake.take();
        let Some(end) = notes.iter().position(|note| note.method == "turn/completed") else { return };
        let completed = notes[end].params.pointer("/turn/status").and_then(Value::as_str) == Some("completed");
        if !self.goes_on_after_prompts() || !completed || mapper.is_stopped() {
            return;
        }
        let now = Instant::now();
        let same = mapper.is_wake() && earlier.as_ref().is_some_and(|wake| wake.commands == left.commands);
        let command = guard.after_prompt.ends_with_commands && !left.commands.is_empty() && !same;
        let ended = !mapper.is_wake() && left.earlier.is_empty() && earlier.as_ref().is_some_and(|wake| !wake.commands.is_empty());
        let started = if self.steers_by_prompt() { mapper.helpers_started() + usize::from(command) } else { 0 };
        let kept = earlier.filter(|wake| now < wake.until);
        let wakes = kept.as_ref().map_or(0, |wake| wake.left.saturating_sub(usize::from(ended))) + started;
        if wakes > 0 {
            let until = match &kept {
                Some(wake) if started == 0 => wake.until,
                _ => now + self.inner.options.background_watch,
            };
            let (commands, names) = match (command, kept) {
                (true, _) => (left.commands, left.names),
                (false, Some(wake)) => (left.earlier, wake.names),
                (false, None) => Default::default(),
            };
            let shown = Self::show_wait(session, guard, !commands.is_empty());
            notes.splice(end..end, shown);
            let number = guard.after_prompt.next_number();
            guard.after_prompt.wake = Some(Wake { number, left: wakes, until, commands, names });
            let (facade, session, held) = (self.clone(), session.to_string(), held.clone());
            tokio::spawn(async move { facade.watch_work(session, held, number).await });
        }
        if left.any || started > 0 {
            self.hold_session(session, held, guard);
        }
    }

    fn watched(&self, session: &str, held: &Arc<Mutex<Thread>>, number: u64) -> Watch {
        let current = self.is_current(session, held);
        let opening = self.turn_opening(session);
        let guard = held.lock().unwrap();
        if guard.after_prompt.wake.as_ref().is_none_or(|wake| wake.number != number) {
            Watch::Over
        } else if guard.mapper.is_some() || guard.opening || opening {
            Watch::Turn
        } else if !current || guard.needs_resume {
            Watch::Closed
        } else {
            Watch::Idle
        }
    }

    /// `#watchSelfWake`: a session that changed while no turn runs gets the prompt that asks for the result. After a command
    /// the agent has some time to go on by itself.
    async fn watch_work(self, session: String, held: Arc<Mutex<Thread>>, number: u64) {
        let (until, asks_at_once, cwd) = {
            let guard = held.lock().unwrap();
            let Some(wake) = guard.after_prompt.wake.as_ref().filter(|wake| wake.number == number) else { return };
            (wake.until, wake.commands.is_empty(), guard.cwd.clone())
        };
        let mut before: Option<Value> = None;
        let mut changed: Option<Instant> = None;
        while Instant::now() < until {
            tokio::time::sleep(self.inner.options.background_poll).await;
            match self.watched(&session, &held, number) {
                Watch::Over => return,
                Watch::Closed => break,
                Watch::Turn => {
                    (before, changed) = (None, None);
                    continue;
                }
                Watch::Idle => {}
            }
            let since = match changed {
                Some(since) => since,
                None => match self.read_updated_at(&session, &cwd).await {
                    Err(_) => continue,
                    Ok(None) => break,
                    Ok(Some(now)) if before.as_ref().is_none_or(|seen| same_js_value(&now, seen)) => {
                        before = Some(now);
                        continue;
                    }
                    Ok(Some(_)) => *changed.insert(Instant::now()),
                },
            };
            if !asks_at_once && since.elapsed() < OWN_REPLY_WAIT {
                continue;
            }
            match self.watched(&session, &held, number) {
                Watch::Over => return,
                Watch::Closed => break,
                Watch::Turn => (before, changed) = (None, None),
                Watch::Idle => match self.ask_for_result(&session, &held, number) {
                    Ok(()) => return,
                    Err(error) => {
                        self.emit(FacadeEvent::Diagnostic(format!("{} did not take the prompt for its background work: {error}", self.inner.label)));
                        break;
                    }
                },
            }
        }
        let shown = {
            let mut guard = held.lock().unwrap();
            if guard.after_prompt.wake.as_ref().is_none_or(|wake| wake.number != number) {
                return;
            }
            Self::forget_wake(&mut guard);
            Self::show_wait(&session, &mut guard, false)
        };
        self.emit_all(shown.into_iter().collect());
    }

    /// A new turn with the prompt that asks for the result of the work.
    fn ask_for_result(&self, session: &str, held: &Arc<Mutex<Thread>>, number: u64) -> Result<(), ClientError> {
        let mut guard = held.lock().unwrap();
        let Some(command) = guard.after_prompt.wake.as_ref().filter(|wake| wake.number == number).map(|wake| !wake.commands.is_empty()) else {
            return Ok(());
        };
        let note = if command { BACKGROUND_WAKE_NOTE } else { SELF_WAKE_NOTE };
        let resend = self.wake_prompt(session, note, TurnParams::default());
        let reply = self.inner.client.send_request("session/prompt", resend.prompt.clone())?;
        let reply = Self::tracked(held, &mut guard, reply);
        let (turn, serial, start) = self.begin_wake(session, &mut guard, true);
        drop(guard);
        self.emit_all(start);
        self.watch_stall(session, held, serial, &turn);
        let (facade, session, held) = (self.clone(), session.to_string(), held.clone());
        tokio::spawn(async move { facade.finish_turn(session, turn, held, serial, reply, resend).await });
        Ok(())
    }

    fn begin_wake(&self, session: &str, guard: &mut Thread, prompted: bool) -> (String, u64, Vec<Notification>) {
        let turn = uuid::Uuid::new_v4().to_string();
        let options = TurnOptions {
            thread_id: session.to_string(),
            turn_id: turn.clone(),
            flavor: self.inner.flavor,
            label: self.inner.label.clone(),
            config_options: guard.config_options.clone(),
            context_used: guard.context_used,
            answer_optional: true,
        };
        let mut mapper = TurnMapper::new_wake(options, prompted).with_subagents(self.subagent_hook());
        if let Some(facts) = self.gemini_facts(&guard.open) {
            mapper.set_gemini_facts(facts);
        }
        if let Some(wake) = guard.after_prompt.wake.as_mut() {
            wake.left = wake.left.saturating_sub(1);
            mapper.know_commands(&wake.names);
        }
        let mut notes: Vec<Notification> = Self::show_wait(session, guard, false).into_iter().collect();
        notes.extend(mapper.start());
        guard.started_at = self.next_started_at();
        let serial = Self::begin_turn(guard, mapper);
        Self::hold_for_turn(guard);
        guard.last_activity = Instant::now();
        guard.steer_replies.clear();
        (turn, serial, notes)
    }

    /// `#catchOwnReply`: the agent goes on by itself after a command, with no prompt open. A new turn shows it.
    pub(super) fn catch_own_reply(&self, session: &str, held: &Arc<Mutex<Thread>>, guard: &mut Thread, update: &Value) -> Vec<Notification> {
        let awaited = guard.after_prompt.wake.as_ref().is_some_and(|wake| !wake.commands.is_empty());
        if !awaited || guard.mapper.is_some() || guard.opening || guard.needs_resume || own_reply_step(update).is_none() || self.turn_opening(session) {
            return Vec::new();
        }
        let (turn, serial, start) = self.begin_wake(session, guard, false);
        self.watch_stall(session, held, serial, &turn);
        let (facade, session, held) = (self.clone(), session.to_string(), held.clone());
        tokio::spawn(async move { facade.follow_own_reply(session, turn, held, serial).await });
        start
    }

    /// `#followOwnReply`: the turn ends with the reply. An agent that only reported the end of its work gets the prompt.
    async fn follow_own_reply(self, session: String, turn: String, held: Arc<Mutex<Thread>>, serial: u64) {
        let change = self.await_session_change(&session, &held, serial).await;
        if !Self::end_wait(&held, serial) || !Self::turn_running(&held, serial) {
            return;
        }
        let result = match change {
            Change::Ended => agent_ended(),
            Change::Silent => {
                let resend = self.wake_prompt(&session, BACKGROUND_WAKE_NOTE, TurnParams::default());
                match self.send_again(&held, serial, &resend) {
                    Ok(reply) => return self.finish_turn(session, turn, held, serial, reply, resend).await,
                    Err(error) => Err(error),
                }
            }
            Change::Steered | Change::Nothing | Change::Replied => {
                let Some(result) = self.answer_after_steers(&held, serial, Ok(json!({"stopReason": "end_turn"}))).await else { return };
                result
            }
        };
        self.end_turn(session, held, serial, result).await;
    }

    /// `#holdForWork`: the session stays open and its process lives while work of it can still run.
    fn hold_session(&self, session: &str, held: &Arc<Mutex<Thread>>, guard: &mut Thread) {
        let now = Instant::now();
        if let Some(hold) = guard.after_prompt.hold.as_mut() {
            (hold.since, hold.changed) = (now, now);
            return;
        }
        let number = guard.after_prompt.next_number();
        guard.after_prompt.hold = Some(Hold { number, since: now, changed: now });
        let (facade, session, held) = (self.clone(), session.to_string(), held.clone());
        tokio::spawn(async move { facade.watch_held_session(session, held, number).await });
    }

    /// `#watchHeldWork`: a session that does not change for a long time is idle after all.
    async fn watch_held_session(self, session: String, held: Arc<Mutex<Thread>>, number: u64) {
        let cwd = held.lock().unwrap().cwd.clone();
        let mut before: Option<Option<Value>> = None;
        loop {
            tokio::time::sleep(HOLD_POLL).await;
            let works = {
                let guard = held.lock().unwrap();
                if guard.after_prompt.hold.as_ref().is_none_or(|hold| hold.number != number) {
                    return;
                }
                guard.mapper.is_some()
            };
            if !self.is_current(&session, &held) {
                return;
            }
            let read = if works { None } else { self.read_updated_at(&session, &cwd).await.ok() };
            let idle = {
                let mut guard = held.lock().unwrap();
                let works = works || guard.mapper.is_some();
                let Some(hold) = guard.after_prompt.hold.as_mut().filter(|hold| hold.number == number) else { return };
                if let (Some(now), Some(seen)) = (&read, &before)
                    && now != seen
                {
                    hold.changed = Instant::now();
                }
                before = if works { None } else { read.or(before) };
                if hold.changed.elapsed() < self.inner.options.background_watch && hold.since.elapsed() < HOLD_LIMIT {
                    continue;
                }
                guard.after_prompt.hold = None;
                !works
            };
            if idle {
                self.mark_idle(&session);
            }
            return;
        }
    }
}
