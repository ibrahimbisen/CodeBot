//! Per-agent tab limits, tab limit per owner, idle close and the "your tab was closed" notes.
//! Pure state machine over a list of tab records: port of the tab bookkeeping in `backend/browser-host.ts`
//! (`#makeAgentTabRoom`, `#leastUsedFreeTab`, `#closeIdleAgentTabs`, `applyAgentTabLimit`, `#hasTabCapacity`,
//! `#noteClosedTab`, `CLOSED_TAB_ERRORS`). Time is passed in (`now_ms`), so tests use fake clocks.
//! The caller closes the tabs the plan names (the host does the real close) and reports what it did.

use std::collections::{HashSet, VecDeque};

/// `INPUT_LIMITS.browserTabs`.
pub const DEFAULT_TAB_LIMIT: usize = 25;
pub const AGENT_TAB_IDLE_CLOSE_MS: u64 = 60_000;
pub const OTHER_AGENT_TAB_EVICT_MS: u64 = 30_000;
pub const PAGE_CLOSED_TAB_LIMIT: usize = 32;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ClosedReason {
    Page,
    Idle,
    Limit,
}

/// `CLOSED_TAB_ERRORS` (idle text: "1 minute").
pub fn closed_tab_error(reason: ClosedReason, tab_id: &str) -> String {
    match reason {
        ClosedReason::Page => format!("Browser tab {tab_id} is closed: the page in it closed its own tab (a script of the site called window.close()). The browser did not fail. Open the address again if you need the page. A site that closes its tab each time does not let an automated browser use it."),
        ClosedReason::Idle => format!("Browser tab {tab_id} is closed: no agent used it for {} minute, so CodeBot closed it to free memory. Open the address again if you still need the page.", AGENT_TAB_IDLE_CLOSE_MS / 60_000),
        ClosedReason::Limit => format!("Browser tab {tab_id} is closed: the browser tab limit for agents was reached, and this tab was the least recently used free tab. Open the address again if you still need the page."),
    }
}

/// `error.backend.browserTabLimit`.
pub fn tab_limit_message(limit: usize) -> String {
    format!("The browser can have up to {limit} open tabs.")
}

/// `error.backend.browserAgentTabLimit`.
pub fn agent_tab_limit_message(open: usize, limit: usize) -> String {
    format!("The browser tab limit is reached: agents have {open} of {limit} tabs open, and each one is in use. Close a tab that you no longer need, or try again when a tab is free. The user can change the limit in Settings > General > Browser.")
}

/// `error.backend.browserLowMemory` / `browserNoMemory` (the host decides when memory is low).
pub const LOW_MEMORY_MESSAGE: &str = "This server is low on memory, so the browser cannot open another tab. Close a tab, or wait for other agents to finish.";
pub const NO_MEMORY_MESSAGE: &str = "This server is almost out of memory, so the browser cannot open a tab now. Wait for other agents to finish, then try again.";

#[derive(Clone, Debug, Default)]
pub struct TabMeta {
    pub id: String,
    pub owner_thread: Option<String>,
    pub owner_agent: Option<String>,
    pub shared_threads: HashSet<String>,
    pub user_opened: bool,
    pub private_session: bool,
    /// The private browser context of a private tab (it closes with the tab).
    pub private_context: Option<String>,
    pub closing: bool,
    /// Parent tab of a popup (`popupParentId`) and the tab that opened this one (`openerTabId`).
    pub popup_parent: Option<String>,
    pub opener: Option<String>,
    pub last_used_at: u64,
    /// Shown to the user, busy, signing in over HTTP, take-over sign-in or teach recording
    /// (everything in TS `#tabHeld` except the control sessions, which are passed per call).
    pub held: bool,
    /// Pushed by the caller (see `tabsFlags`): the tab shares its browsing context with another tab, or keeps upload
    /// documents (`hasSharedBrowsingContext`, `hasUploadDocuments`): such a tab never sleeps.
    pub shared_context: bool,
    pub uploads: bool,
    /// A card or password is being filled (`secret`), a take-over or user control is running: no cookie banner clicks.
    pub secret: bool,
    pub takeover: bool,
    pub user_control: bool,
    /// Last requested address (TS `requestedUrl`): what a sleeping tab loads again.
    pub requested_url: Option<String>,
    /// Sleeping (page unloaded) and frozen (`Page.setWebLifecycleState`) tabs.
    pub sleeping: bool,
    pub frozen: bool,
}

