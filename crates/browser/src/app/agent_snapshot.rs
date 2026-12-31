use super::agent::{AgentToolCall, snapshot_text_result, text_result};
use super::text::{AppError, AppResult};
use super::{AppTab, BrowserApp, lock, now_ms, unknown_tab};
use crate::tab::is_transient_page_swap;
use serde_json::{Map, Value, json};
use std::time::{Duration, Instant};

const READ_MS: u64 = 10_000;
const READ_LIMIT: Duration = Duration::from_secs(12);
const STATUS_LIMIT: Duration = Duration::from_secs(10);
const CHECK_RESERVE_MS: u64 = 2_000;
const PAGE_MOVES: usize = 2;
const PAGE_MOVE_WAIT: Duration = Duration::from_millis(300);
const HELD_POLL: Duration = Duration::from_millis(200);
const CAPTURE_LIMIT: Duration = Duration::from_secs(10);
const IMAGE_CURRENT_MS: u64 = 15_000;
const IMAGE_DRAWN: &str = "The page is mostly drawn, not text.";
const IMAGE_IS_CURRENT: &str = "The last image is of this page, and no tool action ran since. Pass image: always if the page can have changed.";

pub(super) struct TakenImage {
    operation: u64,
    url: String,
    taken_at: u64,
}

pub(super) struct PageRead {
    pub(super) snapshot: Value,
    drawn: bool,
}

pub(super) fn closed_tab(tab_id: &str) -> Value {
    json!({ "tabId": tab_id, "closed": true })
}

fn image_is_current(tab: &AppTab, now: u64) -> bool {
    tab.image.as_ref().is_some_and(|image| {
        image.operation + 1 == tab.operations && now.saturating_sub(image.taken_at) < IMAGE_CURRENT_MS && !tab.loading && image.url == tab.current_url()
    })
}

fn image_note(snapshot: &Value, included: bool, reason: &str) -> Value {
    let viewport = &snapshot["viewport"];
    json!({ "included": included, "reason": reason, "width": viewport["width"], "height": viewport["height"] })
}

impl BrowserApp {
    async fn read_host_snapshot(&self, host_id: &str) -> AppResult<Value> {
        let mut moves = 0;
        loop {
            let read = self.host_call("snapshot", json!({ "tabId": host_id, "settle": true, "timeoutMs": READ_MS }));
            match self.in_time(host_id, READ_LIMIT, "Browser snapshot timed out.", read).await {
                Err(error) if moves < PAGE_MOVES && is_transient_page_swap(&error.message) => {
                    moves += 1;
                    tokio::time::sleep(PAGE_MOVE_WAIT).await;
                }
                read => return read,
            }
        }
    }

    async fn until_held(&self, tab_id: &str) {
        loop {
            {
                let s = lock(&self.state);
                if s.tab(tab_id).is_none() || s.user_control.contains_key(tab_id) || s.takeover.contains_key(tab_id) {
                    return;
                }
            }
            tokio::time::sleep(HELD_POLL).await;
        }
    }

    async fn check_of_page(&self, tab_id: &str, host_id: &str, left: Option<Duration>) -> Option<Value> {
        let mut params = {
            let s = lock(&self.state);
            let tab = s.tab(tab_id)?;
            json!({
                "tabId": host_id,
                "wait": true,
                "document": tab.documents,
                "reserveMs": CHECK_RESERVE_MS,
                "secret": tab.secret_running,
                "httpSignIn": tab.http_sign_in.is_some(),
            })
        };
        if let Some(left) = left {
            params["remainingMs"] = json!(left.as_millis() as u64);
        }
        tokio::select! {
            answer = self.host_call("challenge", params) => answer.ok().map(|mut answer| answer["challenge"].take()).filter(|check| !check.is_null()),
            () = self.until_held(tab_id) => None,
        }
    }

