use super::file::{
    LIVE_STORAGE_MAX_BYTES, Storage, encode_live_app, live_storage_size, merge_live_storage, parse_live_app,
    same_live_storage, Contents,
};
use super::scope::{TaskScope, within};
use super::text::decode_live_text;
use super::types::{AppPage, HIDDEN_POLL, LiveDav, Session, Status, StatusListener, TryLive};
use super::unsaved::{Rest, Unsaved, merge_kept};
use crate::dav::{Failure, LiveFile, MAX_FILE_BYTES, Reason, phase_of_failure};
use crate::js;
use async_trait::async_trait;
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;
use tokio::sync::watch;

const FLUSH_DUMP: Duration = Duration::from_millis(1500);
const FLUSH_WAIT: Duration = Duration::from_millis(5000);
const PAGE_ANSWER: Duration = Duration::from_millis(5000);
const SYNC_ROUNDS: usize = 5;
const MISSING_TICKS: u64 = 10;
const CRASH_WINDOW_MS: i64 = 60_000;
const MAX_CRASHES: usize = 3;
const MAX_UI_STATE_BYTES: usize = 2_000_000;

fn is_ui_state(value: &str) -> bool {
    if value.len() >= MAX_UI_STATE_BYTES {
        return false;
    }
    js::trim_start(value).starts_with('{') && serde_json::from_str::<serde_json::Value>(value).is_ok_and(|value| !value.is_null())
}

#[derive(Clone)]
struct Unconfirmed {
    sent: Storage,
    base: Storage,
}

fn with_save(base: &Storage, save: &Unconfirmed) -> Storage {
    merge_live_storage(&save.base, &save.sent, base)
}

fn with_landed_save(base: &Storage, save: &Unconfirmed, remote: &Storage) -> Storage {
    let remote_without_save = merge_live_storage(&with_save(base, save), remote, base);
    merge_live_storage(&remote_without_save, base, remote)
}

enum Captured {
    Data(Storage),
    None,
    Late,
}

struct Load {
    html: String,
    storage: Storage,
    restore: Option<String>,
}

struct State {
    html: String,
    etag: String,
    server: Storage,
    base: Storage,
    page: Storage,
    unconfirmed: Vec<Unconfirmed>,
    can_edit: bool,
    could_edit: bool,
    document: String,
    refused: Option<Storage>,
    left: Option<(Storage, Storage)>,
    busy: bool,
    syncs: u64,
    page_gen: u64,
    documents: u64,
    reloading: bool,
    reload_pending: bool,
    code_changed: bool,
    unreadable: bool,
    page_stale: bool,
    block_missing: bool,
    oversize: bool,
    missing: u64,
    crashes: Vec<i64>,
    crashed_out: bool,
    gone: bool,
    shown: Option<Status>,
}

impl State {
    fn unsaved(&self) -> bool {
        self.block_missing || !same_live_storage(&self.page, &self.server)
    }

    fn accept(&mut self, storage: Storage) -> bool {
        self.oversize = live_storage_size(&storage) > LIVE_STORAGE_MAX_BYTES;
        if self.oversize {
            self.refused = Some(storage).filter(|storage| !(storage.len() == 1 && storage.contains_key("")));
            return false;
        }
        self.refused = None;
        self.page = storage;
        true
    }

    fn leave_edit(&mut self) {
        let may_have_edited = self.can_edit || self.could_edit;
        if may_have_edited && !same_live_storage(&merge_live_storage(&self.base, &self.page, &self.server), &self.server) {
            self.left = Some((self.base.clone(), self.page.clone()));
        }
    }

    fn edit(&self) -> Option<(Storage, Storage)> {
        if let Some(refused) = &self.refused {
            return Some((self.base.clone(), refused.clone()));
        }
        if !same_live_storage(&self.page, &self.server) {
            return Some((self.base.clone(), self.page.clone()));
        }
        self.left.clone()
    }
}

struct Inner {
    dav: Arc<dyn LiveDav>,
    page: Arc<dyn AppPage>,
    path: String,
    on_status: StatusListener,
    poll: Duration,
    scope: TaskScope,
    busy: watch::Sender<bool>,
    restored: bool,
    lost: Vec<bool>,
    state: Mutex<State>,
}

