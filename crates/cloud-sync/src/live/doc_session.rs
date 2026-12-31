use super::file::is_live_doc;
use super::scope::{TaskScope, within};
use super::text::decode_live_text;
use super::types::{DocPage, HIDDEN_POLL, LiveDav, Session, Status, StatusListener};
use super::unsaved::{Rest, Unsaved};
use crate::dav::{Failure, LiveFile, MAX_FILE_BYTES, Reason, phase_of_failure};
use async_trait::async_trait;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;
use tokio::sync::watch;

const FLUSH_SERIALIZE: Duration = Duration::from_millis(1500);
const FLUSH_WAIT: Duration = Duration::from_millis(5000);
const PAGE_ANSWER: Duration = Duration::from_millis(10_000);
const SAVE_ROUNDS: usize = 6;
const MISSING_TICKS: u64 = 10;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Content {
    Known,
    Unknown,
    Damaged,
}

enum Pulled {
    Merged,
    Refused,
    Failed(Failure),
}

fn is_known(text: &str) -> bool {
    text.is_empty() || is_live_doc(text)
}

struct State {
    etag: String,
    can_edit: bool,
    could_edit: bool,
    content: Content,
    refused_etag: Option<String>,
    loaded: bool,
    saving: bool,
    dirty: bool,
    missing: u64,
    last_saved: Option<String>,
    latest: Option<String>,
    gone: bool,
    shown: Option<Status>,
}

impl State {
    fn writable(&self) -> bool {
        self.can_edit && self.content == Content::Known
    }
}

struct Inner {
    dav: Arc<dyn LiveDav>,
    page: Arc<dyn DocPage>,
    path: String,
    title: String,
    file: LiveFile,
    on_status: StatusListener,
    poll: Duration,
    scope: TaskScope,
    saving: watch::Sender<bool>,
    restore: Vec<String>,
    restored: AtomicBool,
    state: Mutex<State>,
}

pub struct DocSessionOptions {
    pub dav: Arc<dyn LiveDav>,
    pub page: Arc<dyn DocPage>,
    pub path: String,
    pub title: String,
    pub file: LiveFile,
    pub can_edit: bool,
    pub on_status: StatusListener,
    pub poll: Option<Duration>,
    pub restore: Vec<String>,
}

#[derive(Clone)]
pub struct DocSession(Arc<Inner>);

struct Reset<F: FnMut()>(F);

impl<F: FnMut()> Drop for Reset<F> {
    fn drop(&mut self) {
        (self.0)();
    }
}

impl DocSession {
    pub fn new(options: DocSessionOptions) -> Self {
        let state = State {
            etag: options.file.etag.clone(),
            can_edit: options.can_edit,
            could_edit: options.can_edit,
            content: Content::Known,
            refused_etag: None,
            loaded: false,
            saving: false,
            dirty: false,
            missing: 0,
            last_saved: None,
            latest: None,
            gone: false,
            shown: None,
        };
        Self(Arc::new(Inner {
            dav: options.dav,
            page: options.page,
            path: options.path,
            title: options.title,
            file: options.file,
            on_status: options.on_status,
            poll: options.poll.unwrap_or(Duration::from_millis(1000)),
            scope: TaskScope::new(),
            saving: watch::channel(false).0,
            restore: options.restore,
            restored: AtomicBool::new(false),
            state: Mutex::new(state),
        }))
    }

    pub fn page_saved(&self, text: String) {
        {
            let mut state = self.0.lock();
            if state.gone || !state.could_edit {
                return;
            }
            state.latest = Some(text);
            if !state.can_edit {
                return;
            }
            state.dirty = true;
        }
        let inner = Arc::clone(&self.0);
        self.0.scope.spawn(async move {
            let dirty = inner.lock().dirty;
            if dirty {
                inner.save().await;
            }
        });
    }
}