    pub(super) async fn read_page(&self, call: &AgentToolCall, tab_id: &str, host_id: &str, limit: Option<Duration>) -> AppResult<PageRead> {
        let started = Instant::now();
        let mut page = self.read_host_snapshot(host_id).await?;
        let check = self.check_of_page(tab_id, host_id, limit.map(|limit| limit.saturating_sub(started.elapsed()))).await;
        if check.as_ref().is_some_and(|check| check["waitedMs"].as_u64().unwrap_or(0) > 0) {
            page = self.read_host_snapshot(host_id).await?;
        }
        let (viewport, entries, cursor) = {
            let s = lock(&self.state);
            let tab = s.tab(tab_id).ok_or_else(|| unknown_tab(tab_id))?;
            let (entries, cursor) = tab.log.for_snapshot();
            (self.public_tab(&s, tab, false)["environment"]["viewport"].take(), entries, cursor)
        };
        let entries = self.scrub_entries(host_id, entries).await;
        let drawn = page["hasVisualSurface"] == json!(true) && page["elements"].as_array().is_none_or(Vec::is_empty);
        let mut out = Map::new();
        out.insert("tabId".into(), json!(tab_id));
        for key in ["revision", "title", "url", "loading"] {
            out.insert(key.into(), page[key].take());
        }
        out.insert("viewport".into(), viewport);
        for key in ["text", "elements", "truncated"] {
            out.insert(key.into(), page[key].take());
        }
        if !page["focus"].is_null() {
            out.insert("focus".into(), page["focus"].take());
        }
        if !entries.is_empty() {
            out.insert("diagnostics".into(), Value::Array(entries));
        }
        if let Some(check) = check {
            out.insert("challenge".into(), check);
        }
        let memories = self.site_memories(call, tab_id, out["url"].as_str().unwrap_or_default());
        if !memories.is_empty() {
            out.insert("siteMemories".into(), Value::Array(memories));
        }
        if let Some(tab) = lock(&self.state).tab_mut(tab_id) {
            tab.log.delivered(cursor);
        }
        Ok(PageRead { snapshot: Value::Object(out), drawn })
    }

    fn site_memories(&self, call: &AgentToolCall, tab_id: &str, url: &str) -> Vec<Value> {
        let Some(recall) = &call.site_memories else { return vec![] };
        let Some(host) = url::Url::parse(url).ok().and_then(|url| url.host_str().map(str::to_string)) else { return vec![] };
        let mark = (call.turn_id.clone(), host.clone());
        {
            let mut s = lock(&self.state);
            let Some(tab) = s.tab_mut(tab_id).filter(|tab| !tab.secret_running && tab.site_recall.as_ref() != Some(&mark)) else { return vec![] };
            tab.site_recall = Some(mark);
        }
        recall(&host)
    }

    pub(super) async fn agent_snapshot(&self, call: &AgentToolCall, tab_id: &str, limit: Option<Duration>) -> AppResult<Value> {
        let read = self.enqueue_tool(tab_id, |host_id| async move { self.read_page(call, tab_id, &host_id, limit).await });
        self.unless_dialog(call, tab_id, read).await.map(|read| read.snapshot)
    }

    pub(super) async fn agent_snapshot_tool(&self, call: &AgentToolCall, tab_id: &str) -> AppResult<Value> {
        let mode = call.args.get("image").and_then(Value::as_str).unwrap_or("auto");
        let work = self.enqueue_tool(tab_id, |host_id| async move {
            if mode == "always" {
                self.require_no_shown_secret(tab_id, "A snapshot image")?;
            }
            let PageRead { mut snapshot, drawn } = self.read_page(call, tab_id, &host_id, None).await?;
            let recommended = mode == "auto" && drawn && self.require_no_shown_secret(tab_id, "A snapshot image").is_ok();
            let current = lock(&self.state).tab(tab_id).is_some_and(|tab| image_is_current(tab, now_ms()));
            if mode != "always" && (!recommended || current) {
                if current && let Some(tab) = lock(&self.state).tab_mut(tab_id) {
                    let operation = tab.operations;
                    tab.image.iter_mut().for_each(|image| image.operation = operation);
                }
                if recommended {
                    snapshot["image"] = image_note(&snapshot, false, IMAGE_IS_CURRENT);
                }
                return Ok((snapshot, None));
            }
            let image = self.capture_image(tab_id, &host_id, None).await?;
            snapshot["image"] = image_note(&snapshot, true, if mode == "always" { "requested" } else { IMAGE_DRAWN });
            Ok((snapshot, Some(image)))
        });
        let (snapshot, image) = self.unless_dialog(call, tab_id, work).await?;
        let mut result = snapshot_text_result(&snapshot);
        if let (Some(image), Some(items)) = (image, result["contentItems"].as_array_mut()) {
            items.push(json!({ "type": "inputImage", "imageUrl": image }));
        }
        Ok(result)
    }

