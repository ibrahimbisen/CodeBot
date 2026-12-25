//! The agents' tab limit, the idle close and the tab reuse of the app. The app counts every agent tab it lists: a tab
//! with a page ("Hidden") and a tab without one (restored or slept, "Asleep"). The host counts only the tabs with a
//! page, so it alone let a 4th tab open over a limit of 3, and it never closed the tabs that were asleep.

use std::collections::VecDeque;
use std::time::Duration;

use serde_json::Value;

use super::text::{AppError, AppResult};
use crate::profiles::TabSession;
use super::{AppTab, BrowserApp, State, lock};
use super::agent::AgentToolCall;
use super::chats::TabOwner;
use crate::tablimits::{AGENT_TAB_IDLE_CLOSE_MS, ClosedReason, ControlSession, PAGE_CLOSED_TAB_LIMIT, TabLimits, TabMeta, closed_tab_error};

/// How often the idle close runs.
pub(super) const SWEEP_EVERY: Duration = Duration::from_secs(15);

/// The tab as a record of the limits: busy, shown, controlled or taught tabs are held (never closed).
fn meta(s: &State, t: &AppTab) -> TabMeta {
    TabMeta {
        id: t.id.clone(),
        owner_thread: t.owner_thread_id.clone(),
        owner_agent: t.owner_agent_id.clone(),
        shared_threads: t.shared_thread_ids.iter().cloned().collect(),
        user_opened: t.user_opened,
        private_session: t.private.is_some(),
        popup_parent: if t.popup { t.opener_tab_id.clone() } else { None },
        opener: t.opener_tab_id.clone(),
        last_used_at: t.last_used_at,
        held: t.pending_operations > 0
            || t.recording
            || t.secret_document
            || t.filled_card
            || s.shown.as_deref() == Some(t.id.as_str())
            || s.user_control.contains_key(&t.id)
            || s.takeover.contains_key(&t.id)
            || s.teach.contains_key(&t.id),
        ..Default::default()
    }
}

fn limits_of(s: &State) -> TabLimits {
    let mut l = TabLimits::new();
    for t in &s.tabs {
        l.insert(meta(s, t));
    }
    l
}

/// The app knows no running threads: a tab of another agent that was used in the last 30 s counts as still in use.
fn recently_used(_: &str) -> bool {
    true
}

/// The tabs to close so that one more agent tab fits, or the message for the agent.
pub(super) fn plan_room(s: &State, thread: Option<&str>, agent: Option<&str>, limit: usize, sessions: &[ControlSession], now: u64) -> Result<Vec<String>, String> {
    let mut chosen = vec![];
    let mut l = limits_of(s);
    l.make_room(thread, agent, limit, sessions, now, &recently_used, &mut |id| chosen.push(id.to_string())).map_err(|e| e.message())?;
    Ok(chosen)
}

/// The tabs to close now: idle agent tabs, then free tabs over a lowered limit.
pub(super) fn plan_sweep(s: &State, limit: usize, sessions: &[ControlSession], now: u64) -> Vec<(String, ClosedReason)> {
    let mut l = limits_of(s);
    let mut chosen = vec![];
    l.close_idle(Some(AGENT_TAB_IDLE_CLOSE_MS), sessions, now, &mut |id| chosen.push((id.to_string(), ClosedReason::Idle)));
    l.apply_limit(limit, sessions, now, &recently_used, &mut |id| chosen.push((id.to_string(), ClosedReason::Limit)));
    chosen
}

/// `new Date(ms).toISOString()` (UTC, milliseconds).
pub(super) fn iso_time(ms: u64) -> String {
    let (days, rest) = ((ms / 86_400_000) as i64, ms % 86_400_000);
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    format!("{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}.{:03}Z", rest / 3_600_000, rest / 60_000 % 60, rest / 1000 % 60, rest % 1000)
}

/// An agent tool call that runs now.
pub(super) struct ActiveCall {
    id: u64,
    thread_id: String,
    turn_id: String,
    tab_id: Option<String>,
    tool: String,
    started_at: String,
}

/// A turn that used the browser: it holds its mark ("the agent uses this tab") until the turn ends, also between calls.
pub(super) struct HeldTurn {
    thread_id: String,
    turn_id: String,
    /// The last call of the turn.
    call_id: u64,
    tab_id: Option<String>,
    tool: String,
    started_at: String,
    started_ms: u64,
}