#[async_trait]
impl Session for DocSession {
    async fn start(&self) {
        let inner = &self.0;
        let editable = {
            let mut state = inner.lock();
            inner.status(&mut state, "loading");
            state.can_edit
        };
        let text = decode_live_text(&inner.file.bytes);
        let editable = if is_known(&text) {
            editable
        } else {
            let mut state = inner.lock();
            state.content = Content::Unknown;
            state.can_edit = false;
            state.could_edit = false;
            false
        };
        let opened = inner.page.load(&text, editable, &inner.title).await;
        {
            let mut state = inner.lock();
            if state.gone {
                return;
            }
            if opened.is_err() {
                inner.status(&mut state, "failed");
                return;
            }
        }
        let last_saved = inner.serialize(PAGE_ANSWER).await.unwrap_or(None);
        let restored = editable && inner.merge_restored().await;
        {
            let mut state = inner.lock();
            state.last_saved = last_saved;
            state.dirty |= restored;
            if state.gone {
                return;
            }
            state.loaded = true;
            inner.idle_status(&mut state);
        }
        let poller = Arc::clone(inner);
        inner.scope.spawn(async move {
            loop {
                poller.check().await;
                poller.until_next_check().await;
            }
        });
    }

    async fn flush(&self) {
        let inner = &self.0;
        {
            let state = inner.lock();
            if !state.loaded || !state.writable() || state.gone {
                return;
            }
        }
        let text = inner.serialize(FLUSH_SERIALIZE).await.unwrap_or(None);
        {
            let mut state = inner.lock();
            if let Some(text) = text
                && state.last_saved.as_deref() != Some(text.as_str())
            {
                state.dirty = true;
            }
        }
        inner.when_idle().await;
        if !inner.lock().dirty {
            return;
        }
        inner.save().await;
        inner.when_idle().await;
    }

    async fn rest(&self) -> Rest {
        let inner = &self.0;
        {
            let state = inner.lock();
            if !state.loaded || !state.could_edit || state.gone {
                return Rest::Unknown;
            }
        }
        let text = inner.serialize(FLUSH_SERIALIZE).await.unwrap_or(None);
        let state = inner.lock();
        let changed = state.dirty || state.saving;
        match text {
            Some(text) if changed || state.last_saved.as_deref() != Some(text.as_str()) => Rest::Unsaved(Unsaved::Doc(text)),
            Some(_) => Rest::Saved,
            None => match state.latest.clone().filter(|latest| changed || state.last_saved.as_ref() != Some(latest)) {
                Some(text) => Rest::Unsaved(Unsaved::Doc(text)),
                None => Rest::Unknown,
            },
        }
    }

    fn restored(&self) -> bool {
        self.0.restored.load(Ordering::SeqCst)
    }

    async fn dispose(&self) {
        self.0.lock().gone = true;
        self.0.scope.close().await;
    }
}

impl Inner {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn status(&self, state: &mut State, phase: &'static str) {
        let next = Status { phase, can_edit: state.writable() };
        if state.gone || state.shown == Some(next) {
            return;
        }
        state.shown = Some(next);
        (self.on_status)(next);
    }

    fn idle_status(&self, state: &mut State) {
        match state.content {
            Content::Unknown => self.status(state, "unknown-format"),
            Content::Damaged => self.status(state, "unreadable"),
            Content::Known => {
                let phase = if state.can_edit { "live" } else { "read-only" };
                self.status(state, phase);
            }
        }
    }

    fn failure_status(&self, state: &mut State, reason: Reason) {
        let unsaved = state.dirty && state.writable();
        self.status(state, phase_of_failure(reason, unsaved));
    }

    async fn merge_restored(&self) -> bool {
        if self.restore.is_empty() {
            return false;
        }
        for text in &self.restore {
            if self.page.remote(text).await.is_err() {
                return false;
            }
        }
        self.restored.store(true, Ordering::SeqCst);
        true
    }

    async fn serialize(&self, wait: Duration) -> Result<Option<String>, Failure> {
        within(wait, self.page.serialize()).await.unwrap_or(Ok(None))
    }

    fn note_pull_failure(&self, error: &Failure) {
        let mut state = self.lock();
        if error.reason == Reason::NotFound {
            state.missing = state.missing.max(1);
        }
        self.failure_status(&mut state, error.reason);
    }

    async fn until_next_check(&self) {
        let checked = tokio::time::Instant::now();
        loop {
            tokio::time::sleep(self.poll).await;
            let dirty = self.lock().dirty;
            if checked.elapsed() >= HIDDEN_POLL || dirty || !self.page.hidden().await {
                return;
            }
        }
    }