    async fn capture_image(&self, tab_id: &str, host_id: &str, target: Option<Value>) -> AppResult<String> {
        let whole = target.is_none();
        let mut params = json!({ "tabId": host_id, "format": "png", "fit": true, "cover": true });
        if let Some(target) = target {
            params["target"] = target;
        }
        let shot = self.in_time(host_id, CAPTURE_LIMIT, "Browser screenshot timed out.", self.host_call("screenshot", params)).await?;
        let data = shot["data"].as_str().filter(|data| !data.is_empty()).ok_or_else(|| AppError::new("Browser screenshot is empty: the page drew no image."))?;
        if whole && let Some(tab) = lock(&self.state).tab_mut(tab_id) {
            tab.image = Some(TakenImage { operation: tab.operations, url: tab.current_url(), taken_at: now_ms() });
        }
        Ok(format!("data:image/png;base64,{data}"))
    }

    pub(super) async fn agent_screenshot(&self, call: &AgentToolCall, tab_id: &str, target: Option<Value>) -> AppResult<String> {
        let work = self.enqueue_tool(tab_id, |host_id| async move {
            self.require_no_shown_secret(tab_id, "Browser screenshot")?;
            self.capture_image(tab_id, &host_id, target).await
        });
        self.unless_dialog(call, tab_id, work).await
    }

    pub(super) async fn page_status(&self, host_id: &str) -> AppResult<Value> {
        let read = self.host_call("pageStatus", json!({ "tabId": host_id }));
        self.in_time(host_id, STATUS_LIMIT, "Browser page status timed out.", read).await
    }

    pub(super) async fn agent_status(&self, tab_id: &str) -> AppResult<Value> {
        self.enqueue_tool(tab_id, |host_id| async move {
            let page = self.page_status(&host_id).await?;
            let mut status = json!({ "tabId": tab_id, "title": page["title"], "url": page["url"], "revision": page["revision"] });
            let errors = lock(&self.state).tab_mut(tab_id).map(|tab| tab.log.status_errors()).unwrap_or_default();
            let errors = self.scrub_entries(&host_id, errors).await;
            if !errors.is_empty() {
                status["errors"] = Value::Array(errors);
            }
            Ok(status)
        })
        .await
    }

    pub(super) async fn agent_page_result(&self, call: &AgentToolCall, tab_id: &str, snapshot: bool) -> AppResult<Value> {
        if snapshot {
            let limit = Some(Duration::from_millis(READ_MS));
            return Ok(snapshot_text_result(&self.agent_snapshot(call, tab_id, limit).await?));
        }
        self.unless_dialog(call, tab_id, self.agent_status(tab_id)).await.map(|status| text_result(&status))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_image_is_current_until_the_next_action_the_next_page_or_15_seconds() {
        let mut tab = AppTab::new("tab".into(), "https://a.test/".into(), None, None);
        assert!(!image_is_current(&tab, 1_000));
        tab.operations = 4;
        tab.image = Some(TakenImage { operation: 3, url: "https://a.test/".into(), taken_at: 1_000 });
        assert!(image_is_current(&tab, 2_000));
        assert!(!image_is_current(&tab, 16_000));
        tab.loading = true;
        assert!(!image_is_current(&tab, 2_000));
        tab.loading = false;
        tab.requested_url = "https://a.test/two".into();
        assert!(!image_is_current(&tab, 2_000));
        tab.requested_url = "https://a.test/".into();
        tab.operations = 5;
        assert!(!image_is_current(&tab, 2_000));
    }
}