/// A held turn with no call that is older than this, and whose thread runs no turn, is a leftover.
const HELD_LEFTOVER_MS: u64 = 60_000;

/// The call ends (and the tabs are free) when this drops.
pub(super) struct CallGuard {
    app: std::sync::Arc<BrowserApp>,
    id: u64,
}

impl Drop for CallGuard {
    fn drop(&mut self) {
        lock(&self.app.calls).retain(|c| c.id != self.id);
        self.app.emit_changed();
    }
}

/// `BrowserControlAction` and `detailAction` of a tool.
fn action_of(tool: &str) -> (&'static str, Option<&'static str>) {
    match tool {
        "open" => ("open", None),
        "list_tabs" => ("list-tabs", None),
        "status" => ("list-tabs", Some("status")),
        "navigate" => ("open", Some("navigate")),
        "click" => ("click", None),
        "type" => ("type", None),
        "press" => ("key", Some("press")),
        "hover" => ("click", Some("hover")),
        "scroll" => ("scroll", None),
        "select_option" => ("click", Some("select-option")),
        "set_checked" => ("click", Some("set-checked")),
        "drag" => ("click", Some("drag")),
        "upload_files" => ("click", Some("upload-files")),
        "wait_for" => ("snapshot", Some("wait-for")),
        "evaluate" => ("snapshot", Some("evaluate")),
        "screenshot" => ("screenshot", None),
        "close_tab" => ("close-tab", None),
        "fill_fields" | "fill_card" => ("type", None),
        "act" | "handle_dialog" | "run_script" => ("click", None),
        "set_environment" => ("snapshot", Some("set-environment")),
        "recording_start" => ("screenshot", Some("recording-start")),
        "recording_stop" => ("screenshot", Some("recording-stop")),
        _ => ("snapshot", None),
    }
}

/// `BrowserControlState.sessions`: one per turn that used the browser (`controlSessionId` = `<thread>:<turn>`), from its
/// first call until the turn ends. It is `acting` while a call of the turn runs, else `waiting`.
pub(super) fn sessions_json(held: &[HeldTurn], calls: &[ActiveCall]) -> Vec<Value> {
    held.iter()
        .map(|turn| {
            let running = calls.iter().rev().find(|c| c.thread_id == turn.thread_id && c.turn_id == turn.turn_id);
            let (action, detail) = action_of(running.map_or(&turn.tool, |c| &c.tool));
            let tab_id = running.map_or(&turn.tab_id, |c| &c.tab_id);
            let call_id = running.map_or(turn.call_id, |c| c.id);
            let mut v = serde_json::json!({
                "id": format!("{}:{}", turn.thread_id, turn.turn_id), "threadId": turn.thread_id, "turnId": turn.turn_id,
                "callId": format!("call-{call_id}"), "tabId": tab_id, "action": action,
                "phase": if running.is_some() { "acting" } else { "waiting" }, "startedAt": turn.started_at,
            });
            if let Some(d) = detail {
                v["detailAction"] = serde_json::json!(d);
            }
            v
        })
        .collect()
}

/// The running calls as sessions of the limits (a call without a tab holds the tabs of its thread).
fn call_sessions(calls: &[ActiveCall]) -> Vec<ControlSession> {
    calls.iter().map(|c| ControlSession { tab_id: c.tab_id.clone(), thread_id: c.thread_id.clone() }).collect()
}

const OTHER_CHAT_WORKING_MS: u64 = 120_000;

pub(super) struct OtherChats {
    thread_id: String,
    turns: Vec<(String, Option<String>)>,
}

impl OtherChats {
    pub(super) fn work_in(&self, tab: &AppTab) -> bool {
        self.turns.iter().any(|(thread, held)| {
            held.as_deref() == Some(tab.id.as_str()) || tab.last_tool.as_ref().is_some_and(|(last, _)| last == thread)
        })
    }

    pub(super) fn used_lately(&self, tab: &AppTab) -> bool {
        let lately = |(thread, at): &(String, u64)| *thread != self.thread_id && super::now_ms().saturating_sub(*at) < OTHER_CHAT_WORKING_MS;
        self.work_in(tab) || tab.last_tool.as_ref().is_some_and(lately)
    }
}

