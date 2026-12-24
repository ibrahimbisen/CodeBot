use super::agent::AgentToolCall;
use super::chats::TabOwner;
use super::page_log::PageMessage;
use super::{BrowserApp, lock};
use serde_json::{Value, json};
use std::collections::{HashMap, VecDeque};

const MOST_RUNNING: usize = 4;
const MOST_BYTES: f64 = 2.0 * 1024.0 * 1024.0 * 1024.0;
const TOO_LARGE: &str = "Download stopped: the file is larger than 2 GiB, the download limit of this browser. No file was saved. The user can download it in their own web browser.";
const TOO_MANY: &str = "Download refused: 4 downloads are already in progress. No file was saved. Try again when one is done.";
const FAILED: &str = "Download failed before the file was complete. Try again.";
const KEPT_NOTES: usize = 20;
const KEPT_ENDED: usize = 100;

struct Note {
    guid: String,
    tab: TabOwner,
    thread_id: Option<String>,
    text: String,
}

#[derive(Clone)]
struct Source {
    tab_id: String,
    host_id: String,
    tab: TabOwner,
    thread_id: Option<String>,
    protected: bool,
}

#[derive(Default)]
pub(super) struct Downloads {
    running: HashMap<String, Source>,
    ended: VecDeque<String>,
    notes: Vec<Note>,
}

enum Step {
    Started,
    Completed,
    Stopped(&'static str),
    Dropped,
}

impl Downloads {
    fn end(&mut self, guid: &str) {
        self.running.remove(guid);
        self.ended.push_back(guid.to_string());
        if self.ended.len() > KEPT_ENDED {
            self.ended.pop_front();
        }
    }

    fn step(&mut self, guid: &str, state: &str, bytes: f64, source: impl FnOnce() -> Option<Source>) -> Option<(Source, Step)> {
        if self.ended.iter().any(|ended| ended == guid) {
            return None;
        }
        let known = self.running.get(guid).cloned();
        let step = match (&known, state) {
            (None, "inProgress") => {
                let source = source()?;
                if source.protected {
                    self.end(guid);
                    return Some((source, Step::Dropped));
                }
                if self.running.len() >= MOST_RUNNING {
                    self.end(guid);
                    return Some((source, Step::Stopped(TOO_MANY)));
                }
                self.running.insert(guid.to_string(), source.clone());
                return Some((source, Step::Started));
            }
            (None, _) => return None,
            (Some(_), "inProgress") if bytes <= MOST_BYTES => return None,
            (Some(_), "inProgress") => Step::Stopped(TOO_LARGE),
            (Some(_), "completed") => Step::Completed,
            (Some(_), _) => Step::Stopped(FAILED),
        };
        self.end(guid);
        known.map(|source| (source, step))
    }

    fn note(&mut self, guid: &str, source: &Source, text: String) {
        if let Some(note) = self.notes.iter_mut().find(|note| note.guid == guid) {
            note.text = text;
            return;
        }
        self.notes.push(Note { guid: guid.to_string(), tab: source.tab.clone(), thread_id: source.thread_id.clone(), text });
        let excess = self.notes.len().saturating_sub(KEPT_NOTES);
        self.notes.drain(..excess);
    }
}

impl BrowserApp {
    fn download_source(&self, payload: &Value) -> Option<Source> {
        let s = lock(&self.state);
        let session = payload["session"].as_str();
        let frame = payload["frameId"].as_str().unwrap_or_default();
        let mut pages: Vec<_> = s.tabs.iter().filter(|tab| tab.host_id.is_some() && Self::tab_partition(tab).as_deref() == session).collect();
        pages.sort_by_key(|tab| (tab.host_id.as_deref() == Some(frame), s.shown.as_deref() == Some(tab.id.as_str()), tab.last_used_at));
        let tab = pages.pop()?;
        let owner = TabOwner::of(tab);
        Some(Source {
            tab_id: tab.id.clone(),
            host_id: tab.host_id.clone()?,
            thread_id: tab.last_tool.as_ref().map(|(thread, _)| thread.clone()).or_else(|| owner.thread().map(str::to_string)),
            protected: tab.secret_running,
            tab: owner,
        })
    }

