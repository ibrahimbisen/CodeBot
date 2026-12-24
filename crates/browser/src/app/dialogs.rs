use std::future::Future;
use std::sync::Weak;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use serde_json::{Value, json};

use super::agent::{AgentToolCall, text_result};
use super::text::{AppError, AppResult, random_uuid};
use super::{AppTab, BrowserApp, State, lock, now_ms, unknown_tab};

const PERSON_ACTIVATION_MS: u64 = 5_000;
const DIALOG_EVENT_WAIT: Duration = Duration::from_secs(2);
const DIALOG_CLOSED: &str = "This dialog is closed. A person answered it, or the page closed it. Read the tab again.";
const DIALOG_FOR_PERSON: &str = "Only a person can answer this dialog in the tab. Ask the user to answer it.";
const PERSON_DIALOG_OPEN: &str =
    "A dialog is open in this tab, and only a person can answer it. Ask the user to answer it, then try again.";
const OWN_DIALOG_NOTE: &str = "The page opened a dialog. Answer it with handle_dialog. Do not repeat the action: its input reached the page.";
const PERSON_DIALOG_NOTE: &str =
    "The page opened a dialog that only a person can answer. Ask the user to answer it, then read the tab again.";

static WATCHES: AtomicU64 = AtomicU64::new(1);

#[derive(Debug, Clone, PartialEq)]
pub(super) struct DialogOwner {
    thread_id: String,
    turn_id: String,
}

impl DialogOwner {
    fn of(call: &AgentToolCall) -> Self {
        Self { thread_id: call.thread_id.clone(), turn_id: call.turn_id.clone() }
    }
}

#[derive(Debug, Clone)]
pub(super) struct PageDialog {
    id: String,
    kind: String,
    message: String,
    owner: Option<DialogOwner>,
}

impl PageDialog {
    fn result(&self, tab_id: &str, owner: &DialogOwner) -> OpenDialog {
        let own = self.owner.as_ref() == Some(owner);
        let mut dialog = json!({ "type": self.kind, "message": self.message });
        if own {
            dialog["id"] = json!(self.id);
        }
        OpenDialog {
            tab_id: tab_id.to_owned(),
            dialog,
            note: if own { OWN_DIALOG_NOTE } else { PERSON_DIALOG_NOTE },
        }
    }
}

#[derive(Debug)]
pub(super) struct OpenDialog {
    tab_id: String,
    pub(super) dialog: Value,
    pub(super) note: &'static str,
}

impl OpenDialog {
    pub(super) fn to_json(&self) -> Value {
        json!({ "tabId": self.tab_id, "dialog": self.dialog, "note": self.note })
    }
}

pub(super) enum Acted<T> {
    Done(T),
    Dialog(OpenDialog),
}

#[derive(Default)]
pub(super) struct TabDialogs {
    open: Option<PageDialog>,
    watches: Vec<(u64, DialogOwner)>,
    pub(super) person_input_at: u64,
}

impl TabDialogs {
    pub(super) fn page_ended(&mut self) {
        self.open = None;
    }
}

struct Watch {
    app: Weak<BrowserApp>,
    tab_id: String,
    id: u64,
}

impl Drop for Watch {
    fn drop(&mut self) {
        let Some(app) = self.app.upgrade() else { return };
        if let Some(tab) = lock(&app.state).tab_mut(&self.tab_id) {
            tab.dialogs.watches.retain(|(id, _)| *id != self.id);
        }
    }
}

fn agent_runs(s: &State, tab: &AppTab) -> bool {
    (tab.owner_thread_id.is_some() || tab.owner_agent_id.is_some())
        && !s.takeover.contains(&tab.id)
        && !s.user_control.contains_key(&tab.id)
}

fn accepts_alert(s: &State, tab: &AppTab, kind: &str, now: u64) -> bool {
    kind == "alert"
        && tab.dialogs.watches.is_empty()
        && now.saturating_sub(tab.dialogs.person_input_at) >= PERSON_ACTIVATION_MS
        && agent_runs(s, tab)
}

impl BrowserApp {
    pub(super) async fn agent_dialog_opened(&self, host_id: &str, kind: &str, message: &str) -> bool {
        let Some(tab_id) = lock(&self.state).by_host(host_id).map(|tab| tab.id.clone()) else { return false };
        let accept = {
            let s = lock(&self.state);
            s.tab(&tab_id).is_some_and(|tab| accepts_alert(&s, tab, kind, now_ms()))
        };
        if accept {
            let answer = json!({ "tabId": host_id, "accept": true });
            return self.hosts.handle("handleDialog", answer).await.is_ok();
        }
        let message = self.dialog_text(&tab_id, message).await;
        if let Some(tab) = lock(&self.state).tab_mut(&tab_id) {
            let owner = tab.dialogs.watches.last().map(|(_, owner)| owner.clone());
            tab.dialogs.open = Some(PageDialog { id: random_uuid(), kind: kind.to_owned(), message, owner });
        }
        self.dialogs_changed.notify_waiters();
        false
    }

    pub(super) fn agent_dialog_closed(&self, host_id: &str) {
        if let Some(tab) = lock(&self.state).by_host_mut(host_id) {
            tab.dialogs.page_ended();
        }
    }

    pub(super) fn open_dialog(&self, tab_id: &str) -> Option<(String, String)> {
        let s = lock(&self.state);
        s.tab(tab_id)?.dialogs.open.as_ref().map(|dialog| (dialog.kind.clone(), dialog.message.clone()))
    }