pub struct AppSessionOptions {
    pub dav: Arc<dyn LiveDav>,
    pub page: Arc<dyn AppPage>,
    pub path: String,
    pub file: LiveFile,
    pub on_status: StatusListener,
    pub poll: Option<Duration>,
    pub restore: Vec<(Storage, Storage)>,
}

#[derive(Clone)]
pub struct AppSession(Arc<Inner>);

type Step = Pin<Box<dyn Future<Output = ()> + Send>>;

struct Reset<F: FnMut()>(F);

impl<F: FnMut()> Drop for Reset<F> {
    fn drop(&mut self) {
        (self.0)();
    }
}

impl AppSession {
    pub fn new(options: AppSessionOptions) -> Self {
        let text = decode_live_text(&options.file.bytes);
        let contents = parse_live_app(&text);
        let (server, unreadable, html) = match contents {
            Contents::App { html, storage } => (storage, false, html),
            Contents::Unreadable { html } => (Storage::new(), true, html),
            Contents::Page => (Storage::new(), false, text),
        };
        let restored = !options.restore.is_empty() && !unreadable;
        let (page, lost) = if restored { merge_kept(&server, &options.restore) } else { (server.clone(), Vec::new()) };
        let state = State {
            html,
            etag: options.file.etag,
            base: server.clone(),
            page,
            server,
            unconfirmed: Vec::new(),
            can_edit: true,
            could_edit: false,
            document: String::new(),
            refused: None,
            left: None,
            busy: false,
            syncs: 0,
            page_gen: 0,
            documents: 0,
            reloading: false,
            reload_pending: false,
            code_changed: false,
            unreadable,
            page_stale: false,
            block_missing: false,
            oversize: false,
            missing: 0,
            crashes: Vec::new(),
            crashed_out: false,
            gone: false,
            shown: None,
        };
        Self(Arc::new(Inner {
            dav: options.dav,
            page: options.page,
            path: options.path,
            on_status: options.on_status,
            poll: options.poll.unwrap_or(Duration::from_millis(1000)),
            scope: TaskScope::new(),
            busy: watch::channel(false).0,
            restored,
            lost,
            state: Mutex::new(state),
        }))
    }

    pub async fn reload(&self) {
        self.flush().await;
        let load = {
            let mut state = self.0.lock();
            if state.gone {
                return;
            }
            if state.page_stale {
                state.leave_edit();
            }
            let load = if state.page_stale || (!state.busy && same_live_storage(&state.page, &state.server)) {
                let server = state.server.clone();
                Inner::load(&mut state, server, None, false)
            } else {
                let page = state.page.clone();
                Inner::load(&mut state, page, None, true)
            };
            self.0.idle_status(&mut state, "live");
            load
        };
        self.0.show(load);
    }

    pub fn storage_changed(&self, storage: Storage) {
        let sync = {
            let mut state = self.0.lock();
            if state.gone || state.page_stale {
                return;
            }
            if !state.accept(storage) {
                self.0.status(&mut state, "too-large");
                return;
            }
            state.can_edit && !state.unreadable && state.unsaved()
        };
        if sync {
            let inner = Arc::clone(&self.0);
            self.0.run(Box::pin(async move { inner.sync(false).await }));
        }
    }

    pub fn page_idle(&self) {
        let inner = Arc::clone(&self.0);
        self.0.run(Box::pin(async move { inner.reload_if_idle().await }));
    }

    pub fn page_reload_requested(&self) {
        let inner = Arc::clone(&self.0);
        self.0.run(Box::pin(async move {
            inner.capture(PAGE_ANSWER).await;
            let load = {
                let mut state = inner.lock();
                if state.gone {
                    return;
                }
                let page = state.page.clone();
                Inner::load(&mut state, page, None, true)
            };
            inner.show(load);
        }));
    }

    pub fn page_crashed(&self) {
        let load = {
            let mut state = self.0.lock();
            if state.gone {
                return;
            }
            let now = js::now_ms();
            state.crashes.retain(|at| now - at < CRASH_WINDOW_MS);
            state.crashes.push(now);
            if state.crashes.len() > MAX_CRASHES {
                state.crashed_out = true;
                self.0.status(&mut state, "crashed");
                return;
            }
            let page = state.page.clone();
            Inner::load(&mut state, page, None, true)
        };
        self.0.show(load);
    }
}

