use super::text::{js_len, js_slice};
use super::{BrowserApp, lock, now_ms};
use serde_json::{Value, json};
use std::collections::VecDeque;
use std::time::Duration;

const KEPT_ENTRIES: usize = 100;
const SNAPSHOT_ENTRIES: usize = 20;
const STATUS_ERRORS: usize = 5;
const ENTRY_TEXT: usize = 500;
const KEPT_TEXT: usize = ENTRY_TEXT + 500;
const ENTRY_URL: usize = 2_048;
const TELL_COUNT_AFTER: Duration = Duration::from_millis(300);

#[derive(Default)]
pub(super) struct PageLog {
    entries: VecDeque<Value>,
    added: usize,
    delivered: usize,
    told: usize,
}

impl PageLog {
    fn add(&mut self, entry: Value) {
        self.entries.push_back(entry);
        if self.entries.len() > KEPT_ENTRIES {
            self.entries.pop_front();
        }
        self.added += 1;
    }

    fn newest(&self, count: usize) -> impl Iterator<Item = &Value> {
        self.entries.iter().skip(self.entries.len().saturating_sub(count))
    }

    pub(super) fn for_snapshot(&self) -> (Vec<Value>, usize) {
        let new = self.newest(self.added - self.delivered).filter(|entry| entry["kind"] != "network" || entry["level"] != "info");
        (last(new.cloned().collect(), SNAPSHOT_ENTRIES), self.added)
    }

    pub(super) fn delivered(&mut self, cursor: usize) {
        self.delivered = self.delivered.max(cursor);
    }

    pub(super) fn status_errors(&mut self) -> Vec<Value> {
        let count = self.added - self.delivered.max(self.told);
        self.told = self.added;
        last(self.newest(count).filter(|entry| entry["level"] == "error").cloned().collect(), STATUS_ERRORS)
    }

    pub(super) fn errors(&self) -> usize {
        self.entries.iter().filter(|entry| entry["level"] == "error").count()
    }

    pub(super) fn clear(&mut self) {
        self.entries.clear();
    }

    fn take(&mut self) -> Vec<Value> {
        self.entries.drain(..).collect()
    }

    fn put_back(&mut self, entries: Vec<Value>) {
        for entry in entries.into_iter().rev().take(KEPT_ENTRIES.saturating_sub(self.entries.len())) {
            self.entries.push_front(entry);
        }
    }
}

fn last(mut entries: Vec<Value>, count: usize) -> Vec<Value> {
    entries.split_off(entries.len().saturating_sub(count))
}

pub(super) struct PageMessage {
    pub(super) kind: &'static str,
    pub(super) level: &'static str,
    pub(super) text: String,
    pub(super) url: Option<String>,
}

fn argument_text(argument: &Value) -> String {
    match &argument["value"] {
        Value::Null => {}
        Value::String(text) => return text.clone(),
        other => return other.to_string(),
    }
    let named = argument["description"].as_str().or(argument["unserializableValue"].as_str()).or(argument["type"].as_str());
    named.unwrap_or_default().to_string()
}

fn console_message(event: &Value) -> PageMessage {
    let level = match event["type"].as_str() {
        Some("error" | "assert") => "error",
        Some("warning") => "warning",
        Some("debug") => "debug",
        _ => "info",
    };
    let words: Vec<String> = event["args"].as_array().into_iter().flatten().map(argument_text).collect();
    let url = event["stackTrace"]["callFrames"][0]["url"].as_str().map(str::to_string);
    PageMessage { kind: "console", level, text: words.join(" "), url }
}

fn exception_message(event: &Value) -> PageMessage {
    let details = &event["exceptionDetails"];
    let mut text = details["text"].as_str().unwrap_or("Uncaught").to_string();
    let exception = argument_text(&details["exception"]);
    if let Some(line) = exception.lines().next().filter(|line| !text.contains(line)) {
        text = format!("{text} {line}");
    }
    let url = details["url"].as_str().or(details["stackTrace"]["callFrames"][0]["url"].as_str()).map(str::to_string);
    PageMessage { kind: "console", level: "error", text, url }
}

