use super::app_session::{AppSession, AppSessionOptions};
use super::doc_session::{DocSession, DocSessionOptions};
use super::file::{LIVE_STORAGE_MAX_BYTES, Storage, is_live_app, is_live_html};
use super::host::{AppEvents, Bounds, CloseView, DocEvents, PageHost, WindowLoss};
use super::scope::{TaskScope, within};
use super::text::decode_live_text;
use super::types::{LiveDav, Session, Status, StatusListener};
use crate::dav::{Failure, List, LiveFile, MAX_FILE_BYTES, Reason, phase_of_failure};
use crate::live_keys::{Account, LocalKeys};
use crate::service::{CloudSync, same};
use serde_json::{Value, json};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError, Weak};
use std::time::Duration;

const CLOSE_FLUSH_LIMIT: Duration = Duration::from_secs(8);
const SIGN_OUT_LIMIT: Duration = Duration::from_secs(10);

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PageState {
    pub path: String,
    pub name: String,
    pub kind: Option<&'static str>,
    pub phase: &'static str,
    pub can_edit: bool,
}

impl PageState {
    pub fn json(&self) -> Value {
        json!({ "path": self.path, "name": self.name, "kind": self.kind, "phase": self.phase, "canEdit": self.can_edit })
    }
}

pub type StateListener = Arc<dyn Fn(&PageState) + Send + Sync>;

pub fn page_name(path: &str) -> String {
    let name = path.rsplit('/').next().unwrap_or(path);
    let cut = name.len().checked_sub(5).filter(|at| name.is_char_boundary(*at) && name[*at..].eq_ignore_ascii_case(".live"));
    cut.map_or(name, |at| &name[..at]).to_owned()
}

fn failure_phase(failure: &Failure) -> &'static str {
    if failure.reason == Reason::Unexpected { "failed" } else { phase_of_failure(failure.reason, false) }
}

fn oversized_storage() -> Storage {
    let mut storage = Storage::new();
    storage.insert(String::new(), "x".repeat(LIVE_STORAGE_MAX_BYTES + 1));
    storage
}

struct OpenPage {
    id: u64,
    path: String,
    session: Arc<dyn Session>,
    reload: Option<AppSession>,
    close_view: CloseView,
}

pub struct LivePagesOptions {
    pub dav: Arc<dyn LiveDav>,
    pub host: Arc<dyn PageHost>,
    pub keys: Arc<LocalKeys>,
    pub cloud_sync: Arc<CloudSync>,
    pub poll: Option<Duration>,
}

pub struct LivePagesService {
    me: Weak<LivePagesService>,
    dav: Arc<dyn LiveDav>,
    host: Arc<dyn PageHost>,
    keys: Arc<LocalKeys>,
    cloud_sync: Arc<CloudSync>,
    poll: Option<Duration>,
    scope: TaskScope,
    lock: tokio::sync::Mutex<()>,
    listeners: Mutex<Vec<(u64, StateListener)>>,
    sign_out_hook: u64,
    open: Mutex<Option<Arc<OpenPage>>>,
    state: Mutex<Option<PageState>>,
    turn: AtomicU64,
    ids: AtomicU64,
    disposed: AtomicBool,
}

fn guard<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

struct AppHooks(Arc<OnceLock<AppSession>>);

impl AppEvents for AppHooks {
    fn storage_changed(&self, storage: Storage) {
        if let Some(session) = self.0.get() {
            session.storage_changed(storage);
        }
    }

    fn idle(&self) {
        if let Some(session) = self.0.get() {
            session.page_idle();
        }
    }

    fn reload_requested(&self) {
        if let Some(session) = self.0.get() {
            session.page_reload_requested();
        }
    }

    fn crashed(&self) {
        if let Some(session) = self.0.get() {
            session.page_crashed();
        }
    }

    fn too_large(&self) {
        if let Some(session) = self.0.get() {
            session.storage_changed(oversized_storage());
        }
    }
}

struct DocHooks {
    session: Arc<OnceLock<DocSession>>,
    service: Weak<LivePagesService>,
    id: u64,
}

impl DocHooks {
    fn status(&self, phase: &'static str) {
        if self.session.get().is_some()
            && let Some(service) = self.service.upgrade()
        {
            service.show_status(self.id, Status { phase, can_edit: false });
        }
    }
}

impl DocEvents for DocHooks {
    fn saved(&self, _text: String) {
        if let Some(session) = self.session.get() {
            session.page_saved();
        }
    }

    fn crashed(&self) {
        self.status("crashed");
    }

    fn too_large(&self) {
        self.status("too-large");
    }
}