/// An agent's running control session (`BrowserControlSession`): `tab_id` None means "the owner's tabs".
#[derive(Clone, Debug)]
pub struct ControlSession {
    pub tab_id: Option<String>,
    pub thread_id: String,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ClosedNote {
    pub owner_thread: Option<String>,
    pub owner_agent: Option<String>,
    pub shared_threads: HashSet<String>,
    pub reason: ClosedReason,
}

#[derive(Debug, PartialEq, Eq)]
pub enum RoomError {
    /// Message is `agent_tab_limit_message(open, limit)`.
    AgentLimit { open: usize, limit: usize },
    /// Message is `tab_limit_message(limit)`.
    OwnerLimit { limit: usize },
}

impl RoomError {
    pub fn message(&self) -> String {
        match self {
            RoomError::AgentLimit { open, limit } => agent_tab_limit_message(*open, *limit),
            RoomError::OwnerLimit { limit } => tab_limit_message(*limit),
        }
    }
}

#[derive(Default)]
pub struct TabLimits {
    /// Insertion order = TS `Map` order (it decides ties in the least-recently-used sort).
    tabs: Vec<TabMeta>,
    /// Oldest first, at most `PAGE_CLOSED_TAB_LIMIT` (TS `#pageClosedTabs`).
    closed: VecDeque<(String, ClosedNote)>,
}

impl TabLimits {
    pub fn new() -> Self {
        Self::default()
    }
    pub fn insert(&mut self, tab: TabMeta) {
        if let Some(t) = self.tabs.iter_mut().find(|t| t.id == tab.id) {
            *t = tab;
        } else {
            self.tabs.push(tab);
        }
    }
    pub fn remove(&mut self, id: &str) {
        self.tabs.retain(|t| t.id != id);
    }
    pub fn remove_with_context(&mut self, id: &str) -> Option<String> {
        let context = self.get(id).and_then(|t| t.private_context.clone());
        self.remove(id);
        context.filter(|context| self.tabs.iter().all(|t| t.private_context.as_ref() != Some(context)))
    }
    pub fn get(&self, id: &str) -> Option<&TabMeta> {
        self.tabs.iter().find(|t| t.id == id)
    }
    pub fn get_mut(&mut self, id: &str) -> Option<&mut TabMeta> {
        self.tabs.iter_mut().find(|t| t.id == id)
    }
    pub fn touch(&mut self, id: &str, now_ms: u64) {
        if let Some(t) = self.get_mut(id) {
            t.last_used_at = now_ms;
        }
    }
    pub fn ids(&self) -> Vec<String> {
        self.tabs.iter().map(|t| t.id.clone()).collect()
    }
    pub fn len(&self) -> usize {
        self.tabs.len()
    }
    pub fn is_empty(&self) -> bool {
        self.tabs.is_empty()
    }

    fn by_id(&self, id: &str) -> Option<&TabMeta> {
        self.tabs.iter().find(|t| t.id == id)
    }

    /// `#agentTab`
    fn agent_tab(t: &TabMeta) -> bool {
        (t.owner_thread.is_some() || t.owner_agent.is_some())
            && !t.user_opened
            && !t.private_session
            && !t.closing
    }

    fn popup_of_live_tab(&self, t: &TabMeta) -> bool {
        t.popup_parent.as_deref().is_some_and(|p| self.by_id(p).is_some())
    }

    /// `#agentTabCount`
    pub fn agent_tab_count(&self) -> usize {
        self.tabs
            .iter()
            .filter(|t| Self::agent_tab(t) && !self.popup_of_live_tab(t))
            .count()
    }

    /// `#family`: the tab and, transitively, every tab it opened or that is its popup. Order = discovery order.
    pub fn family(&self, id: &str) -> Vec<&TabMeta> {
        let Some(first) = self.by_id(id) else {
            return vec![];
        };
        let mut family = vec![first];
        let mut i = 0;
        while i < family.len() {
            let parent = family[i].id.clone();
            for child in &self.tabs {
                if family.iter().any(|f| f.id == child.id) {
                    continue;
                }
                if child.opener.as_deref() == Some(parent.as_str())
                    || child.popup_parent.as_deref() == Some(parent.as_str())
                {
                    family.push(child);
                }
            }
            i += 1;
        }
        family
    }

    fn family_last_used(&self, id: &str) -> u64 {
        self.family(id).iter().map(|t| t.last_used_at).max().unwrap_or(0)
    }