fn log_message(event: &Value) -> PageMessage {
    let entry = &event["entry"];
    let level = match entry["level"].as_str() {
        Some("error") => "error",
        Some("warning") => "warning",
        Some("verbose") => "debug",
        _ => "info",
    };
    let kind = if entry["source"] == "network" { "network" } else { "console" };
    PageMessage { kind, level, text: entry["text"].as_str().unwrap_or_default().to_string(), url: entry["url"].as_str().map(str::to_string) }
}

pub(super) fn page_message(method: &str, event: &Value) -> Option<PageMessage> {
    let message = match method {
        "Runtime.consoleAPICalled" => console_message(event),
        "Runtime.exceptionThrown" => exception_message(event),
        "Log.entryAdded" => log_message(event),
        _ => return None,
    };
    (!message.text.trim().is_empty() && !is_missing_site_icon(&message)).then_some(message)
}

fn is_missing_site_icon(message: &PageMessage) -> bool {
    let url = message.url.as_deref().and_then(|url| url::Url::parse(url).ok());
    message.kind == "network" && url.is_some_and(|url| url.path() == "/favicon.ico")
}

fn shown_text(text: &str) -> String {
    if js_len(text) > ENTRY_TEXT { format!("{}\u{2026}", js_slice(text, ENTRY_TEXT)) } else { text.to_string() }
}

fn plain_url(url: &str) -> Option<String> {
    let mut url = url::Url::parse(url).ok()?;
    let _ = url.set_username("");
    let _ = url.set_password(None);
    url.set_query(None);
    url.set_fragment(None);
    Some(js_slice(url.as_str(), ENTRY_URL))
}

impl BrowserApp {
    pub(super) fn page_said(&self, tab_id: &str, message: PageMessage) {
        let held = {
            let s = lock(&self.state);
            s.takeover.contains_key(tab_id) || s.user_control.contains_key(tab_id)
        };
        if !held {
            self.note_page(tab_id, message);
        }
    }

    pub(super) fn note_page(&self, tab_id: &str, message: PageMessage) {
        let text = self.shell.redact(&message.text);
        let text = if js_len(&text) > KEPT_TEXT { js_slice(&text, KEPT_TEXT) } else { text };
        let mut entry = json!({
            "kind": message.kind,
            "level": message.level,
            "message": text,
            "timestamp": super::agent_tabs::iso_time(now_ms()),
        });
        if let Some(url) = message.url.as_deref().and_then(plain_url) {
            entry["url"] = json!(url);
        }
        let tell = {
            let mut s = lock(&self.state);
            let Some(tab) = s.tab_mut(tab_id).filter(|tab| !tab.secret_running) else { return };
            tab.log.add(entry);
            message.level == "error" && !std::mem::replace(&mut tab.error_count_due, true)
        };
        if tell {
            let (me, tab_id) = (self.me.clone(), tab_id.to_string());
            self.rt.spawn(async move {
                tokio::time::sleep(TELL_COUNT_AFTER).await;
                let Some(app) = me.upgrade() else { return };
                if let Some(tab) = lock(&app.state).tab_mut(&tab_id) {
                    tab.error_count_due = false;
                }
                app.emit_changed();
            });
        }
    }

    pub(super) async fn mask_log(&self, tab_id: &str, host_id: &str) {
        let entries = lock(&self.state).tab_mut(tab_id).map(|tab| tab.log.take()).unwrap_or_default();
        let entries = self.mask_entries(host_id, entries, true).await;
        if let Some(tab) = lock(&self.state).tab_mut(tab_id) {
            tab.log.put_back(entries);
        }
    }

    pub(super) async fn scrub_entries(&self, host_id: &str, entries: Vec<Value>) -> Vec<Value> {
        let mut entries = self.mask_entries(host_id, entries, false).await;
        for entry in &mut entries {
            entry["message"] = json!(shown_text(entry["message"].as_str().unwrap_or_default()));
        }
        entries
    }