    pub(super) async fn download_event(&self, payload: &Value) {
        let guid = payload["guid"].as_str().unwrap_or_default();
        let size = |key: &str| payload[key].as_f64().unwrap_or_default();
        let bytes = size("received").max(size("total"));
        let step = lock(&self.downloads).step(guid, payload["state"].as_str().unwrap_or_default(), bytes, || self.download_source(payload));
        let Some((source, step)) = step else { return };
        let url = payload["url"].as_str().map(str::to_string);
        if matches!(step, Step::Dropped | Step::Stopped(TOO_LARGE | TOO_MANY)) {
            let cancelled = self.hosts.handle("cancelDownload", json!({ "tabId": source.host_id, "guid": guid })).await;
            if let Err(error) = cancelled {
                self.shell.log("cancel a download", &error.to_string());
            }
        }
        let text = match step {
            Step::Dropped => return,
            Step::Started => {
                let name = payload["filename"].as_str().unwrap_or_default();
                let folder = self.config.downloads_root.as_ref().map(|folder| format!(" in {}", folder.display())).unwrap_or_default();
                format!("started. The file {} saves{folder}. A later browser tool result says when it is complete.", json!(name))
            }
            Step::Stopped(reason) => {
                self.note_page(&source.tab_id, PageMessage { kind: "network", level: "error", text: reason.into(), url });
                reason.into()
            }
            Step::Completed => {
                let path = payload["path"].as_str().unwrap_or_default();
                let text = format!("Download complete: saved at {path} ({} bytes)", size("received").round());
                self.note_page(&source.tab_id, PageMessage { kind: "load", level: "info", text: text.clone(), url });
                format!("{text}.")
            }
        };
        let text = self.scrub(Some(&source.host_id), &format!("Browser download in tab {}: {text}", source.tab_id)).await;
        lock(&self.downloads).note(guid, &source, self.shell.redact(&text));
    }

    pub(super) fn with_download_notes(&self, call: &AgentToolCall, mut result: Value) -> Value {
        let waiting: Vec<(String, TabOwner)> = {
            let downloads = lock(&self.downloads);
            let of_call = downloads.notes.iter().filter(|note| note.thread_id.as_ref().is_none_or(|thread| *thread == call.thread_id));
            of_call.map(|note| (note.guid.clone(), note.tab.clone())).collect()
        };
        if waiting.is_empty() {
            return result;
        }
        let chats = self.chats_of(call);
        let due: Vec<String> = waiting.into_iter().filter(|(_, tab)| chats.may_use(tab)).map(|(guid, _)| guid).collect();
        let mut told = Vec::new();
        lock(&self.downloads).notes.retain(|note| {
            let tell = due.contains(&note.guid);
            told.extend(tell.then(|| note.text.clone()));
            !tell
        });
        if let Some(items) = result["contentItems"].as_array_mut().filter(|_| !told.is_empty()) {
            items.push(json!({ "type": "inputText", "text": told.join("\n") }));
        }
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn source(protected: bool) -> Option<Source> {
        Some(Source { tab_id: "t".into(), host_id: "h".into(), tab: TabOwner::default(), thread_id: None, protected })
    }

    fn named(step: Option<(Source, Step)>) -> &'static str {
        match step.map(|(_, step)| step) {
            None => "nothing",
            Some(Step::Started) => "started",
            Some(Step::Completed) => "completed",
            Some(Step::Dropped) => "dropped",
            Some(Step::Stopped(reason)) => reason,
        }
    }

    #[test]
    fn a_download_starts_once_and_ends_once() {
        let mut downloads = Downloads::default();
        assert_eq!(named(downloads.step("a", "completed", 1.0, || source(false))), "nothing");
        assert_eq!(named(downloads.step("a", "inProgress", 0.0, || source(false))), "started");
        assert_eq!(named(downloads.step("a", "inProgress", 5.0, || source(false))), "nothing");
        assert_eq!(named(downloads.step("a", "completed", 9.0, || source(false))), "completed");
        assert_eq!(named(downloads.step("a", "inProgress", 9.0, || source(false))), "nothing");
        assert_eq!(named(downloads.step("b", "inProgress", 0.0, || source(false))), "started");
        assert_eq!(named(downloads.step("b", "canceled", 0.0, || source(false))), FAILED);
        assert_eq!(named(downloads.step("c", "inProgress", 0.0, || None)), "nothing");
    }

    #[test]
    fn too_many_too_large_and_protected_downloads_stop() {
        let mut downloads = Downloads::default();
        assert_eq!(named(downloads.step("secret", "inProgress", 0.0, || source(true))), "dropped");
        for guid in ["1", "2", "3", "4"] {
            assert_eq!(named(downloads.step(guid, "inProgress", 0.0, || source(false))), "started");
        }
        assert_eq!(named(downloads.step("5", "inProgress", 0.0, || source(false))), TOO_MANY);
        assert_eq!(named(downloads.step("5", "completed", 0.0, || source(false))), "nothing");
        assert_eq!(named(downloads.step("1", "inProgress", MOST_BYTES + 1.0, || source(false))), TOO_LARGE);
        assert_eq!(named(downloads.step("6", "inProgress", 0.0, || source(false))), "started");
    }

    #[test]
    fn a_later_note_of_a_download_replaces_the_first_one() {
        let mut downloads = Downloads::default();
        let from = source(false).unwrap();
        downloads.note("a", &from, "started".into());
        downloads.note("a", &from, "complete".into());
        (0..KEPT_NOTES).for_each(|n| downloads.note(&n.to_string(), &from, "other".into()));
        assert_eq!((downloads.notes.len(), downloads.notes[0].guid.as_str()), (KEPT_NOTES, "0"));
    }
}