    /// `drivenByAgent`
    fn driven(sessions: &[ControlSession], t: &TabMeta) -> bool {
        sessions.iter().any(|s| {
            s.tab_id.as_deref() == Some(t.id.as_str())
                || (s.tab_id.is_none() && Some(&s.thread_id) == t.owner_thread.as_ref())
        })
    }

    fn held(t: &TabMeta, sessions: &[ControlSession]) -> bool {
        t.held || Self::driven(sessions, t)
    }

    /// `#mayFreeTab`: nothing in the family is held.
    fn may_free(&self, id: &str, sessions: &[ControlSession]) -> bool {
        !self.family(id).iter().any(|m| Self::held(m, sessions))
    }

    fn other_agent_still_works(&self, t: &TabMeta, now: u64, running: &dyn Fn(&str) -> bool) -> bool {
        if now.saturating_sub(self.family_last_used(&t.id)) >= OTHER_AGENT_TAB_EVICT_MS {
            return false;
        }
        t.owner_thread
            .iter()
            .chain(t.shared_threads.iter())
            .any(|th| running(th))
    }

    /// `#leastUsedFreeTab`. Control sessions without a tab id that belong to the opening thread do not hold its tabs.
    pub fn least_used_free_tab(
        &self,
        owner_thread: Option<&str>,
        owner_agent: Option<&str>,
        sessions: &[ControlSession],
        now: u64,
        thread_running: &dyn Fn(&str) -> bool,
    ) -> Option<String> {
        let sessions: Vec<ControlSession> = sessions
            .iter()
            .filter(|s| s.tab_id.is_some() || Some(s.thread_id.as_str()) != owner_thread)
            .cloned()
            .collect();
        let own = |t: &TabMeta| {
            (owner_agent.is_some() && t.owner_agent.as_deref() == owner_agent)
                || (owner_thread.is_some() && t.owner_thread.as_deref() == owner_thread)
        };
        let mut c: Vec<&TabMeta> = self
            .tabs
            .iter()
            .filter(|t| {
                Self::agent_tab(t)
                    && !self.popup_of_live_tab(t)
                    && self.may_free(&t.id, &sessions)
                    && (own(t) || !self.other_agent_still_works(t, now, thread_running))
            })
            .collect();
        // Stable sort: own tabs first, then least recently used family.
        c.sort_by(|l, r| {
            own(r)
                .cmp(&own(l))
                .then(self.family_last_used(&l.id).cmp(&self.family_last_used(&r.id)))
        });
        c.first().map(|t| t.id.clone())
    }

    /// `#noteClosedTab`: remember why a family was closed so later tool calls get a clear message.
    pub fn note_closed(&mut self, id: &str, reason: ClosedReason) {
        let notes: Vec<(String, ClosedNote)> = self
            .family(id)
            .iter()
            .map(|t| {
                (
                    t.id.clone(),
                    ClosedNote {
                        owner_thread: t.owner_thread.clone(),
                        owner_agent: t.owner_agent.clone(),
                        shared_threads: t.shared_threads.clone(),
                        reason,
                    },
                )
            })
            .collect();
        for (k, v) in notes {
            self.closed.retain(|(id, _)| *id != k);
            self.closed.push_back((k, v));
        }
        while self.closed.len() > PAGE_CLOSED_TAB_LIMIT {
            self.closed.pop_front();
        }
    }

    pub fn closed_note(&self, id: &str) -> Option<&ClosedNote> {
        self.closed.iter().find(|(k, _)| k == id).map(|(_, v)| v)
    }

    /// Close order of a family (`#closeFamily`: members reversed, so popups before the parent).
    pub fn family_close_order(&self, id: &str) -> Vec<String> {
        self.family(id).iter().rev().map(|t| t.id.clone()).collect()
    }

    /// `#hasTabCapacity` over `#ownedTabs`.
    pub fn has_tab_capacity(&self, owner_thread: Option<&str>, owner_agent: Option<&str>, limit: usize) -> bool {
        self.tabs
            .iter()
            .filter(|t| {
                !t.closing
                    && t.owner_thread.as_deref() == owner_thread
                    && (t.owner_agent.is_none() || t.owner_agent.as_deref() == owner_agent)
            })
            .count()
            < limit
    }