    async fn mask_entries(&self, host_id: &str, mut entries: Vec<Value>, known: bool) -> Vec<Value> {
        if entries.is_empty() {
            return entries;
        }
        let texts: Vec<Value> = entries.iter().flat_map(|entry| [entry["message"].clone(), entry["url"].clone()]).collect();
        let Ok(scrubbed) = self.host_call("scrubTexts", json!({ "tabId": host_id, "texts": texts, "known": known })).await else { return vec![] };
        for (index, entry) in entries.iter_mut().enumerate() {
            entry["message"] = scrubbed["texts"][index * 2].clone();
            if entry.get("url").is_some() {
                entry["url"] = scrubbed["texts"][index * 2 + 1].clone();
            }
        }
        entries
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(level: &str, message: &str) -> Value {
        json!({ "kind": "console", "level": level, "message": message })
    }

    #[test]
    fn a_snapshot_gets_only_the_new_entries_and_a_status_only_the_new_errors() {
        let mut log = PageLog::default();
        log.add(entry("info", "one"));
        log.add(entry("error", "two"));
        assert_eq!(log.status_errors(), vec![entry("error", "two")]);
        assert!(log.status_errors().is_empty());
        let (entries, cursor) = log.for_snapshot();
        assert_eq!(entries.len(), 2);
        log.delivered(cursor);
        assert!(log.for_snapshot().0.is_empty());
        log.add(entry("error", "three"));
        assert_eq!(log.for_snapshot().0, vec![entry("error", "three")]);
        assert_eq!(log.errors(), 2);
    }

    #[test]
    fn a_long_message_is_masked_before_it_is_cut() {
        let mut scrub = crate::scrub::CardValueScrub::new();
        scrub.note_page_values(&crate::scrub::PageSecrets { values: vec!["5555 5555 5555 4444".to_string()], filled: true, ..Default::default() });
        let text = format!("{} 5555 5555 5555 4444 end", "x".repeat(ENTRY_TEXT - 10));
        let shown = shown_text(&scrub.text(&text));
        assert!(!shown.contains("5555") && shown.contains("•••"), "{shown}");
        assert_eq!(js_len(&shown_text(&"x".repeat(ENTRY_TEXT + 1))), ENTRY_TEXT + 1);
    }

    #[test]
    fn the_log_and_its_parts_stay_small() {
        let mut log = PageLog::default();
        for index in 0..250 {
            log.add(entry("error", &index.to_string()));
        }
        assert_eq!(log.errors(), KEPT_ENTRIES);
        let (entries, _) = log.for_snapshot();
        assert_eq!((entries.len(), entries[19]["message"].as_str()), (SNAPSHOT_ENTRIES, Some("249")));
        assert_eq!(log.status_errors().len(), STATUS_ERRORS);
        log.clear();
        assert!(log.for_snapshot().0.is_empty());
    }

    #[test]
    fn entries_that_come_back_stay_before_the_newer_ones() {
        let mut log = PageLog::default();
        log.add(entry("error", "one"));
        log.add(entry("error", "two"));
        let taken = log.take();
        log.add(entry("error", "three"));
        log.put_back(taken);
        assert_eq!(log.for_snapshot().0, vec![entry("error", "one"), entry("error", "two"), entry("error", "three")]);
    }

    #[test]
    fn the_messages_of_the_page_have_a_level_and_a_plain_address() {
        let console = json!({
            "type": "error",
            "args": [{ "type": "string", "value": "Save failed" }, { "type": "number", "value": 3 }, { "type": "object", "description": "Error: no" }],
            "stackTrace": { "callFrames": [{ "url": "https://a.test/app.js?v=1" }] },
        });
        let message = page_message("Runtime.consoleAPICalled", &console).unwrap();
        assert_eq!((message.level, message.text.as_str()), ("error", "Save failed 3 Error: no"));
        assert_eq!(plain_url(message.url.as_deref().unwrap()).as_deref(), Some("https://a.test/app.js"));
        let thrown = json!({ "exceptionDetails": { "text": "Uncaught", "exception": { "type": "object", "description": "TypeError: x is not a function\n    at a.js:1" } } });
        assert_eq!(page_message("Runtime.exceptionThrown", &thrown).unwrap().text, "Uncaught TypeError: x is not a function");
        let failed = json!({ "entry": { "source": "network", "level": "error", "text": "Failed to load resource", "url": "https://a.test/x" } });
        assert_eq!(page_message("Log.entryAdded", &failed).unwrap().kind, "network");
        let icon = json!({ "entry": { "source": "network", "level": "error", "text": "Failed to load resource", "url": "https://a.test/favicon.ico" } });
        assert!(page_message("Log.entryAdded", &icon).is_none(), "the browser asks for the icon, not the page");
        assert!(page_message("Page.loadEventFired", &json!({})).is_none());
    }
}