#[async_trait]
impl Session for AppSession {
    async fn start(&self) {
        let load = {
            let mut state = self.0.lock();
            let page = state.page.clone();
            Inner::load(&mut state, page, None, self.0.restored)
        };
        self.0.show(load);
        {
            let mut state = self.0.lock();
            self.0.status(&mut state, "loading");
        }
        let inner = Arc::clone(&self.0);
        self.0.scope.spawn(async move {
            loop {
                inner.tick().await;
                inner.until_next_check().await;
            }
        });
    }

    async fn flush(&self) {
        let inner = &self.0;
        {
            let state = inner.lock();
            if state.gone || state.unreadable {
                return;
            }
        }
        inner.capture(FLUSH_DUMP).await;
        inner.when_idle().await;
        {
            let state = inner.lock();
            if state.gone || !state.can_edit || state.unreadable || state.busy || !state.unsaved() {
                return;
            }
        }
        inner.sync(false).await;
        inner.when_idle().await;
    }

    async fn rest(&self) -> Rest {
        let state = self.0.lock();
        if state.gone || !(state.can_edit || state.could_edit) {
            return Rest::Unknown;
        }
        if let Some((base, page)) = state.edit() {
            return Rest::Unsaved(Unsaved::App { base, page });
        }
        let unsure = state.unreadable || state.page_stale || state.oversize || state.block_missing || !state.can_edit;
        if unsure { Rest::Unknown } else { Rest::Saved }
    }

    fn lost(&self) -> Vec<bool> {
        self.0.lost.clone()
    }

    fn document(&self) -> String {
        self.0.lock().document.clone()
    }

    fn restored(&self) -> bool {
        self.0.restored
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
        let next = Status {
            phase: if state.crashed_out { "crashed" } else { phase },
            can_edit: state.can_edit && !state.unreadable,
        };
        if state.gone || state.shown == Some(next) {
            return;
        }
        state.shown = Some(next);
        (self.on_status)(next);
    }

    fn idle_status(&self, state: &mut State, ok: &'static str) {
        if state.unreadable {
            self.status(state, "unreadable");
        } else if !state.can_edit {
            self.status(state, "read-only");
        } else {
            let phase = if state.oversize { "too-large" } else { ok };
            self.status(state, phase);
        }
    }

    fn failure_status(&self, state: &mut State, reason: Reason) {
        let unsaved = state.can_edit && !state.unreadable && state.unsaved();
        self.status(state, phase_of_failure(reason, unsaved));
    }

    fn load(state: &mut State, data: Storage, restore: Option<String>, keep_base: bool) -> Load {
        if !keep_base {
            state.base = data.clone();
            state.page_gen += 1;
        }
        state.documents += 1;
        state.page = data.clone();
        state.oversize = false;
        state.refused = None;
        state.page_stale = state.unreadable;
        state.code_changed = false;
        state.reload_pending = keep_base
            && !state.unreadable
            && !same_live_storage(&merge_live_storage(&state.base, &data, &state.server), &data);
        Load { html: state.html.clone(), storage: data, restore }
    }

    fn show(&self, load: Load) {
        self.page.load(&load.html, &load.storage, load.restore.as_deref());
    }

    fn run(self: &Arc<Self>, step: Step) {
        if self.lock().gone {
            return;
        }
        self.scope.spawn(step);
    }

    async fn capture(self: &Arc<Self>, wait: Duration) -> Captured {
        {
            let state = self.lock();
            if state.page_stale || state.gone {
                return Captured::None;
            }
        }
        let inner = Arc::clone(self);
        let Some(handle) = self.scope.spawn_value(async move { inner.take_page().await }) else {
            return Captured::None;
        };
        match within(wait, handle).await {
            None => Captured::Late,
            Some(Ok(Some(captured))) => captured,
            Some(_) => Captured::None,
        }
    }

    async fn take_page(&self) -> Captured {
        loop {
            let document = self.lock().documents;
            let storage = self.page.dump().await;
            let mut state = self.lock();
            if state.page_stale {
                return Captured::None;
            }
            if document != state.documents {
                continue;
            }
            let Some(storage) = storage else { return Captured::None };
            if !state.accept(storage.clone()) {
                return Captured::None;
            }
            return Captured::Data(storage);
        }
    }

    async fn reload_if_idle(self: &Arc<Self>) {
        {
            let mut state = self.lock();
            if !state.reload_pending || state.gone || state.reloading || state.busy || state.unreadable {
                return;
            }
            state.reloading = true;
        }
        let _reset = Reset(|| self.lock().reloading = false);
        self.bring_update().await;
    }