    async fn check(self: &Arc<Self>) {
        {
            let mut state = self.lock();
            if state.saving || state.gone {
                return;
            }
            if state.missing > 0 {
                state.missing += 1;
                if state.missing % MISSING_TICKS != 1 {
                    return;
                }
            }
        }
        let head = self.dav.head(&self.path).await;
        let pull = {
            let mut state = self.lock();
            if state.gone {
                return;
            }
            let head = match head {
                Err(error) => {
                    drop(state);
                    return self.note_pull_failure(&error);
                }
                Ok(head) => head,
            };
            state.missing = 0;
            if state.refused_etag.as_deref() == Some(head.etag.as_str()) {
                return self.idle_status(&mut state);
            }
            if head.etag != state.etag {
                true
            } else {
                if state.refused_etag.is_some() {
                    state.refused_etag = None;
                    state.content = Content::Known;
                }
                false
            }
        };
        if pull {
            match self.pull().await {
                Pulled::Failed(error) => return self.note_pull_failure(&error),
                Pulled::Refused => return self.idle_status(&mut self.lock()),
                Pulled::Merged => {}
            }
        }
        let dirty = self.lock().dirty;
        if dirty {
            self.save().await;
        } else {
            let mut state = self.lock();
            if !state.saving {
                self.idle_status(&mut state);
            }
        }
    }

    async fn pull(&self) -> Pulled {
        let file = match self.dav.get(&self.path, MAX_FILE_BYTES).await {
            Ok(file) => file,
            Err(error) => return Pulled::Failed(error),
        };
        let text = decode_live_text(&file.bytes);
        if !is_known(&text) {
            return self.refuse(Content::Unknown, file.etag);
        }
        if !text.is_empty() && self.page.remote(&text).await.is_err() {
            return self.refuse(Content::Damaged, file.etag);
        }
        let mut state = self.lock();
        state.etag = file.etag;
        state.missing = 0;
        state.refused_etag = None;
        state.content = Content::Known;
        Pulled::Merged
    }

    fn refuse(&self, content: Content, etag: String) -> Pulled {
        let mut state = self.lock();
        state.content = content;
        state.refused_etag = Some(etag);
        Pulled::Refused
    }

    async fn save(self: &Arc<Self>) {
        {
            let mut state = self.lock();
            if !state.loaded || !state.writable() || state.saving || state.gone {
                return;
            }
            state.saving = true;
        }
        self.saving.send_replace(true);
        let inner = Arc::clone(self);
        let _reset = Reset(move || {
            inner.lock().saving = false;
            inner.saving.send_replace(false);
        });
        self.save_rounds().await;
    }

    async fn save_rounds(&self) {
        for _ in 0..SAVE_ROUNDS {
            {
                let mut state = self.lock();
                if state.gone {
                    return;
                }
                state.dirty = false;
                self.status(&mut state, "saving");
            }
            let saved = self.save_once().await;
            let error = match saved {
                Ok(()) => {
                    let mut state = self.lock();
                    if state.dirty {
                        continue;
                    }
                    self.status(&mut state, "saved");
                    return;
                }
                Err(error) => error,
            };
            {
                let mut state = self.lock();
                state.dirty = true;
                if error.reason != Reason::Precondition {
                    if error.reason == Reason::Forbidden {
                        state.can_edit = false;
                    }
                    if error.reason == Reason::NotFound {
                        state.missing = state.missing.max(1);
                    }
                    self.failure_status(&mut state, error.reason);
                    return;
                }
            }
            match self.pull().await {
                Pulled::Failed(error) => return self.note_pull_failure(&error),
                Pulled::Refused => return self.idle_status(&mut self.lock()),
                Pulled::Merged => {}
            }
        }
    }

    async fn save_once(&self) -> Result<(), Failure> {
        let etag = self.lock().etag.clone();
        let text = self.serialize(PAGE_ANSWER).await?;
        let Some(text) = text else {
            self.lock().dirty = true;
            return Ok(());
        };
        let saved = self.dav.put(&self.path, &text, (!etag.is_empty()).then_some(etag.as_str())).await?;
        let mut state = self.lock();
        state.etag = saved;
        state.missing = 0;
        state.last_saved = Some(text);
        Ok(())
    }