/// The open tabs of the same agent (or chat, for a tab without an agent) and session at this address: the agent gets one
/// again.
pub(super) fn reusable(s: &State, others: &OtherChats, agent: Option<&str>, session: Option<&TabSession>, url: &str) -> Vec<(String, TabOwner)> {
    s.tabs
        .iter()
        .filter(|t| !t.user_opened && t.private.is_none() && !s.user_control.contains_key(&t.id))
        .filter(|t| BrowserApp::tab_session(t).as_ref() == session)
        .filter(|t| match agent {
            Some(a) => t.owner_agent_id.as_deref() == Some(a),
            None => t.owner_agent_id.is_none() && t.owner_thread_id.as_ref() == Some(&others.thread_id),
        })
        .filter(|t| (t.current_url() == url || t.requested_url == url) && !others.work_in(t))
        .map(|t| (t.id.clone(), TabOwner::of(t)))
        .collect()
}

/// Why closed tabs closed, newest last (at most `PAGE_CLOSED_TAB_LIMIT`).
#[derive(Default)]
pub(super) struct ClosedNotes(VecDeque<(String, ClosedReason)>);

impl ClosedNotes {
    pub(super) fn note(&mut self, id: &str, reason: ClosedReason) {
        self.0.retain(|(k, _)| k != id);
        self.0.push_back((id.to_string(), reason));
        while self.0.len() > PAGE_CLOSED_TAB_LIMIT {
            self.0.pop_front();
        }
    }

    pub(super) fn message(&self, id: &str) -> Option<String> {
        self.0.iter().find(|(k, _)| k == id).map(|(_, r)| closed_tab_error(*r, id))
    }
}

impl BrowserApp {
    /// Makes room for one more agent tab: the least recently used free tabs close (asleep ones too), or the agent gets
    /// the limit message when every tab is in use.
    pub(super) async fn make_agent_tab_room(&self, thread: Option<&str>, agent: Option<&str>) -> AppResult<()> {
        let limit = self.agent_tab_limit() as usize;
        let sessions = self.control_sessions().await;
        let chosen = plan_room(&lock(&self.state), thread, agent, limit, &sessions, super::now_ms()).map_err(AppError::new)?;
        self.close_noted(chosen.into_iter().map(|id| (id, ClosedReason::Limit)).collect()).await;
        Ok(())
    }

    pub async fn apply_agent_tab_limit(&self) {
        self.sweep_agent_tabs().await;
    }

    /// One run of the idle close (every `SWEEP_EVERY`).
    pub(super) async fn sweep_agent_tabs(&self) {
        let limit = self.agent_tab_limit() as usize;
        let sessions = self.control_sessions().await;
        let chosen = {
            let s = lock(&self.state);
            if s.destroying {
                return;
            }
            plan_sweep(&s, limit, &sessions, super::now_ms())
        };
        self.close_noted(chosen).await;
    }

    /// The tabs that agents hold now: the tabs of the threads with a running turn and of the running calls.
    async fn control_sessions(&self) -> Vec<ControlSession> {
        let mut sessions = call_sessions(&lock(&self.calls));
        let running = self.shell.running_agent_threads().await;
        self.drop_leftover_turns(&running);
        sessions.extend(running.into_iter().map(|thread_id| ControlSession { tab_id: None, thread_id }));
        sessions
    }