    async fn bring_update(self: &Arc<Self>) {
        let (round, document) = {
            let state = self.lock();
            (state.syncs, state.documents)
        };
        let moved = |state: &State| {
            state.busy || state.syncs != round || state.gone || state.unreadable || state.documents != document
        };
        let editing = within(PAGE_ANSWER, self.page.editing()).await;
        {
            let mut state = self.lock();
            if state.documents != document || state.gone {
                return;
            }
            if editing.unwrap_or(true) {
                self.status(&mut state, "update-waiting");
                return;
            }
        }
        let fresh = self.capture(PAGE_ANSWER).await;
        let (next, previous, code_changed, can_edit) = {
            let mut state = self.lock();
            if matches!(fresh, Captured::Late) || !state.reload_pending || moved(&state) {
                return;
            }
            if state.can_edit {
                if state.oversize {
                    self.status(&mut state, "too-large");
                    return;
                }
                let merged = merge_live_storage(&state.base, &state.page, &state.server);
                if !same_live_storage(&merged, &state.server) {
                    return;
                }
                if !state.code_changed && same_live_storage(&state.page, &state.server) {
                    state.base = state.page.clone();
                    state.reload_pending = false;
                    return;
                }
            } else if !state.code_changed
                && (same_live_storage(&state.base, &state.server) || same_live_storage(&state.page, &state.server))
            {
                state.base = state.server.clone();
                state.reload_pending = false;
                return;
            }
            (state.server.clone(), state.page.clone(), state.code_changed, state.can_edit)
        };
        if !code_changed && matches!(fresh, Captured::Data(_)) {
            let answer = within(PAGE_ANSWER, self.page.try_live(&next, &previous)).await;
            let edit = {
                let mut state = self.lock();
                if state.documents != document || state.gone {
                    return;
                }
                let Some(answer) = answer else { return };
                if answer == TryLive::Live {
                    state.leave_edit();
                    state.base = next.clone();
                    state.page = next.clone();
                    state.page_gen += 1;
                    state.documents += 1;
                    state.reload_pending = !same_live_storage(&next, &state.server);
                    self.idle_status(&mut state, "live");
                    return;
                }
                answer == TryLive::Changed && state.can_edit
            };
            if edit {
                    let edited = self.capture(PAGE_ANSWER).await;
                    if matches!(edited, Captured::Late) || self.lock().documents != document {
                        return;
                    }
                    if let Captured::Data(storage) = &edited
                        && !same_live_storage(storage, &previous)
                    {
                        return;
                    }
                }
        }
        let answer = within(PAGE_ANSWER, self.page.ui_state()).await;
        let Some(answer) = answer else { return };
        if self.lock().documents != document {
            return;
        }
        let restore = answer.filter(|value| is_ui_state(value));
        if can_edit {
            let last = self.capture(PAGE_ANSWER).await;
            if matches!(last, Captured::Late) || self.lock().oversize {
                return;
            }
            if let Captured::Data(storage) = &last
                && !same_live_storage(storage, &previous)
            {
                return;
            }
        }
        let load = {
            let mut state = self.lock();
            if moved(&state) {
                return;
            }
            state.leave_edit();
            let load = Inner::load(&mut state, next, restore, false);
            self.idle_status(&mut state, "live");
            load
        };
        self.show(load);
    }

    async fn until_next_check(&self) {
        let checked = tokio::time::Instant::now();
        loop {
            tokio::time::sleep(self.poll).await;
            let unsaved = {
                let state = self.lock();
                (state.can_edit || state.could_edit) && state.unsaved()
            };
            if checked.elapsed() >= HIDDEN_POLL || unsaved || !self.page.hidden().await {
                return;
            }
        }
    }