impl LivePagesService {
    pub fn new(options: LivePagesOptions) -> Arc<Self> {
        let service = Arc::new_cyclic(|me: &Weak<Self>| {
            let watcher = me.clone();
            let sign_out_hook = options.cloud_sync.on_before_sign_out(Arc::new(move || {
                let service = watcher.clone();
                Box::pin(async move {
                    if let Some(service) = service.upgrade() {
                        service.sign_out().await;
                    }
                })
            }));
            Self {
                me: me.clone(),
                dav: options.dav,
                host: options.host,
                keys: options.keys,
                cloud_sync: options.cloud_sync,
                poll: options.poll,
                scope: TaskScope::new(),
                lock: tokio::sync::Mutex::new(()),
                listeners: Mutex::new(Vec::new()),
                sign_out_hook,
                open: Mutex::new(None),
                state: Mutex::new(None),
                turn: AtomicU64::new(0),
                ids: AtomicU64::new(0),
                disposed: AtomicBool::new(false),
            }
        });
        let watcher = Arc::downgrade(&service);
        service.host.on_window_unavailable(Arc::new(move |reason| {
            let Some(service) = watcher.upgrade() else { return };
            if service.disposed.load(Ordering::SeqCst) {
                return;
            }
            let task = Arc::clone(&service);
            service.scope.spawn(async move {
                if reason == WindowLoss::Gone {
                    task.close().await;
                } else {
                    task.flush().await;
                }
            });
        }));
        service
    }

    pub fn on_changed(&self, listener: StateListener) -> u64 {
        let id = self.ids.fetch_add(1, Ordering::SeqCst) + 1;
        guard(&self.listeners).push((id, listener));
        id
    }

    pub fn off_changed(&self, id: u64) {
        guard(&self.listeners).retain(|(known, _)| *known != id);
    }

    pub async fn list(&self) -> Result<List, Failure> {
        self.dav.search().await
    }

    pub async fn open(&self, path: &str) -> PageState {
        let turn = self.turn.fetch_add(1, Ordering::SeqCst) + 1;
        let _permit = self.lock.lock().await;
        self.open_now(path, turn).await
    }

    pub async fn close(&self) {
        self.turn.fetch_add(1, Ordering::SeqCst);
        let _permit = self.lock.lock().await;
        self.close_now().await;
    }

    pub async fn reload(&self) {
        let turn = self.turn.load(Ordering::SeqCst);
        let _permit = self.lock.lock().await;
        let Some(open) = guard(&self.open).clone() else { return };
        if turn != self.turn.load(Ordering::SeqCst) {
            return;
        }
        let crashed = guard(&self.state).as_ref().is_some_and(|state| state.phase == "crashed");
        match &open.reload {
            Some(session) if !crashed => session.reload().await,
            _ => {
                self.open_now(&open.path, turn).await;
            }
        }
    }

    pub async fn flush(&self) {
        let open = guard(&self.open).clone();
        if let Some(open) = open {
            within(CLOSE_FLUSH_LIMIT, open.session.flush()).await;
        }
        self.keys.flush().await;
    }

    pub fn place(&self, bounds: Option<Bounds>) {
        if !self.disposed.load(Ordering::SeqCst) {
            self.host.place(bounds);
        }
    }

    pub async fn dispose(&self) {
        self.disposed.store(true, Ordering::SeqCst);
        self.cloud_sync.off_before_sign_out(self.sign_out_hook);
        self.host.place(None);
        self.close().await;
        guard(&self.listeners).clear();
        self.host.dispose();
        self.scope.close().await;
    }