    /// `#makeAgentTabRoom`: closes least-used free families until a new agent tab fits. `close` is called with the
    /// tab ids to close, popups first. Returns the closed family heads or the error the TS code throws.
    #[allow(clippy::too_many_arguments)] // mirrors the TS call: owner, limit, control state, clock, close hook
    pub fn make_room(
        &mut self,
        owner_thread: Option<&str>,
        owner_agent: Option<&str>,
        limit: usize,
        sessions: &[ControlSession],
        now: u64,
        thread_running: &dyn Fn(&str) -> bool,
        close: &mut dyn FnMut(&str),
    ) -> Result<Vec<String>, RoomError> {
        let mut tried = HashSet::new();
        let mut closed = vec![];
        while self.agent_tab_count() >= limit {
            let free = self.least_used_free_tab(owner_thread, owner_agent, sessions, now, thread_running);
            match free {
                Some(f) if tried.insert(f.clone()) => {
                    self.close_family(&f, ClosedReason::Limit, close);
                    closed.push(f);
                }
                _ => {
                    return Err(RoomError::AgentLimit {
                        open: self.agent_tab_count(),
                        limit,
                    });
                }
            }
        }
        Ok(closed)
    }

    /// `applyAgentTabLimit`: the user lowered the limit; close free tabs until it fits (stops quietly when none is free).
    pub fn apply_limit(
        &mut self,
        limit: usize,
        sessions: &[ControlSession],
        now: u64,
        thread_running: &dyn Fn(&str) -> bool,
        close: &mut dyn FnMut(&str),
    ) -> Vec<String> {
        let mut tried = HashSet::new();
        let mut closed = vec![];
        while self.agent_tab_count() > limit {
            match self.least_used_free_tab(None, None, sessions, now, thread_running) {
                Some(f) if tried.insert(f.clone()) => {
                    self.close_family(&f, ClosedReason::Limit, close);
                    closed.push(f);
                }
                _ => break,
            }
        }
        closed
    }

    /// `#closeIdleAgentTabs`: held tabs get `last_used_at = now`; free agent families idle for `idle_close_ms` are closed.
    pub fn close_idle(
        &mut self,
        idle_close_ms: Option<u64>,
        sessions: &[ControlSession],
        now: u64,
        close: &mut dyn FnMut(&str),
    ) -> Vec<String> {
        let Some(idle) = idle_close_ms else {
            return vec![];
        };
        let ids: Vec<String> = self.tabs.iter().map(|t| t.id.clone()).collect();
        let mut closed = vec![];
        for id in ids {
            let Some(t) = self.by_id(&id) else { continue };
            if !Self::agent_tab(t) {
                continue;
            }
            if Self::held(t, sessions) {
                self.touch(&id, now);
                continue;
            }
            if !self.may_free(&id, sessions) || now.saturating_sub(self.family_last_used(&id)) < idle {
                continue;
            }
            self.close_family(&id, ClosedReason::Idle, close);
            closed.push(id);
        }
        closed
    }

    fn close_family(&mut self, id: &str, reason: ClosedReason, close: &mut dyn FnMut(&str)) {
        self.note_closed(id, reason);
        for m in self.family_close_order(id) {
            close(&m);
            self.remove(&m);
        }
    }

    /// A page closed its own tab (`window.close()`): remember it for the "closed" message.
    pub fn note_page_closed(&mut self, id: &str) {
        let Some(t) = self.by_id(id) else { return };
        if t.owner_thread.is_none() && t.owner_agent.is_none() {
            return;
        }
        self.note_closed(id, ClosedReason::Page);
    }
}

/// Idle sleep and freeze timings (TS `IDLE_TAB_SLEEP_MS`, `LOW_MEMORY_TAB_SLEEP_MS`, `AWAKE_TAB_GRACE_MS`,
/// `IDLE_TAB_FREEZE_MS`, `MAX_IDLE_AWAKE_TABS`).
pub const IDLE_TAB_SLEEP_MS: u64 = 15 * 60_000;
pub const LOW_MEMORY_TAB_SLEEP_MS: u64 = 5 * 60_000;
pub const AWAKE_TAB_GRACE_MS: u64 = 2 * 60_000;
pub const IDLE_TAB_FREEZE_MS: u64 = 2 * 60_000;
pub const MAX_IDLE_AWAKE_TABS: usize = 3;

#[derive(Clone, Copy, Debug)]
pub struct SleepRules {
    pub idle_ms: u64,
    pub awake_grace_ms: u64,
    pub freeze_ms: u64,
    pub max_awake: usize,
}

impl Default for SleepRules {
    fn default() -> Self {
        SleepRules { idle_ms: IDLE_TAB_SLEEP_MS, awake_grace_ms: AWAKE_TAB_GRACE_MS, freeze_ms: IDLE_TAB_FREEZE_MS, max_awake: MAX_IDLE_AWAKE_TABS }
    }
}

impl SleepRules {
    /// `idleMs = memoryLow ? LOW_MEMORY_TAB_SLEEP_MS : IDLE_TAB_SLEEP_MS`.
    pub fn with_memory(mut self, low: bool) -> Self {
        if low {
            self.idle_ms = self.idle_ms.min(LOW_MEMORY_TAB_SLEEP_MS);
        }
        self
    }
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct SleepPlan {
    pub freeze: Vec<String>,
    pub sleep: Vec<String>,
}

impl TabLimits {
    /// `#maySleep`: an owner, no popup, no shared browsing context, no tab it opened, no upload documents.
    fn may_sleep(&self, t: &TabMeta) -> bool {
        (t.owner_thread.is_some() || t.owner_agent.is_some())
            && !t.closing
            && t.popup_parent.is_none()
            && !t.shared_context
            && !self.tabs.iter().any(|c| c.opener.as_deref() == Some(t.id.as_str()))
            && !t.uploads
    }