    async fn tick(self: &Arc<Self>) {
        let reload_pending = {
            let mut state = self.lock();
            if state.busy || state.gone {
                return;
            }
            if state.missing > 0 {
                state.missing += 1;
                if state.missing % MISSING_TICKS != 1 {
                    return;
                }
            }
            state.reload_pending
        };
        if reload_pending {
            let inner = Arc::clone(self);
            self.scope.spawn(async move { inner.reload_if_idle().await });
        }
        let head = self.dav.head(&self.path).await;
        let action = {
            let mut state = self.lock();
            if state.gone {
                return;
            }
            match head {
                Err(error) => {
                    if error.reason == Reason::NotFound {
                        state.missing = state.missing.max(1);
                    }
                    self.failure_status(&mut state, error.reason);
                    return;
                }
                Ok(head) => {
                    state.missing = 0;
                    state.can_edit = head.can_edit;
                    state.could_edit |= head.can_edit;
                    if state.document.is_empty() {
                        state.document = head.file_id;
                    }
                    if head.etag != state.etag {
                        Some(true)
                    } else if state.can_edit && !state.unreadable && state.unsaved() {
                        Some(false)
                    } else {
                        if !state.reload_pending && !state.busy {
                            self.idle_status(&mut state, "live");
                        }
                        None
                    }
                }
            }
        };
        if let Some(fetch) = action {
            self.sync(fetch).await;
        }
    }

    async fn sync(self: &Arc<Self>, fetch: bool) {
        {
            let mut state = self.lock();
            if state.busy || state.gone {
                return;
            }
            state.busy = true;
        }
        self.busy.send_replace(true);
        let inner = Arc::clone(self);
        let _reset = Reset(move || {
            let pending = {
                let mut state = inner.lock();
                state.busy = false;
                state.reload_pending
            };
            inner.busy.send_replace(false);
            if pending {
                let again = Arc::clone(&inner);
                inner.run(Box::pin(async move { again.reload_if_idle().await }));
            }
        });
        self.rounds(fetch).await;
    }

