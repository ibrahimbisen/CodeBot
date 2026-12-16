//! The agents' tab limit, the idle close and the tab reuse of the app. The app counts every agent tab it lists: a tab
//! with a page ("Hidden") and a tab without one (restored or slept, "Asleep"). The host counts only the tabs with a
//! page, so it alone let a 4th tab open over a limit of 3, and it never closed the tabs that were asleep.

use std::collections::VecDeque;
use std::time::Duration;

use serde_json::Value;

use super::text::{AppError, AppResult};
use super::{AppTab, BrowserApp, State, lock};
use crate::tablimits::{AGENT_TAB_IDLE_CLOSE_MS, ClosedReason, PAGE_CLOSED_TAB_LIMIT, TabLimits, TabMeta, closed_tab_error};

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
            || s.shown.as_deref() == Some(t.id.as_str())
            || s.user_control.contains(&t.id)
            || s.takeover.contains(&t.id)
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
pub(super) fn plan_room(s: &State, thread: Option<&str>, agent: Option<&str>, limit: usize, now: u64) -> Result<Vec<String>, String> {
    let mut chosen = vec![];
    let mut l = limits_of(s);
    l.make_room(thread, agent, limit, &[], now, &recently_used, &mut |id| chosen.push(id.to_string())).map_err(|e| e.message())?;
    Ok(chosen)
}

/// The tabs to close now: idle agent tabs, then free tabs over a lowered limit.
pub(super) fn plan_sweep(s: &State, limit: usize, now: u64) -> Vec<(String, ClosedReason)> {
    let mut l = limits_of(s);
    let mut chosen = vec![];
    l.close_idle(Some(AGENT_TAB_IDLE_CLOSE_MS), &[], now, &mut |id| chosen.push((id.to_string(), ClosedReason::Idle)));
    l.apply_limit(limit, &[], now, &recently_used, &mut |id| chosen.push((id.to_string(), ClosedReason::Limit)));
    chosen
}

/// An open tab of the same agent (or chat, for a tab without an agent) at this address: the agent gets it again.
pub(super) fn reusable(s: &State, thread: &str, agent: Option<&str>, url: &str) -> Option<String> {
    s.tabs
        .iter()
        .filter(|t| !t.user_opened && t.private.is_none() && !s.user_control.contains(&t.id))
        .filter(|t| match agent {
            Some(a) => t.owner_agent_id.as_deref() == Some(a),
            None => t.owner_agent_id.is_none() && t.owner_thread_id.as_deref() == Some(thread),
        })
        .find(|t| t.current_url() == url || t.requested_url == url)
        .map(|t| t.id.clone())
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
        let chosen = plan_room(&lock(&self.state), thread, agent, limit, super::now_ms()).map_err(AppError::new)?;
        self.close_noted(chosen.into_iter().map(|id| (id, ClosedReason::Limit)).collect()).await;
        Ok(())
    }

    /// One run of the idle close (every `SWEEP_EVERY`).
    pub(super) async fn sweep_agent_tabs(&self) {
        let limit = self.agent_tab_limit() as usize;
        let chosen = {
            let s = lock(&self.state);
            if s.destroying {
                return;
            }
            plan_sweep(&s, limit, super::now_ms())
        };
        self.close_noted(chosen).await;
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

    /// The agent's open tab at this address, woken, made active and counted as used.
    pub(super) async fn reuse_agent_tab(&self, thread: &str, agent: Option<&str>, url: &str) -> Option<Value> {
        let url = super::normalize_browser_url(url).ok()?;
        let id = reusable(&lock(&self.state), thread, agent, &url)?;
        self.require_tab(&id).await.ok()?;
        lock(&self.state).active = Some(id.clone());
        self.apply_view();
        self.emit_changed();
        Some(self.opened_tab(&id))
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
        assert_eq!(plan_room(&s, Some("thread-b"), Some("b"), 3, now).unwrap(), vec!["hidden"]);
        assert_eq!(plan_room(&s, Some("thread-b"), Some("b"), 4, now).unwrap(), Vec::<String>::new());
    }

    #[test]
    fn a_full_limit_of_busy_tabs_refuses_with_a_message() {
        let mut busy = tab("busy", "a", 0, "https://x.test/");
        busy.pending_operations = 1;
        let mut s = state(vec![busy, tab("shown", "a", 0, "https://y.test/")]);
        s.shown = Some("shown".into());
        let e = plan_room(&s, Some("thread-a"), Some("a"), 2, 10_000_000).unwrap_err();
        assert!(e.contains("agents have 2 of 2 tabs open"), "{e}");
    }

    #[test]
    fn another_agents_tab_in_use_now_is_kept() {
        let s = state(vec![tab("other", "z", 1_000, "https://x.test/")]);
        assert!(plan_room(&s, Some("thread-a"), Some("a"), 1, 1_000 + OTHER_AGENT_TAB_EVICT_MS - 1).is_err());
        assert_eq!(plan_room(&s, Some("thread-a"), Some("a"), 1, 1_000 + OTHER_AGENT_TAB_EVICT_MS).unwrap(), vec!["other"]);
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
        assert!(plan_sweep(&s, 20, AGENT_TAB_IDLE_CLOSE_MS - 1).is_empty());
        let closed = plan_sweep(&s, 20, AGENT_TAB_IDLE_CLOSE_MS);
        assert_eq!(closed, vec![("asleep".to_string(), ClosedReason::Idle), ("hidden".to_string(), ClosedReason::Idle)]);
    }

    #[test]
    fn the_sweep_enforces_a_lowered_limit() {
        let s = state(vec![tab("a1", "a", 50_000, "https://1.test/"), tab("a2", "a", 60_000, "https://2.test/"), tab("a3", "a", 65_000, "https://3.test/")]);
        // Not idle yet, and not used in the last 30 s: the least recently used tabs close down to the limit.
        assert_eq!(plan_sweep(&s, 1, 100_000), vec![("a1".to_string(), ClosedReason::Limit), ("a2".to_string(), ClosedReason::Limit)]);
    }

    #[test]
    fn the_same_address_of_the_same_agent_is_reused() {
        let url = "http://127.0.0.1:8765/index.html";
        let mut user = tab("user", "a", 0, url);
        user.user_opened = true;
        let s = state(vec![user, tab("other", "z", 0, url), tab("mine", "a", 0, url)]);
        assert_eq!(reusable(&s, "thread-x", Some("a"), url).as_deref(), Some("mine"));
        assert_eq!(reusable(&s, "thread-x", Some("a"), "https://else.test/"), None);
        assert_eq!(reusable(&s, "thread-x", Some("q"), url), None);
    }

    #[test]
    fn closed_notes_give_the_reason() {
        let mut n = ClosedNotes::default();
        n.note("t1", ClosedReason::Idle);
        assert!(n.message("t1").unwrap().contains("no agent used it for 1 minute"));
        assert!(n.message("t2").is_none());
    }
}