    pub(super) fn hand_off_dialogs(&self, thread_id: &str, turn_id: &str) {
        let ended = DialogOwner { thread_id: thread_id.to_owned(), turn_id: turn_id.to_owned() };
        for tab in &mut lock(&self.state).tabs {
            if let Some(dialog) = tab.dialogs.open.as_mut().filter(|dialog| dialog.owner.as_ref() == Some(&ended)) {
                dialog.owner = None;
            }
        }
    }

    pub(super) fn require_no_dialog(&self, call: &AgentToolCall, tab_id: &str) -> AppResult<()> {
        let s = lock(&self.state);
        let Some(dialog) = s.tab(tab_id).and_then(|tab| tab.dialogs.open.as_ref()) else { return Ok(()) };
        if dialog.owner.as_ref() != Some(&DialogOwner::of(call)) {
            return Err(AppError::new(PERSON_DIALOG_OPEN));
        }
        Err(AppError::new(format!(
            "A {} dialog is open in this tab: {}. Answer it first with handle_dialog, dialogId {}.",
            dialog.kind,
            json!(dialog.message),
            dialog.id
        )))
    }

    fn watch_dialogs(&self, tab_id: &str, owner: DialogOwner) -> Watch {
        let id = WATCHES.fetch_add(1, Ordering::Relaxed);
        if let Some(tab) = lock(&self.state).tab_mut(tab_id) {
            tab.dialogs.watches.push((id, owner));
        }
        Watch { app: self.me.clone(), tab_id: tab_id.to_owned(), id }
    }

    async fn next_dialog(&self, tab_id: &str) -> PageDialog {
        loop {
            let changed = self.dialogs_changed.notified();
            tokio::pin!(changed);
            changed.as_mut().enable();
            let open = lock(&self.state).tab(tab_id).and_then(|tab| tab.dialogs.open.clone());
            if let Some(dialog) = open {
                return dialog;
            }
            changed.await;
        }
    }

    pub(super) async fn with_dialogs<T>(
        &self,
        call: &AgentToolCall,
        tab_id: &str,
        work: impl Future<Output = AppResult<T>>,
    ) -> AppResult<Acted<T>> {
        let owner = DialogOwner::of(call);
        let _watch = self.watch_dialogs(tab_id, owner.clone());
        tokio::select! {
            biased;
            dialog = self.next_dialog(tab_id) => Ok(Acted::Dialog(dialog.result(tab_id, &owner))),
            done = work => done.map(Acted::Done),
        }
    }

    pub(super) async fn answer_with_dialogs(
        &self,
        call: &AgentToolCall,
        tab_id: &str,
        work: impl Future<Output = AppResult<Value>>,
    ) -> AppResult<Value> {
        Ok(match self.with_dialogs(call, tab_id, work).await? {
            Acted::Done(answer) => answer,
            Acted::Dialog(dialog) => text_result(&dialog.to_json()),
        })
    }

    pub(super) async fn dialog_of_action(&self, outcome: &Value) {
        if outcome["dialog"].is_object() {
            tokio::time::sleep(DIALOG_EVENT_WAIT).await;
        }
    }

    pub(super) async fn agent_answer_dialog(&self, call: &AgentToolCall, tab_id: &str) -> AppResult<Value> {
        let id = call.args["dialogId"].as_str().unwrap_or_default();
        let accept = call.args["accept"] == json!(true);
        let owner = DialogOwner::of(call);
        let host_id = {
            let s = lock(&self.state);
            let tab = s.tab(tab_id).ok_or_else(|| unknown_tab(tab_id))?;
            let open = tab.dialogs.open.as_ref().filter(|dialog| dialog.id == id);
            let dialog = open.ok_or_else(|| AppError::new(DIALOG_CLOSED))?;
            if dialog.owner.as_ref() != Some(&owner) {
                return Err(AppError::new(DIALOG_FOR_PERSON));
            }
            tab.host_id.clone().ok_or_else(|| AppError::new(DIALOG_CLOSED))?
        };
        let _watch = self.watch_dialogs(tab_id, owner);
        let sent = self.host_call("handleDialog", json!({ "tabId": host_id, "accept": accept })).await;
        if let Some(tab) = lock(&self.state).tab_mut(tab_id)
            && tab.dialogs.open.as_ref().is_some_and(|dialog| dialog.id == id)
        {
            tab.dialogs.open = None;
        }
        sent.map_err(|_| AppError::new(DIALOG_CLOSED))?;
        let mut answer = match self.with_dialogs(call, tab_id, self.agent_status(tab_id)).await? {
            Acted::Done(status) => status,
            Acted::Dialog(next) => next.to_json(),
        };
        answer["answered"] = json!(if accept { "accepted" } else { "dismissed" });
        Ok(answer)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn owner(turn: &str) -> DialogOwner {
        DialogOwner { thread_id: "thread".into(), turn_id: turn.into() }
    }

    #[test]
    fn only_the_turn_of_the_action_gets_the_id_of_the_dialog() {
        let dialog = PageDialog {
            id: "d1".into(),
            kind: "confirm".into(),
            message: "Delete it?".into(),
            owner: Some(owner("one")),
        };
        let own = dialog.result("tab", &owner("one")).to_json();
        assert_eq!(own["dialog"], json!({ "id": "d1", "type": "confirm", "message": "Delete it?" }));
        assert_eq!(own["note"], OWN_DIALOG_NOTE);
        let other = dialog.result("tab", &owner("two")).to_json();
        assert_eq!(other["dialog"], json!({ "type": "confirm", "message": "Delete it?" }));
        assert_eq!(other["note"], PERSON_DIALOG_NOTE);
    }
}