    async fn rounds(self: &Arc<Self>, initial_fetch: bool) {
        let mut fetch = initial_fetch;
        for _ in 0..SYNC_ROUNDS {
            if self.lock().gone {
                return;
            }
            let Err(error) = self.round(fetch).await else { return };
            fetch = error.reason == Reason::Precondition;
            if fetch {
                continue;
            }
            let mut state = self.lock();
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

    async fn round(self: &Arc<Self>, fetch: bool) -> Result<(), Failure> {
        if fetch {
            self.lock().syncs += 1;
            let file = self.dav.get(&self.path, MAX_FILE_BYTES).await?;
            self.take(file);
        }
        let (save, page_gen, text, if_match) = {
            let mut state = self.lock();
            if state.unreadable {
                self.idle_status(&mut state, "live");
                return Ok(());
            }
            let target = merge_live_storage(&state.base, &state.page, &state.server);
            if state.can_edit && (state.block_missing || !same_live_storage(&target, &state.server)) {
                if live_storage_size(&target) > LIVE_STORAGE_MAX_BYTES {
                    self.status(&mut state, "too-large");
                    return Ok(());
                }
                state.syncs += 1;
                self.status(&mut state, "saving");
                let save = Unconfirmed { sent: state.page.clone(), base: state.base.clone() };
                state.unconfirmed.push(save.clone());
                let text = encode_live_app(&state.html, &target);
                let if_match = (!state.etag.is_empty()).then(|| state.etag.clone());
                (Some((save, target)), state.page_gen, text, if_match)
            } else {
                (None, state.page_gen, String::new(), None)
            }
        };
        if let Some((save, target)) = save {
            let etag = self.dav.put(&self.path, &text, if_match.as_deref()).await?;
            let mut state = self.lock();
            state.etag = etag;
            state.missing = 0;
            state.unconfirmed.clear();
            state.block_missing = false;
            state.server = target;
            state.base = if page_gen == state.page_gen { save.sent } else { with_save(&state.base, &save) };
        }
        let mut state = self.lock();
        if same_live_storage(&state.page, &state.server) {
            state.base = state.page.clone();
            if !state.code_changed {
                state.reload_pending = false;
            }
        } else if !same_live_storage(&merge_live_storage(&state.base, &state.page, &state.server), &state.page) {
            state.reload_pending = true;
        }
        if state.reload_pending {
            self.status(&mut state, "updating");
        } else {
            self.idle_status(&mut state, "saved");
        }
        Ok(())
    }

    fn take(&self, file: LiveFile) {
        let text = decode_live_text(&file.bytes);
        let contents = parse_live_app(&text);
        let mut state = self.lock();
        let old_html = std::mem::take(&mut state.html);
        let was_unreadable = state.unreadable;
        state.etag = file.etag;
        state.missing = 0;
        state.unreadable = matches!(contents, Contents::Unreadable { .. });
        state.block_missing = matches!(contents, Contents::Page);
        match contents {
            Contents::Unreadable { html } => {
                state.html = html;
                state.page_stale = true;
                state.reload_pending = false;
                return;
            }
            Contents::Page => state.html = text,
            Contents::App { html, storage } => {
                state.html = html;
                state.server = storage;
                let saves = std::mem::take(&mut state.unconfirmed);
                for save in &saves {
                    state.base = with_landed_save(&state.base, save, &state.server);
                }
            }
        }
        state.unconfirmed.clear();
        if was_unreadable || state.html != old_html {
            state.reload_pending = true;
            state.code_changed = true;
        }
    }

    async fn when_idle(&self) {
        within(FLUSH_WAIT, async {
            loop {
                if !self.lock().busy {
                    return;
                }
                let mut busy = self.busy.subscribe();
                let _ = busy.wait_for(|busy| !*busy).await;
            }
        })
        .await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dav::{Head, List};
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    #[derive(Default)]
    struct Cloud {
        checks: AtomicUsize,
        locked: AtomicBool,
        refuses: AtomicBool,
        saved: Mutex<Vec<String>>,
    }

    impl Cloud {
        fn has(&self, note: &str) -> bool {
            self.saved.lock().unwrap().last().is_some_and(|text| text.contains(note))
        }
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
            Ok(Head { etag: "1".into(), can_edit: !self.locked.load(Ordering::SeqCst), file_id: "7".into() })
        }

        async fn put(&self, _path: &str, text: &str, _if_match: Option<&str>) -> Result<String, Failure> {
            if self.refuses.load(Ordering::SeqCst) {
                return Err(Failure { reason: Reason::Unreachable, message: "offline".into() });
            }
            self.saved.lock().unwrap().push(text.to_owned());
            Ok("1".into())
        }
    }

    #[derive(Default)]
    struct Page {
        hidden: AtomicBool,
    }

    #[async_trait]
    impl AppPage for Page {
        fn load(&self, _html: &str, _storage: &Storage, _restore: Option<&str>) {}

        async fn dump(&self) -> Option<Storage> {
            None
        }

        async fn editing(&self) -> bool {
            false
        }

        async fn try_live(&self, _next: &Storage, _previous: &Storage) -> TryLive {
            TryLive::Reload
        }

        async fn ui_state(&self) -> Option<String> {
            None
        }

        async fn hidden(&self) -> bool {
            self.hidden.load(Ordering::SeqCst)
        }
    }

    fn note(text: &str) -> Storage {
        [("note".to_owned(), text.to_owned())].into_iter().collect()
    }

    #[tokio::test(start_paused = true)]
    async fn a_hidden_page_sends_an_edit_that_waited_at_the_next_normal_check() {
        let (cloud, page) = (Arc::new(Cloud::default()), Arc::new(Page::default()));
        let session = AppSession::new(AppSessionOptions {
            dav: Arc::clone(&cloud) as Arc<dyn LiveDav>,
            page: Arc::clone(&page) as Arc<dyn AppPage>,
            path: "a.live".into(),
            file: LiveFile { etag: "1".into(), bytes: encode_live_app("<p>app</p>", &note("old")).into_bytes() },
            on_status: Arc::new(|_| {}),
            poll: None,
            restore: Vec::new(),
        });
        let seconds = |count: u64| tokio::time::sleep(Duration::from_millis(count * 1000 + 100));
        session.start().await;
        seconds(2).await;
        cloud.locked.store(true, Ordering::SeqCst);
        seconds(2).await;
        page.hidden.store(true, Ordering::SeqCst);
        session.storage_changed(note("while-locked"));
        seconds(2).await;
        assert!(cloud.saved.lock().unwrap().is_empty());
        cloud.locked.store(false, Ordering::SeqCst);
        seconds(2).await;
        assert!(cloud.has("while-locked"));
        cloud.refuses.store(true, Ordering::SeqCst);
        session.storage_changed(note("while-offline"));
        seconds(2).await;
        assert!(!cloud.has("while-offline"));
        cloud.refuses.store(false, Ordering::SeqCst);
        seconds(2).await;
        assert!(cloud.has("while-offline"));
        let before = cloud.checks.load(Ordering::SeqCst);
        seconds(60).await;
        assert!(cloud.checks.load(Ordering::SeqCst) - before <= 4, "a hidden page without an edit asks less often");
        session.dispose().await;
    }
}
