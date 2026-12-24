use super::agent::AgentToolCall;
use super::text::AppResult;
use super::{AppTab, BrowserApp, js_slice, lock};
use std::collections::HashMap;
use std::sync::Mutex;

const THIS_CHAT: &str = "this chat";
const NO_CHAT: &str = "none";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ThreadChat {
    pub agent_id: String,
    pub side_thread: Option<(String, String)>,
}

#[derive(Debug, Clone, Default)]
pub(super) struct TabOwner {
    thread: Option<String>,
    agent: Option<String>,
    shared: Vec<String>,
    private: bool,
}

impl TabOwner {
    pub(super) fn of(tab: &AppTab) -> TabOwner {
        TabOwner {
            thread: tab.owner_thread_id.clone(),
            agent: tab.owner_agent_id.clone(),
            shared: tab.shared_thread_ids.clone(),
            private: tab.private.is_some(),
        }
    }

    pub(super) fn thread(&self) -> Option<&str> {
        self.thread.as_deref()
    }
}

pub(super) struct Chats<'a> {
    app: &'a BrowserApp,
    thread_id: &'a str,
    agent_id: Option<&'a str>,
    known: Mutex<HashMap<String, Option<ThreadChat>>>,
}

impl Chats<'_> {
    fn chat(&self, thread_id: &str) -> Option<ThreadChat> {
        if let Some(chat) = lock(&self.known).get(thread_id) {
            return chat.clone();
        }
        let chat = self.app.shell.agent_chat(thread_id);
        lock(&self.known).insert(thread_id.to_string(), chat.clone());
        chat
    }

    fn own(&self, thread_id: &str) -> bool {
        self.chat(thread_id).is_some_and(|chat| Some(chat.agent_id.as_str()) == self.agent_id)
    }

    pub(super) fn of_agent(&self, tab: &TabOwner) -> bool {
        !tab.private && tab.agent.is_some() && tab.agent.as_deref() == self.agent_id
    }

    pub(super) fn may_use(&self, tab: &TabOwner) -> bool {
        if tab.thread.as_deref() == Some(self.thread_id) {
            return !tab.private && (tab.agent.is_none() || tab.agent.as_deref() == self.agent_id);
        }
        if !self.of_agent(tab) {
            return false;
        }
        tab.shared.iter().any(|id| id == self.thread_id)
            || (self.own(self.thread_id) && tab.thread.as_deref().is_none_or(|thread| self.own(thread)))
    }

    pub(super) fn label(&self, tab: &TabOwner) -> String {
        let Some(thread) = tab.thread.as_deref() else { return NO_CHAT.into() };
        if thread == self.thread_id {
            return THIS_CHAT.into();
        }
        match self.chat(thread).filter(|chat| Some(&chat.agent_id) == tab.agent.as_ref()) {
            None => "another conversation".into(),
            Some(ThreadChat { side_thread: None, .. }) => "main chat".into(),
            Some(ThreadChat { side_thread: Some((task_id, title)), .. }) => format!("side thread {} (taskId {task_id})", serde_json::json!(title)),
        }
    }
}

pub(super) fn of_another_chat(label: &str) -> bool {
    label != THIS_CHAT && label != NO_CHAT
}

pub(super) fn tabs_out_of_reach(count: usize) -> String {
    let (tabs, them) = if count == 1 { ("tab of this agent is", "it") } else { ("tabs of this agent are", "them") };
    format!(
        "{count} more {tabs} open in its other chats, and this chat cannot use {them}. To give a tab to this chat, ask the user to type @ in the message box of this chat, select the tab under \"Browser tabs\", and send the message."
    )
}

impl BrowserApp {
    pub(super) fn chats<'a>(&'a self, thread_id: &'a str, agent_id: Option<&'a str>) -> Chats<'a> {
        Chats { app: self, thread_id, agent_id, known: Mutex::default() }
    }

    pub(super) fn chats_of<'a>(&'a self, call: &'a AgentToolCall) -> Chats<'a> {
        self.chats(&call.thread_id, call.owner_agent_id.as_deref())
    }

    fn owner_of(&self, tab_id: &str) -> Option<TabOwner> {
        lock(&self.state).tab(tab_id).map(TabOwner::of)
    }

    pub fn agent_can_use_tab(&self, thread_id: &str, owner_agent_id: Option<&str>, tab_id: &str) -> bool {
        self.owner_of(tab_id).is_some_and(|owner| self.chats(thread_id, owner_agent_id).may_use(&owner))
    }

    pub fn tagged_tab(&self, tab_id: &str, agent_id: &str, thread_id: Option<&str>) -> Option<(String, String)> {
        let (shared, title, url) = {
            let mut s = lock(&self.state);
            let tab = s.tab_mut(tab_id).filter(|tab| tab.private.is_none() && tab.owner_agent_id.as_deref() == Some(agent_id))?;
            let new = thread_id.filter(|thread| tab.owner_thread_id.as_deref() != Some(thread) && !tab.shared_thread_ids.iter().any(|id| id == thread));
            tab.shared_thread_ids.extend(new.map(str::to_string));
            let url = tab.current_url();
            if tab.hides_agent_text() {
                let origin = url::Url::parse(&url).map(|url| url.origin().ascii_serialization()).unwrap_or_default();
                (new.is_some(), String::new(), origin)
            } else {
                (new.is_some(), tab.info.as_ref().map(|(_, title)| title.clone()).unwrap_or_default(), url)
            }
        };
        if shared {
            self.schedule_persist();
        }
        Some((js_slice(&self.shell.redact(&title), 2_000), self.shell.redact(&url)))
    }

    pub fn unshare_agent_thread(&self, thread_id: &str) {
        let changed = lock(&self.state).tabs.iter_mut().fold(false, |changed, tab| {
            let before = tab.shared_thread_ids.len();
            tab.shared_thread_ids.retain(|id| id != thread_id);
            changed || before != tab.shared_thread_ids.len()
        });
        if changed {
            self.schedule_persist();
        }
    }

    pub(super) async fn reuse_agent_tab(&self, call: &AgentToolCall, url: &str) -> AppResult<Option<serde_json::Value>> {
        let url = super::normalize_browser_url(url)?;
        let session = match &call.owner_agent_id {
            Some(agent) => match self.agent_tab_session(agent).await {
                Ok(session) => session,
                Err(_) => return Ok(None),
            },
            None => None,
        };
        let others = self.other_chats(call);
        let found = super::agent_tabs::reusable(&lock(&self.state), &others, call.owner_agent_id.as_deref(), session.as_ref(), &url);
        let id = {
            let chats = self.chats_of(call);
            found.into_iter().find(|(_, owner)| chats.may_use(owner)).map(|(id, _)| id)
        };
        let Some(id) = id else { return Ok(None) };
        if self.require_tab(&id).await.is_err() {
            return Ok(None);
        }
        lock(&self.state).active = Some(id.clone());
        self.apply_view();
        self.emit_changed();
        Ok(Some(self.opened_tab(&id)))
    }
}