    async fn when_idle(&self) {
        within(FLUSH_WAIT, async {
            loop {
                if !self.lock().saving {
                    return;
                }
                let mut saving = self.saving.subscribe();
                let _ = saving.wait_for(|saving| !*saving).await;
            }
        })
        .await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dav::{Head, List};
    use std::sync::atomic::AtomicUsize;

    #[derive(Default)]
    struct Cloud {
        checks: AtomicUsize,
        saves: AtomicUsize,
        refuses: AtomicBool,
    }

    #[async_trait]
    impl LiveDav for Cloud {
        async fn search(&self) -> Result<List, Failure> {
            unimplemented!()
        }

        async fn get(&self, _path: &str, _max_bytes: usize) -> Result<LiveFile, Failure> {
            unimplemented!()
        }

        async fn head(&self, _path: &str) -> Result<Head, Failure> {
            self.checks.fetch_add(1, Ordering::SeqCst);
            Ok(Head { etag: "1".into(), can_edit: true, file_id: String::new() })
        }

        async fn put(&self, _path: &str, _text: &str, _if_match: Option<&str>) -> Result<String, Failure> {
            if self.refuses.load(Ordering::SeqCst) {
                return Err(Failure { reason: Reason::Unreachable, message: "offline".into() });
            }
            self.saves.fetch_add(1, Ordering::SeqCst);
            Ok("1".into())
        }
    }

    #[derive(Default)]
    struct Page {
        hidden: AtomicBool,
    }

    #[async_trait]
    impl DocPage for Page {
        async fn load(&self, _text: &str, _editable: bool, _title: &str) -> Result<(), Failure> {
            Ok(())
        }

        async fn remote(&self, _text: &str) -> Result<(), Failure> {
            Ok(())
        }

        async fn serialize(&self) -> Result<Option<String>, Failure> {
            Ok(Some("text".into()))
        }

        async fn hidden(&self) -> bool {
            self.hidden.load(Ordering::SeqCst)
        }
    }

    async fn checks_in(cloud: &Cloud, time: Duration) -> usize {
        let before = cloud.checks.load(Ordering::SeqCst);
        tokio::time::sleep(time).await;
        cloud.checks.load(Ordering::SeqCst) - before
    }

    #[tokio::test(start_paused = true)]
    async fn a_hidden_document_asks_the_cloud_less_often_and_at_once_when_it_is_shown() {
        let (cloud, page) = (Arc::new(Cloud::default()), Arc::new(Page::default()));
        let session = DocSession::new(DocSessionOptions {
            dav: Arc::clone(&cloud) as Arc<dyn LiveDav>,
            page: Arc::clone(&page) as Arc<dyn DocPage>,
            path: "a.html".into(),
            title: "a".into(),
            file: LiveFile { etag: "1".into(), bytes: Vec::new() },
            can_edit: true,
            on_status: Arc::new(|_| {}),
            poll: None,
            restore: Vec::new(),
        });
        session.start().await;
        assert!(checks_in(&cloud, Duration::from_secs(60)).await >= 59);
        page.hidden.store(true, Ordering::SeqCst);
        assert!(checks_in(&cloud, Duration::from_secs(60)).await <= 4);
        session.page_saved("text".into());
        tokio::time::sleep(Duration::from_millis(1)).await;
        assert_eq!(cloud.saves.load(Ordering::SeqCst), 1, "a save does not wait");
        cloud.refuses.store(true, Ordering::SeqCst);
        session.page_saved("text".into());
        tokio::time::sleep(Duration::from_millis(3_100)).await;
        assert_eq!(cloud.saves.load(Ordering::SeqCst), 1);
        cloud.refuses.store(false, Ordering::SeqCst);
        tokio::time::sleep(Duration::from_millis(1_100)).await;
        assert_eq!(cloud.saves.load(Ordering::SeqCst), 2, "an edit that could not be sent does not wait for the slow check");
        assert!(checks_in(&cloud, Duration::from_secs(60)).await <= 4);
        page.hidden.store(false, Ordering::SeqCst);
        assert!(checks_in(&cloud, Duration::from_millis(1_100)).await >= 1);
        session.dispose().await;
    }
}