    /// The call counts as running until the guard drops.
    pub(super) fn begin_call(self: &std::sync::Arc<Self>, call: &AgentToolCall) -> CallGuard {
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
        let id = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let started_at = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis() as u64)
            .unwrap_or(0);
        let tab_id = call.args.get("tabId").and_then(Value::as_str).map(str::to_string);
        lock(&self.calls).push(ActiveCall {
            id,
            thread_id: call.thread_id.clone(),
            turn_id: call.turn_id.clone(),
            tab_id: tab_id.clone(),
            tool: call.tool.clone(),
            started_at: iso_time(started_at),
        });
        {
            let mut held = lock(&self.held_turns);
            match held.iter_mut().find(|t| t.thread_id == call.thread_id && t.turn_id == call.turn_id) {
                Some(turn) => {
                    turn.call_id = id;
                    turn.tab_id = tab_id;
                    turn.tool = call.tool.clone();
                }
                None => held.push(HeldTurn {
                    thread_id: call.thread_id.clone(),
                    turn_id: call.turn_id.clone(),
                    call_id: id,
                    tab_id,
                    tool: call.tool.clone(),
                    started_at: iso_time(started_at),
                    started_ms: started_at,
                }),
            }
        }
        self.emit_changed();
        CallGuard { app: self.clone(), id }
    }

    pub(super) fn note_tool_use(&self, call: &AgentToolCall, tab_id: &str) {
        if let Some(tab) = lock(&self.state).tab_mut(tab_id) {
            tab.last_tool = Some((call.thread_id.clone(), super::now_ms()));
        }
    }

    pub(super) fn other_chats(&self, call: &AgentToolCall) -> OtherChats {
        let held = lock(&self.held_turns);
        let turns = held.iter().filter(|turn| turn.thread_id != call.thread_id).map(|turn| (turn.thread_id.clone(), turn.tab_id.clone()));
        OtherChats { thread_id: call.thread_id.clone(), turns: turns.collect() }
    }

    /// The marks of all agents. The calls are locked first, as in `drop_leftover_turns`: in the other order the two wait
    /// for each other and never end.
    pub(super) fn all_sessions(&self) -> Vec<Value> {
        let calls = lock(&self.calls);
        let held = lock(&self.held_turns);
        sessions_json(&held, &calls)
    }

    pub(super) fn sessions_of(&self, keep: impl Fn(&str) -> bool) -> Vec<Value> {
        self.all_sessions().into_iter().filter(|session| session["threadId"].as_str().is_some_and(&keep)).collect()
    }

    /// `endControl(threadId, turnId)`: the turn ended, so its mark goes.
    pub fn end_agent_control(&self, thread_id: &str, turn_id: &str) {
        let before = {
            let mut held = lock(&self.held_turns);
            let before = held.len();
            held.retain(|t| !(t.thread_id == thread_id && t.turn_id == turn_id));
            before != held.len()
        };
        self.hand_off_dialogs(thread_id, turn_id);
        if before {
            self.emit_changed();
        }
    }

    /// Drops the turns that ended without an `end_agent_control` (a crash): no call, and the thread runs no turn.
    fn drop_leftover_turns(&self, running: &[String]) {
        let now = super::now_ms();
        let calls = lock(&self.calls);
        let changed = {
            let mut held = lock(&self.held_turns);
            let before = held.len();
            held.retain(|t| {
                calls.iter().any(|c| c.thread_id == t.thread_id && c.turn_id == t.turn_id)
                    || running.contains(&t.thread_id)
                    || now.saturating_sub(t.started_ms) < HELD_LEFTOVER_MS
            });
            before != held.len()
        };
        drop(calls);
        if changed {
            self.emit_changed();
        }
    }

    async fn close_noted(&self, chosen: Vec<(String, ClosedReason)>) {
        for (id, reason) in chosen {
            lock(&self.closed_notes).note(&id, reason);
            if let Err(e) = self.close(&id).await {
                self.shell.log("close agent tab", &e.message);
            }
        }
    }

    /// The message for a tab that the app closed (idle or limit), if it did.
    pub(super) fn closed_tab_message(&self, tab_id: &str) -> Option<String> {
        lock(&self.closed_notes).message(tab_id)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tablimits::OTHER_AGENT_TAB_EVICT_MS;

    fn tab(id: &str, agent: &str, last: u64, url: &str) -> AppTab {
        let mut t = AppTab::new(id.into(), url.into(), Some(format!("thread-{agent}")), Some(agent.into()));
        t.last_used_at = last;
        t
    }

    fn state(tabs: Vec<AppTab>) -> State {
        State {
            tabs,
            active: None,
            visible: false,
            bounds: None,
            target: super::super::ViewTarget::Main,
            shown: None,
            user_control: Default::default(),
            takeover: Default::default(),
            teach: Default::default(),
            write_path: Default::default(),
            crashes: vec![],
            destroying: false,
        }
    }

    #[test]
    fn asleep_and_hidden_tabs_count_and_the_least_used_closes() {
        let mut asleep = tab("asleep", "a", 100, "http://127.0.0.1/");
        asleep.pending_restore = true;
        let mut hidden = tab("hidden", "b", 50, "https://claude.ai/");
        hidden.host_id = Some("h1".into());
        let s = state(vec![asleep, hidden, tab("new", "b", 300, "http://127.0.0.1:8765/index.html")]);
        // Limit 3, 3 open: the 4th tab closes the least recently used free tab first.
        let now = 2 * 60 * 60 * 1000;
        assert_eq!(plan_room(&s, Some("thread-b"), Some("b"), 3, &[], now).unwrap(), vec!["hidden"]);
        assert_eq!(plan_room(&s, Some("thread-b"), Some("b"), 4, &[], now).unwrap(), Vec::<String>::new());
    }

    #[test]
    fn a_full_limit_of_busy_tabs_refuses_with_a_message() {
        let mut busy = tab("busy", "a", 0, "https://x.test/");
        busy.pending_operations = 1;
        let mut s = state(vec![busy, tab("shown", "a", 0, "https://y.test/")]);
        s.shown = Some("shown".into());
        let e = plan_room(&s, Some("thread-a"), Some("a"), 2, &[], 10_000_000).unwrap_err();
        assert!(e.contains("agents have 2 of 2 tabs open"), "{e}");
    }

    #[test]
    fn another_agents_tab_in_use_now_is_kept() {
        let s = state(vec![tab("other", "z", 1_000, "https://x.test/")]);
        assert!(plan_room(&s, Some("thread-a"), Some("a"), 1, &[], 1_000 + OTHER_AGENT_TAB_EVICT_MS - 1).is_err());
        assert_eq!(plan_room(&s, Some("thread-a"), Some("a"), 1, &[], 1_000 + OTHER_AGENT_TAB_EVICT_MS).unwrap(), vec!["other"]);
    }

    #[test]
    fn the_sweep_closes_idle_asleep_and_hidden_tabs_but_not_user_or_shown_tabs() {
        let mut asleep = tab("asleep", "a", 0, "http://127.0.0.1/");
        asleep.pending_restore = true;
        let mut hidden = tab("hidden", "a", 0, "https://claude.ai/");
        hidden.host_id = Some("h".into());
        let mut user = tab("user", "a", 0, "https://u.test/");
        user.user_opened = true;
        let shown = tab("shown", "a", 0, "https://s.test/");
        let fresh = tab("fresh", "a", 50_000, "https://f.test/");
        let mut s = state(vec![asleep, hidden, user, shown, fresh]);
        s.shown = Some("shown".into());
        assert!(plan_sweep(&s, 20, &[], AGENT_TAB_IDLE_CLOSE_MS - 1).is_empty());
        let closed = plan_sweep(&s, 20, &[], AGENT_TAB_IDLE_CLOSE_MS);
        assert_eq!(closed, vec![("asleep".to_string(), ClosedReason::Idle), ("hidden".to_string(), ClosedReason::Idle)]);
    }

    #[test]
    fn the_sweep_enforces_a_lowered_limit() {
        let s = state(vec![tab("a1", "a", 50_000, "https://1.test/"), tab("a2", "a", 60_000, "https://2.test/"), tab("a3", "a", 65_000, "https://3.test/")]);
        // Not idle yet, and not used in the last 30 s: the least recently used tabs close down to the limit.
        assert_eq!(plan_sweep(&s, 1, &[], 100_000), vec![("a1".to_string(), ClosedReason::Limit), ("a2".to_string(), ClosedReason::Limit)]);
    }

    #[test]
    fn the_same_address_of_the_same_agent_is_reused() {
        let url = "http://127.0.0.1:8765/index.html";
        let mut user = tab("user", "a", 0, url);
        user.user_opened = true;
        let s = state(vec![user, tab("other", "z", 0, url), tab("mine", "a", 0, url)]);
        let others = |turns: Vec<(String, Option<String>)>| OtherChats { thread_id: "thread-x".into(), turns };
        let found = |agent: &str, url: &str| reusable(&s, &others(vec![]), Some(agent), None, url).into_iter().map(|(id, _)| id).collect::<Vec<_>>();
        assert_eq!(found("a", url), ["mine"]);
        assert!(found("a", "https://else.test/").is_empty());
        assert!(found("q", url).is_empty());
        assert!(reusable(&s, &others(vec![("thread-y".into(), Some("mine".into()))]), Some("a"), None, url).is_empty());
    }

    #[test]
    fn a_tab_of_a_working_chat_is_marked() {
        let mut opened = tab("opened", "a", 0, "https://x.test/");
        opened.last_tool = Some(("thread-y".into(), super::super::now_ms()));
        let chats = |thread: &str, turns: Vec<(String, Option<String>)>| OtherChats { thread_id: thread.into(), turns };
        let working = chats("thread-x", vec![("thread-y".into(), None)]);
        assert!(working.work_in(&opened) && working.used_lately(&opened));
        let ended = chats("thread-x", vec![]);
        assert!(!ended.work_in(&opened) && ended.used_lately(&opened));
        assert!(!chats("thread-y", vec![]).used_lately(&opened));
        opened.last_tool = Some(("thread-y".into(), 0));
        assert!(!ended.used_lately(&opened));
    }

    #[test]
    fn a_tab_of_the_browser_profile_before_the_change_is_not_reused() {
        let url = "http://127.0.0.1:8765/index.html";
        let own = TabSession::Agent { key: "k".into() };
        let mut separate = tab("own", "a", 0, url);
        separate.agent_session = Some("k".into());
        let s = state(vec![tab("shared", "a", 0, url), separate]);
        let others = OtherChats { thread_id: "thread-x".into(), turns: vec![] };
        let found = |session: Option<&TabSession>| reusable(&s, &others, Some("a"), session, url).into_iter().map(|(id, _)| id).collect::<Vec<_>>();
        assert_eq!(found(Some(&own)), ["own"]);
        assert_eq!(found(None), ["shared"]);
        assert!(found(Some(&TabSession::Profile { profile_id: "p".into() })).is_empty());
    }

    #[test]
    fn closed_notes_give_the_reason() {
        let mut n = ClosedNotes::default();
        n.note("t1", ClosedReason::Idle);
        assert!(n.message("t1").unwrap().contains("no agent used it for 1 minute"));
        assert!(n.message("t2").is_none());
    }

    #[test]
    fn a_running_turn_or_call_holds_its_tabs_from_the_idle_close() {
        let s = state(vec![tab("mine", "a", 0, "https://m.test/"), tab("other", "b", 0, "https://o.test/")]);
        let turn = [ControlSession { tab_id: None, thread_id: "thread-a".into() }];
        let closed = plan_sweep(&s, 20, &turn, AGENT_TAB_IDLE_CLOSE_MS);
        assert_eq!(closed, vec![("other".to_string(), ClosedReason::Idle)]);
        let call = [ControlSession { tab_id: Some("other".into()), thread_id: "thread-z".into() }];
        assert_eq!(plan_sweep(&s, 20, &call, AGENT_TAB_IDLE_CLOSE_MS), vec![("mine".to_string(), ClosedReason::Idle)]);
    }

    #[test]
    fn the_time_is_iso() {
        assert_eq!(iso_time(1_781_000_000_123), "2026-06-09T10:13:20.123Z");
    }

    #[test]
    fn a_turn_holds_its_session_between_calls() {
        let held = [HeldTurn {
            thread_id: "t".into(),
            turn_id: "u".into(),
            call_id: 3,
            tab_id: Some("tab".into()),
            tool: "click".into(),
            started_at: "2026-12-16T10:00:00.000Z".into(),
            started_ms: 0,
        }];
        let waiting = sessions_json(&held, &[]);
        assert_eq!((waiting[0]["id"].as_str(), waiting[0]["phase"].as_str(), waiting[0]["tabId"].as_str()), (Some("t:u"), Some("waiting"), Some("tab")));
        let call = ActiveCall { id: 4, thread_id: "t".into(), turn_id: "u".into(), tab_id: Some("other".into()), tool: "type".into(), started_at: "x".into() };
        let acting = sessions_json(&held, &[call]);
        assert_eq!((acting[0]["phase"].as_str(), acting[0]["tabId"].as_str(), acting[0]["action"].as_str()), (Some("acting"), Some("other"), Some("type")));
        assert_eq!(acting[0]["startedAt"], "2026-12-16T10:00:00.000Z");
    }
}