    async fn open_now(&self, path: &str, turn: u64) -> PageState {
        self.close_now().await;
        let record = self.cloud_sync.record();
        let shown = |phase: &'static str| {
            self.show(PageState { path: path.to_owned(), name: page_name(path), kind: None, phase, can_edit: false })
        };
        let Some(record) = record else { return shown("signed-out") };
        if turn != self.turn.load(Ordering::SeqCst) || self.disposed.load(Ordering::SeqCst) {
            return closed_state(path);
        }
        let loading = shown("loading");
        let read = async {
            let file = self.dav.get(path, MAX_FILE_BYTES).await?;
            let text = decode_live_text(&file.bytes);
            let app = is_live_app(&text) || is_live_html(&text);
            let can_edit = if app { false } else { self.dav.head(path).await?.can_edit };
            Ok::<_, Failure>((file, app, can_edit))
        }
        .await;
        if turn != self.turn.load(Ordering::SeqCst) || self.disposed.load(Ordering::SeqCst) {
            return closed_state(path);
        }
        let (file, app, can_edit) = match read {
            Ok(read) => read,
            Err(failure) => return shown(failure_phase(&failure)),
        };
        if !same(self.cloud_sync.record().as_ref(), Some(&record)) {
            return shown("signed-out");
        }
        let account = Account { server_url: record.server_url.clone(), user_id: record.user_id.clone() };
        let id = self.ids.fetch_add(1, Ordering::SeqCst) + 1;
        let open = if app { self.open_app(id, account, path, file) } else { self.open_doc(id, path, file, can_edit) };
        let Some(open) = open else { return shown("failed") };
        *guard(&self.open) = Some(Arc::clone(&open));
        self.show(PageState { kind: Some(if app { "app" } else { "doc" }), ..loading.clone() });
        let session = Arc::clone(&open.session);
        self.scope.spawn(async move { session.start().await });
        guard(&self.state).clone().unwrap_or(loading)
    }

    fn status_listener(&self, id: u64) -> StatusListener {
        let service = self.me.clone();
        Arc::new(move |status| {
            if let Some(service) = service.upgrade() {
                service.show_status(id, status);
            }
        })
    }

    fn open_app(&self, id: u64, account: Account, path: &str, file: LiveFile) -> Option<Arc<OpenPage>> {
        let slot = Arc::new(OnceLock::new());
        let opened = self.host.open_app(account, path, Arc::new(AppHooks(Arc::clone(&slot))))?;
        let session = AppSession::new(AppSessionOptions {
            dav: Arc::clone(&self.dav),
            page: opened.page,
            path: path.to_owned(),
            file,
            on_status: self.status_listener(id),
            poll: self.poll,
        });
        let _ = slot.set(session.clone());
        Some(Arc::new(OpenPage {
            id,
            path: path.to_owned(),
            session: Arc::new(session.clone()),
            reload: Some(session),
            close_view: opened.close,
        }))
    }

    fn open_doc(&self, id: u64, path: &str, file: LiveFile, can_edit: bool) -> Option<Arc<OpenPage>> {
        let slot = Arc::new(OnceLock::new());
        let hooks = DocHooks { session: Arc::clone(&slot), service: self.me.clone(), id };
        let opened = self.host.open_doc(Arc::new(hooks))?;
        let session = DocSession::new(DocSessionOptions {
            dav: Arc::clone(&self.dav),
            page: opened.page,
            path: path.to_owned(),
            title: page_name(path),
            file,
            can_edit,
            on_status: self.status_listener(id),
            poll: self.poll,
        });
        let _ = slot.set(session.clone());
        Some(Arc::new(OpenPage {
            id,
            path: path.to_owned(),
            session: Arc::new(session),
            reload: None,
            close_view: opened.close,
        }))
    }

    async fn close_now(&self) {
        let Some(open) = guard(&self.open).clone() else { return };
        self.flush().await;
        *guard(&self.open) = None;
        *guard(&self.state) = None;
        open.session.dispose().await;
        (open.close_view)();
    }

    async fn sign_out(&self) {
        let state = guard(&self.state).clone();
        within(SIGN_OUT_LIMIT, self.close()).await;
        if let Some(state) = state {
            self.show(PageState { kind: None, phase: "signed-out", can_edit: false, ..state });
        }
    }

    fn show_status(&self, id: u64, status: Status) {
        let current = guard(&self.open).as_ref().is_some_and(|open| open.id == id);
        if !current {
            return;
        }
        let Some(state) = guard(&self.state).clone() else { return };
        self.show(PageState { phase: status.phase, can_edit: status.can_edit, ..state });
    }

    fn show(&self, state: PageState) -> PageState {
        *guard(&self.state) = Some(state.clone());
        if state.phase == "crashed" || state.phase == "failed" {
            tracing::warn!(phase = state.phase, "A live page is not available.");
        }
        let listeners: Vec<StateListener> = guard(&self.listeners).iter().map(|(_, listener)| Arc::clone(listener)).collect();
        for listener in listeners {
            listener(&state);
        }
        state
    }
}

fn closed_state(path: &str) -> PageState {
    PageState { path: path.to_owned(), name: page_name(path), kind: None, phase: "loading", can_edit: false }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn page_names_drop_the_folder_and_the_live_suffix() {
        assert_eq!(page_name("/Live Pages/Plan.live"), "Plan");
        assert_eq!(page_name("/Live Pages/Plan.LIVE"), "Plan");
        assert_eq!(page_name("Plan.live.html"), "Plan.live.html");
        assert_eq!(page_name("/a/"), "");
        assert_eq!(page_name("/a/é.live"), "é");
        assert_eq!(page_name(".live"), "");
    }
}