    pub fn is_sleeping(&self, id: &str) -> bool {
        self.by_id(id).is_some_and(|t| t.sleeping)
    }

    pub fn set_sleeping(&mut self, id: &str, sleeping: bool) {
        if let Some(t) = self.get_mut(id) {
            t.sleeping = sleeping;
            if sleeping {
                t.frozen = false;
            }
        }
    }

    pub fn set_frozen(&mut self, id: &str, frozen: bool) {
        if let Some(t) = self.get_mut(id) {
            t.frozen = frozen;
        }
    }

    /// `#throttleHiddenTabs` (the freeze part) then `#sleepIdleTabs`. A tab that is in use (shown, busy, held) is touched
    /// instead of slept; the rest sleep after `idle_ms`, and tabs beyond the `max_awake` most recent ones after
    /// `awake_grace_ms`. `dialog_open` tabs are never frozen. The caller does the real freeze and sleep and calls
    /// `set_frozen` / `set_sleeping` for what worked.
    pub fn plan_sleep(&mut self, now: u64, rules: SleepRules, dialog_open: &dyn Fn(&str) -> bool) -> SleepPlan {
        let mut plan = SleepPlan::default();
        for i in 0..self.tabs.len() {
            let t = &self.tabs[i];
            if t.closing || t.held || t.sleeping || t.frozen {
                continue;
            }
            if self.may_sleep(t) && !dialog_open(&t.id) && now.saturating_sub(t.last_used_at) >= rules.freeze_ms {
                plan.freeze.push(t.id.clone());
            }
        }
        let mut awake: Vec<(String, u64)> = vec![];
        for i in 0..self.tabs.len() {
            let t = &self.tabs[i];
            if t.sleeping || !self.may_sleep(t) {
                continue;
            }
            if t.held {
                let id = t.id.clone();
                self.touch(&id, now);
            } else if now.saturating_sub(t.last_used_at) >= rules.idle_ms {
                plan.sleep.push(t.id.clone());
            } else {
                awake.push((t.id.clone(), t.last_used_at));
            }
        }
        awake.sort_by_key(|a| std::cmp::Reverse(a.1));
        for (id, last) in awake.into_iter().skip(rules.max_awake) {
            if now.saturating_sub(last) >= rules.awake_grace_ms {
                plan.sleep.push(id);
            }
        }
        // A tab that sleeps is not frozen first.
        plan.freeze.retain(|f| !plan.sleep.contains(f));
        plan
    }

    /// `releaseIdleTabs`: tabs of owners whose threads are not running (free memory when work ends).
    pub fn plan_release(&self, running: &dyn Fn(&str) -> bool) -> Vec<String> {
        self.tabs
            .iter()
            .filter(|t| !t.sleeping && t.owner_thread.is_some() && self.may_sleep(t) && !t.held)
            .filter(|t| !t.owner_thread.iter().chain(t.shared_threads.iter()).any(|id| running(id)))
            .map(|t| t.id.clone())
            .collect()
    }

