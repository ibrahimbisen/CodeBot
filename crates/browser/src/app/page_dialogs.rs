use super::agent::AgentToolCall;
use super::agent_snapshot::closed_tab;
use super::page_log::PageMessage;
use super::text::{AppError, AppResult, random_uuid};
use super::{AppTab, BrowserApp, State, lock, now_ms, unknown_tab};
use serde_json::{Value, json};
use std::future::Future;
use std::sync::Weak;
use std::time::Duration;

const PERSON_INPUT_MS: u64 = 5_000;
const INPUT_END_MS: u64 = 10_000;
const EVENT_WAIT: Duration = Duration::from_secs(2);
const DIALOG_CLOSED: &str = "This dialog is closed. A person answered it, or the page closed it. Read the tab again.";
const DIALOG_FOR_PERSON: &str = "Only a person can answer this dialog in the tab. Ask the user to answer it.";
const DIALOG_BLOCKS: &str = "A dialog is open in this tab, and only a person can answer it. Ask the user to answer it, then try again.";
const ALERT_ACCEPTED: &str = "The page showed an alert. CodeBot pressed OK so the app stays usable. Alert text: ";
const PROMPT_CANCELLED: &str = "The page asked for text in a prompt box. CodeBot pressed Cancel so the app stays usable. Prompt text: ";

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct DialogOwner {
    thread_id: String,
    turn_id: String,
}