    /// `#agentRunsTab`: an owner, and not a secret fill, a take-over or user control.
    pub fn agent_runs(&self, id: &str) -> bool {
        self.by_id(id).is_some_and(|t| (t.owner_thread.is_some() || t.owner_agent.is_some()) && !t.secret && !t.takeover && !t.user_control)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn agent(id: &str, thread: &str, last: u64) -> TabMeta {
        TabMeta {
            id: id.into(),
            owner_thread: Some(thread.into()),
            owner_agent: Some("a1".into()),
            last_used_at: last,
            ..Default::default()
        }
    }
    fn none(_: &str) -> bool {
        false
    }

    #[test]
    fn messages_match_ts_text() {
        assert_eq!(tab_limit_message(25), "The browser can have up to 25 open tabs.");
        assert!(agent_tab_limit_message(3, 3).starts_with("The browser tab limit is reached: agents have 3 of 3 tabs open, and each one is in use."));
        assert!(closed_tab_error(ClosedReason::Idle, "t1").contains("no agent used it for 1 minute"));
        assert!(closed_tab_error(ClosedReason::Limit, "t1").contains("least recently used free tab"));
        assert!(closed_tab_error(ClosedReason::Page, "t1").contains("window.close()"));
    }

    #[test]
    fn a_private_context_ends_with_its_last_tab() {
        let mut l = TabLimits::new();
        for id in ["page", "popup"] {
            l.insert(TabMeta { id: id.into(), private_session: true, private_context: Some("c1".into()), ..Default::default() });
        }
        l.insert(agent("other", "t1", 1));
        assert_eq!(l.remove_with_context("popup"), None);
        assert_eq!(l.remove_with_context("other"), None);
        assert_eq!(l.remove_with_context("page").as_deref(), Some("c1"));
        assert_eq!(l.remove_with_context("page"), None);
    }

    #[test]
    fn closes_the_least_recently_used_own_tab_when_full() {
        let mut l = TabLimits::new();
        l.insert(agent("a", "t1", 300));
        l.insert(agent("b", "t1", 100));
        l.insert(agent("c", "t1", 200));
        let mut closed = vec![];
        let r = l.make_room(Some("t1"), Some("a1"), 3, &[], 1000, &none, &mut |id| closed.push(id.to_string()));
        assert_eq!(r.unwrap(), vec!["b"]);
        assert_eq!(closed, vec!["b"]);
        assert_eq!(l.agent_tab_count(), 2);
        let n = l.closed_note("b").unwrap();
        assert_eq!(n.reason, ClosedReason::Limit);
        assert_eq!(n.owner_thread.as_deref(), Some("t1"));
    }

    #[test]
    fn fails_with_the_ts_message_when_every_tab_is_held() {
        let mut l = TabLimits::new();
        for (i, id) in ["a", "b"].iter().enumerate() {
            let mut t = agent(id, "t1", i as u64);
            t.held = true;
            l.insert(t);
        }
        let e = l.make_room(Some("t1"), Some("a1"), 2, &[], 10, &none, &mut |_| {}).unwrap_err();
        assert_eq!(e, RoomError::AgentLimit { open: 2, limit: 2 });
        assert!(e.message().contains("agents have 2 of 2 tabs open"));
    }

    #[test]
    fn a_running_control_session_holds_the_tab() {
        let mut l = TabLimits::new();
        l.insert(agent("a", "t1", 0));
        l.insert(agent("b", "t2", 5));
        let s = [ControlSession { tab_id: None, thread_id: "t1".into() }];
        // Another thread opens: t1's tab is driven, so the free one is b.
        assert_eq!(l.least_used_free_tab(Some("t3"), None, &s, 100, &none).as_deref(), Some("b"));
        // The opening thread's own session does not hold its tabs.
        assert_eq!(l.least_used_free_tab(Some("t1"), Some("a1"), &s, 100, &none).as_deref(), Some("a"));
        // A session on a specific tab always holds it.
        let s = [ControlSession { tab_id: Some("a".into()), thread_id: "t1".into() }];
        assert_eq!(l.least_used_free_tab(Some("t1"), Some("a1"), &s, 100, &none).as_deref(), Some("b"));
    }

    #[test]
    fn other_agents_recently_used_running_tab_is_kept() {
        let mut l = TabLimits::new();
        let mut other = agent("o", "t9", 90);
        other.owner_agent = Some("a9".into());
        l.insert(other);
        let running = |t: &str| t == "t9";
        // Used 10 s ago by a running thread: not evictable by someone else.
        assert_eq!(l.least_used_free_tab(Some("t1"), Some("a1"), &[], 100, &running), None);
        // After 30 s it is.
        assert_eq!(l.least_used_free_tab(Some("t1"), Some("a1"), &[], 120_000, &running).as_deref(), Some("o"));
        // A stopped thread's tab is free at once.
        assert_eq!(l.least_used_free_tab(Some("t1"), Some("a1"), &[], 100, &none).as_deref(), Some("o"));
    }

    #[test]
    fn own_tabs_go_first_and_popups_do_not_count() {
        let mut l = TabLimits::new();
        let mut other = agent("o", "t9", 0);
        other.owner_agent = Some("a9".into());
        l.insert(other);
        l.insert(agent("mine", "t1", 500));
        let mut pop = agent("pop", "t1", 600);
        pop.popup_parent = Some("mine".into());
        l.insert(pop);
        assert_eq!(l.agent_tab_count(), 2);
        assert_eq!(l.least_used_free_tab(Some("t1"), Some("a1"), &[], 1_000_000, &none).as_deref(), Some("mine"));
        // Closing the family closes the popup first.
        assert_eq!(l.family_close_order("mine"), vec!["pop", "mine"]);
        let mut order = vec![];
        l.make_room(Some("t1"), Some("a1"), 2, &[], 1_000_000, &none, &mut |id| order.push(id.to_string())).unwrap();
        assert_eq!(order, vec!["pop", "mine"]);
        assert!(l.closed_note("pop").is_some());
    }

    #[test]
    fn user_private_and_closing_tabs_are_not_agent_tabs() {
        let mut l = TabLimits::new();
        let mut a = agent("u", "t1", 0);
        a.user_opened = true;
        let mut b = agent("p", "t1", 0);
        b.private_session = true;
        let mut c = agent("c", "t1", 0);
        c.closing = true;
        l.insert(a);
        l.insert(b);
        l.insert(c);
        l.insert(TabMeta { id: "x".into(), ..Default::default() });
        assert_eq!(l.agent_tab_count(), 0);
    }

    #[test]
    fn idle_close_uses_a_fake_clock() {
        let mut l = TabLimits::new();
        l.insert(agent("a", "t1", 0));
        let mut h = agent("h", "t1", 0);
        h.held = true;
        l.insert(h);
        let mut closed = vec![];
        let ms = Some(AGENT_TAB_IDLE_CLOSE_MS);
        assert!(l.close_idle(ms, &[], 59_999, &mut |id| closed.push(id.into())).is_empty());
        // At the limit the free tab closes; the held tab is touched instead.
        let c = l.close_idle(ms, &[], 60_000, &mut |id| closed.push(id.to_string()));
        assert_eq!(c, vec!["a"]);
        assert_eq!(closed, vec!["a"]);
        assert_eq!(l.closed_note("a").unwrap().reason, ClosedReason::Idle);
        // The held tab's clock restarted at 60_000.
        assert!(l.close_idle(ms, &[], 119_999, &mut |_| {}).is_empty());
        // Off when no idle limit is configured.
        assert!(l.close_idle(None, &[], 10_000_000, &mut |_| {}).is_empty());
    }

    #[test]
    fn idle_family_uses_the_newest_member() {
        let mut l = TabLimits::new();
        l.insert(agent("parent", "t1", 0));
        let mut kid = agent("kid", "t1", 50_000);
        kid.opener = Some("parent".into());
        l.insert(kid);
        assert!(l.close_idle(Some(60_000), &[], 70_000, &mut |_| {}).is_empty());
        let c = l.close_idle(Some(60_000), &[], 110_000, &mut |_| {});
        assert_eq!(c, vec!["parent"]);
        assert_eq!(l.len(), 0);
    }

    #[test]
    fn lowering_the_limit_closes_free_tabs_and_stops_quietly() {
        let mut l = TabLimits::new();
        l.insert(agent("a", "t1", 3));
        l.insert(agent("b", "t1", 1));
        let mut h = agent("h", "t1", 2);
        h.held = true;
        l.insert(h);
        let c = l.apply_limit(1, &[], 10, &none, &mut |_| {});
        assert_eq!(c, vec!["b", "a"]);
        assert_eq!(l.agent_tab_count(), 1);
    }

    #[test]
    fn owner_capacity_counts_the_owners_tabs() {
        let mut l = TabLimits::new();
        l.insert(agent("a", "t1", 0));
        l.insert(agent("b", "t1", 0));
        assert!(l.has_tab_capacity(Some("t1"), Some("a1"), 3));
        assert!(!l.has_tab_capacity(Some("t1"), Some("a1"), 2));
        assert!(l.has_tab_capacity(Some("t2"), Some("a1"), 1));
        assert_eq!(RoomError::OwnerLimit { limit: 2 }.message(), "The browser can have up to 2 open tabs.");
    }

    #[test]
    fn closed_notes_keep_only_the_last_32() {
        let mut l = TabLimits::new();
        for i in 0..40 {
            l.insert(agent(&format!("t{i}"), "t1", 0));
            l.note_page_closed(&format!("t{i}"));
        }
        assert!(l.closed_note("t7").is_none());
        assert!(l.closed_note("t8").is_some());
        assert_eq!(l.closed_note("t39").unwrap().reason, ClosedReason::Page);
        // Tabs without an owner are not noted.
        l.insert(TabMeta { id: "free".into(), ..Default::default() });
        l.note_page_closed("free");
        assert!(l.closed_note("free").is_none());
    }

    #[test]
    fn sleep_plan_rules() {
        let none = |_: &str| false;
        let r = SleepRules::default();
        let mut l = TabLimits::new();
        for (i, id) in ["a", "b", "c", "d", "e"].iter().enumerate() {
            l.insert(agent(id, "t", 1_000 * i as u64));
        }
        // Nothing idle long enough: tabs beyond the 3 newest sleep only after the grace period.
        let p = l.plan_sleep(100_000, r, &none);
        assert_eq!(p, SleepPlan::default());
        let p = l.plan_sleep(2 * 60_000 + 1_500, r, &none);
        assert_eq!(p.sleep, vec!["b".to_string(), "a".to_string()]);
        // 15 minutes idle: everything sleeps.
        let mut l2 = TabLimits::new();
        l2.insert(agent("a", "t", 0));
        assert_eq!(l2.plan_sleep(IDLE_TAB_SLEEP_MS - 1, r, &none).sleep, Vec::<String>::new());
        assert_eq!(l2.plan_sleep(IDLE_TAB_SLEEP_MS, r, &none).sleep, vec!["a".to_string()]);
        // Low memory: 5 minutes.
        assert_eq!(l2.plan_sleep(LOW_MEMORY_TAB_SLEEP_MS, r.with_memory(true), &none).sleep, vec!["a".to_string()]);
        // Held: touched, never slept, never frozen.
        l2.get_mut("a").unwrap().held = true;
        let p = l2.plan_sleep(IDLE_TAB_SLEEP_MS * 3, r, &none);
        assert_eq!(p, SleepPlan::default());
        assert_eq!(l2.get_mut("a").unwrap().last_used_at, IDLE_TAB_SLEEP_MS * 3);
        // Freeze after 2 minutes unless a dialog is open; a tab that opened another, a popup or one with uploads never sleeps.
        l2.get_mut("a").unwrap().held = false;
        assert_eq!(l2.plan_sleep(IDLE_TAB_SLEEP_MS * 3 + 2 * 60_000, r, &|_| true).freeze, Vec::<String>::new());
        assert_eq!(l2.plan_sleep(IDLE_TAB_SLEEP_MS * 3 + 2 * 60_000, r, &none).freeze, vec!["a".to_string()]);
        let mut l3 = TabLimits::new();
        l3.insert(agent("p", "t", 0));
        let mut child = agent("c", "t", 0);
        child.opener = Some("p".into());
        l3.insert(child);
        let mut up = agent("u", "t", 0);
        up.uploads = true;
        l3.insert(up);
        let mut pop = agent("o", "t", 0);
        pop.popup_parent = Some("p".into());
        l3.insert(pop);
        assert_eq!(l3.plan_sleep(IDLE_TAB_SLEEP_MS, r, &none).sleep, vec!["c".to_string()]);
        // An unowned tab never sleeps.
        let mut l4 = TabLimits::new();
        l4.insert(TabMeta { id: "x".into(), ..Default::default() });
        assert!(l4.plan_sleep(IDLE_TAB_SLEEP_MS * 9, r, &none).sleep.is_empty());
    }

    #[test]
    fn release_idle_skips_running_threads() {
        let mut l = TabLimits::new();
        l.insert(agent("a", "t1", 0));
        l.insert(agent("b", "t2", 0));
        let mut s = agent("c", "t3", 0);
        s.shared_threads.insert("t1".into());
        l.insert(s);
        l.get_mut("b").unwrap().held = true;
        let running = |t: &str| t == "t1";
        assert_eq!(l.plan_release(&running), Vec::<String>::new());
        assert_eq!(l.plan_release(&|_| false), vec!["a".to_string(), "c".to_string()]);
    }
}