impl DialogOwner {
    fn of(call: &AgentToolCall) -> DialogOwner {
        DialogOwner { thread_id: call.thread_id.clone(), turn_id: call.turn_id.clone() }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct PageDialog {
    id: String,
    kind: String,
    message: String,
    owner: Option<DialogOwner>,
}

impl PageDialog {
    pub(super) fn result(&self, tab_id: &str) -> Value {
        if self.owner.is_some() {
            return json!({
                "tabId": tab_id,
                "dialog": self.listed(),
                "note": "The page opened a dialog. Answer it with handle_dialog. Do not repeat the action: its input reached the page.",
            });
        }
        json!({
            "tabId": tab_id,
            "dialog": self.listed(),
            "note": "The page opened a dialog that only a person can answer. Ask the user to answer it, then read the tab again.",
        })
    }

    pub(super) fn listed(&self) -> Value {
        match &self.owner {
            Some(_) => json!({ "id": self.id, "type": self.kind, "message": self.message }),
            None => json!({ "type": self.kind, "message": self.message }),
        }
    }

    pub(super) fn refusal(&self, thread_id: &str, turn_id: Option<&str>) -> String {
        if !self.owner.as_ref().is_some_and(|owner| owner.thread_id == thread_id && turn_id.is_none_or(|turn| owner.turn_id == turn)) {
            return DIALOG_BLOCKS.to_string();
        }
        format!(
            "A {} dialog is open in this tab: {}. Answer it first with handle_dialog, dialogId {}.",
            self.kind,
            json!(self.message),
            self.id
        )
    }
}

#[derive(Debug, PartialEq)]
enum Plan {
    Answer { accept: bool, note: Option<&'static str> },
    Keep(Option<DialogOwner>),
}

fn plan(s: &State, tab: &AppTab, kind: &str, now: u64) -> Plan {
    let owned = tab.owner_thread_id.is_some() || tab.owner_agent_id.is_some();
    let held = s.user_control.contains_key(&tab.id) || s.takeover.contains_key(&tab.id);
    let person = held || now.saturating_sub(tab.person_input_at) < PERSON_INPUT_MS;
    let agent_runs = owned && !person;
    match kind {
        "beforeunload" if agent_runs => Plan::Answer { accept: true, note: None },
        "prompt" if agent_runs && tab.dialog_watches.is_empty() => Plan::Answer { accept: false, note: Some(PROMPT_CANCELLED) },
        "alert" if agent_runs && tab.dialog_watches.is_empty() => Plan::Answer { accept: true, note: Some(ALERT_ACCEPTED) },
        "alert" | "confirm" | "prompt" => Plan::Keep(tab.dialog_watches.last().cloned()),
        _ => Plan::Keep(None),
    }
}

pub(super) struct DialogWatch {
    app: Weak<BrowserApp>,
    tab_id: String,
    owner: DialogOwner,
}

impl Drop for DialogWatch {
    fn drop(&mut self) {
        let Some(app) = self.app.upgrade() else { return };
        let mut s = lock(&app.state);
        let Some(tab) = s.tab_mut(&self.tab_id) else { return };
        if let Some(index) = tab.dialog_watches.iter().rposition(|owner| *owner == self.owner) {
            tab.dialog_watches.remove(index);
        }
    }
}

impl BrowserApp {
    pub(super) fn watch_dialogs(&self, tab_id: &str, call: &AgentToolCall) -> DialogWatch {
        let owner = DialogOwner::of(call);
        if let Some(tab) = lock(&self.state).tab_mut(tab_id) {
            tab.dialog_watches.push(owner.clone());
        }
        DialogWatch { app: self.me.clone(), tab_id: tab_id.to_string(), owner }
    }

    pub(super) fn open_dialog(&self, tab_id: &str) -> Option<PageDialog> {
        lock(&self.state).tab(tab_id).and_then(|tab| tab.dialog.clone())
    }

    pub(super) fn open_dialog_text(&self, tab_id: &str) -> Option<(String, String)> {
        self.open_dialog(tab_id).map(|dialog| (dialog.kind, dialog.message))
    }

    async fn until_dialog(&self, tab_id: &str) -> PageDialog {
        loop {
            let changed = self.dialog_changed.notified();
            tokio::pin!(changed);
            changed.as_mut().enable();
            if let Some(dialog) = self.open_dialog(tab_id) {
                return dialog;
            }
            changed.await;
        }
    }

    pub(super) async fn or_dialog<T>(&self, tab_id: &str, work: impl Future<Output = AppResult<T>>) -> Result<AppResult<T>, PageDialog> {
        tokio::select! {
            biased;
            dialog = self.until_dialog(tab_id) => Err(dialog),
            outcome = work => Ok(outcome),
        }
    }

    pub(super) async fn unless_dialog<T>(&self, call: &AgentToolCall, tab_id: &str, work: impl Future<Output = AppResult<T>>) -> AppResult<T> {
        match self.or_dialog(tab_id, work).await {
            Ok(outcome) => outcome,
            Err(dialog) => Err(AppError::new(dialog.refusal(&call.thread_id, Some(&call.turn_id)))),
        }
    }

    pub(super) async fn dialog_of_input(&self, tab_id: &str, outcome: &Value) {
        if matches!(outcome["dialog"]["type"].as_str(), Some("alert" | "confirm" | "prompt")) {
            let _ = tokio::time::timeout(EVENT_WAIT, self.until_dialog(tab_id)).await;
        }
    }

    pub(super) async fn page_dialog_opened(&self, host_id: &str, kind: &str, message: &str) {
        let found = {
            let s = lock(&self.state);
            s.by_host(host_id).map(|tab| (tab.id.clone(), plan(&s, tab, kind, now_ms())))
        };
        let Some((tab_id, plan)) = found else { return };
        let text = self.dialog_text(&tab_id, message).await;
        match plan {
            Plan::Answer { accept, note } => {
                if let Err(error) = self.host_call("handleDialog", json!({ "tabId": host_id, "accept": accept })).await {
                    self.shell.log("handleDialog", &error.message);
                }
                if let Some(note) = note {
                    self.note_page(&tab_id, PageMessage { kind: "console", level: "warning", text: format!("{note}{text}"), url: None });
                }
            }
            Plan::Keep(owner) => {
                let dialog = PageDialog { id: random_uuid(), kind: kind.to_string(), message: text, owner };
                if let Some(tab) = lock(&self.state).by_host_mut(host_id) {
                    tab.dialog = Some(dialog);
                }
                self.dialog_changed.notify_waiters();
                self.pane.dialog_opened(host_id, kind, message).await;
                self.remote_dialog_opened(host_id, kind, message).await;
            }
        }
    }

    pub(super) fn page_dialog_closed(&self, host_id: &str) {
        if let Some(tab) = lock(&self.state).by_host_mut(host_id) {
            tab.dialog = None;
        }
        self.pane.dialog_closed(host_id);
        self.remote.dialog_closed(host_id);
    }

    pub(super) fn hand_off_dialogs(&self, thread_id: &str, turn_id: &str) {
        let ended = DialogOwner { thread_id: thread_id.to_string(), turn_id: turn_id.to_string() };
        for tab in &mut lock(&self.state).tabs {
            if let Some(dialog) = tab.dialog.as_mut().filter(|dialog| dialog.owner.as_ref() == Some(&ended)) {
                dialog.owner = None;
            }
        }
    }

    pub(super) async fn answer_agent_dialog(&self, call: &AgentToolCall, tab_id: &str, id: &str, accept: bool) -> AppResult<Value> {
        let host_id = {
            let s = lock(&self.state);
            let tab = s.tab(tab_id).ok_or_else(|| unknown_tab(tab_id))?;
            let dialog = tab.dialog.as_ref().filter(|dialog| dialog.id == id).ok_or_else(|| AppError::new(DIALOG_CLOSED))?;
            if dialog.owner.as_ref() != Some(&DialogOwner::of(call)) {
                return Err(AppError::new(DIALOG_FOR_PERSON));
            }
            tab.host_id.clone().ok_or_else(|| AppError::new(DIALOG_CLOSED))?
        };
        let _watch = self.watch_dialogs(tab_id, call);
        let answered = self.host_call("handleDialog", json!({ "tabId": host_id, "accept": accept })).await;
        if let Some(tab) = lock(&self.state).tab_mut(tab_id)
            && tab.dialog.as_ref().is_some_and(|dialog| dialog.id == id)
        {
            tab.dialog = None;
        }
        answered.map_err(|_| AppError::new(DIALOG_CLOSED))?;
        let status = self
            .or_dialog(tab_id, async {
                let _ = self.host_call("inputEnd", json!({ "tabId": host_id, "timeoutMs": INPUT_END_MS })).await;
                self.agent_status(tab_id).await
            })
            .await;
        let mut result = match status {
            Err(dialog) => dialog.result(tab_id),
            Ok(_) if lock(&self.state).tab(tab_id).is_none() => closed_tab(tab_id),
            Ok(status) => status?,
        };
        result["answered"] = json!(if accept { "accepted" } else { "dismissed" });
        Ok(result)
    }
}

#[cfg(test)]
mod tests {
    use super::super::ViewTarget;
    use super::*;

    fn state(tab: AppTab) -> State {
        State {
            tabs: vec![tab],
            active: None,
            visible: false,
            bounds: None,
            target: ViewTarget::Main,
            shown: None,
            user_control: Default::default(),
            takeover: Default::default(),
            teach: Default::default(),
            write_path: Default::default(),
            crashes: vec![],
            destroying: false,
        }
    }

    fn owner() -> DialogOwner {
        DialogOwner { thread_id: "t".into(), turn_id: "u".into() }
    }

    fn agent_tab() -> AppTab {
        AppTab::new("tab".into(), "https://a.test/".into(), Some("t".into()), Some("a".into()))
    }

    #[test]
    fn a_dialog_of_an_agent_action_goes_to_its_turn() {
        let mut tab = agent_tab();
        tab.dialog_watches.push(owner());
        let s = state(tab);
        assert_eq!(plan(&s, &s.tabs[0], "confirm", 100_000), Plan::Keep(Some(owner())));
        assert_eq!(plan(&s, &s.tabs[0], "alert", 100_000), Plan::Keep(Some(owner())));
        assert_eq!(plan(&s, &s.tabs[0], "prompt", 100_000), Plan::Keep(Some(owner())));
    }

    #[test]
    fn the_app_answers_what_the_page_opens_by_itself_in_an_agent_tab() {
        let s = state(agent_tab());
        assert_eq!(plan(&s, &s.tabs[0], "alert", 100_000), Plan::Answer { accept: true, note: Some(ALERT_ACCEPTED) });
        assert_eq!(plan(&s, &s.tabs[0], "prompt", 100_000), Plan::Answer { accept: false, note: Some(PROMPT_CANCELLED) });
        assert_eq!(plan(&s, &s.tabs[0], "beforeunload", 100_000), Plan::Answer { accept: true, note: None });
        assert_eq!(plan(&s, &s.tabs[0], "confirm", 100_000), Plan::Keep(None));
    }

    #[test]
    fn a_person_answers_the_dialogs_of_their_own_input() {
        let mut tab = agent_tab();
        tab.person_input_at = 98_000;
        let mut s = state(tab);
        assert_eq!(plan(&s, &s.tabs[0], "alert", 100_000), Plan::Keep(None));
        s.tabs[0].person_input_at = 0;
        s.user_control.insert("tab".into(), crate::app::ControlHolder::Local);
        assert_eq!(plan(&s, &s.tabs[0], "alert", 100_000), Plan::Keep(None));
        s.user_control.clear();
        s.tabs[0].owner_thread_id = None;
        s.tabs[0].owner_agent_id = None;
        assert_eq!(plan(&s, &s.tabs[0], "prompt", 100_000), Plan::Keep(None));
    }
}
