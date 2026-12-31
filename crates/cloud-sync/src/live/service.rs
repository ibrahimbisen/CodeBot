use super::app_session::{AppSession, AppSessionOptions};
use super::doc_session::{DocSession, DocSessionOptions};
use super::file::{LIVE_STORAGE_MAX_BYTES, Storage, is_live_app, is_live_html};
use super::host::{AppEvents, Bounds, CloseView, DocEvents, PageHost, WindowLoss};
use super::scope::{TaskScope, within};
use super::text::decode_live_text;
use super::types::{LiveDav, Session, Status, StatusListener};
use super::unsaved::{self, Kept, Rest, Unsaved};
use crate::dav::{Failure, List, LiveFile, MAX_FILE_BYTES, Reason, phase_of_failure};
use crate::live_keys::{Account, LocalKeys};
use crate::service::{CloudSync, same};
use serde_json::{Value, json};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError, Weak};
use std::time::Duration;

const CLOSE_FLUSH_LIMIT: Duration = Duration::from_secs(8);
const SIGN_OUT_LIMIT: Duration = Duration::from_secs(12);

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PageState {
    pub path: String,
    pub name: String,
    pub kind: Option<&'static str>,
    pub phase: &'static str,
    pub can_edit: bool,
    pub kept_changes: bool,
}

impl PageState {
    pub fn json(&self) -> Value {
        let mut state = json!({ "path": self.path, "name": self.name, "kind": self.kind, "phase": self.phase, "canEdit": self.can_edit });
        if self.kept_changes {
            state["keptChanges"] = json!(true);
        }
        state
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
    account: Account,
    document: String,
    found: Mutex<Vec<PathBuf>>,
    kept: Mutex<Vec<PathBuf>>,
}

impl OpenPage {
    fn forget_kept(&self) {
        let mut old = std::mem::take(&mut *guard(&self.kept));
        if self.session.restored() {
            let lost = self.session.lost();
            for (index, path) in std::mem::take(&mut *guard(&self.found)).into_iter().enumerate() {
                if lost.get(index).copied().unwrap_or(false) {
                    set_aside(&path);
                } else {
                    old.push(path);
                }
            }
        }
        for path in old {
            if let Err(error) = std::fs::remove_file(&path)
                && error.kind() != std::io::ErrorKind::NotFound
            {
                tracing::warn!(cause = %error, "The kept changes of a live page could not be removed.");
            }
        }
    }
}

fn set_aside(path: &std::path::Path) {
    if let Err(error) = unsaved::set_aside(path) {
        tracing::warn!(cause = %error, "The kept changes of a live page could not be set aside.");
    }
}

fn of_this_document(found: Vec<Kept>, document: &str) -> (Vec<Kept>, bool) {
    if document.is_empty() {
        return (Vec::new(), !found.is_empty());
    }
    let (same, other): (Vec<Kept>, Vec<Kept>) = found.into_iter().partition(|kept| kept.document == document);
    for kept in &other {
        set_aside(&kept.path);
    }
    (same, !other.is_empty())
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
    fn saved(&self, text: String) {
        if let Some(session) = self.session.get() {
            session.page_saved(text);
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
            self.show(PageState { path: path.to_owned(), name: page_name(path), kind: None, phase, can_edit: false, kept_changes: false })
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
            let head = if app { None } else { Some(self.dav.head(path).await?) };
            Ok::<_, Failure>((file, app, head))
        }
        .await;
        if turn != self.turn.load(Ordering::SeqCst) || self.disposed.load(Ordering::SeqCst) {
            return closed_state(path);
        }
        let (file, app, head) = match read {
            Ok(read) => read,
            Err(failure) => return shown(failure_phase(&failure)),
        };
        if !same(self.cloud_sync.record().as_ref(), Some(&record)) {
            return shown("signed-out");
        }
        let account = Account { server_url: record.server_url.clone(), user_id: record.user_id.clone() };
        let id = self.ids.fetch_add(1, Ordering::SeqCst) + 1;
        let (folder, key) = self.keys.unsaved_place(&account, path);
        let found = tokio::task::spawn_blocking(move || unsaved::read(&folder, &key)).await.unwrap_or_default();
        let head = if app && !found.is_empty() { self.dav.head(path).await.ok() } else { head };
        let can_edit = !app && head.as_ref().is_some_and(|head| head.can_edit);
        let document = head.map(|head| head.file_id).unwrap_or_default();
        let (found, other_document) = of_this_document(found, &document);
        let open = if app {
            self.open_app(id, account, path, file, document, found)
        } else {
            self.open_doc(id, account, path, file, can_edit, document, found)
        };
        let Some(open) = open else { return shown("failed") };
        let kept_changes = other_document || open.session.lost().contains(&true);
        *guard(&self.open) = Some(Arc::clone(&open));
        self.show(PageState { kind: Some(if app { "app" } else { "doc" }), kept_changes, ..loading.clone() });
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

    fn open_app(&self, id: u64, account: Account, path: &str, file: LiveFile, document: String, found: Vec<Kept>) -> Option<Arc<OpenPage>> {
        let slot = Arc::new(OnceLock::new());
        let opened = self.host.open_app(account.clone(), path, Arc::new(AppHooks(Arc::clone(&slot))))?;
        let (mut files, mut restore) = (Vec::new(), Vec::new());
        for kept in found {
            if let Unsaved::App { base, page } = kept.unsaved {
                files.push(kept.path);
                restore.push((base, page));
            }
        }
        let session = AppSession::new(AppSessionOptions {
            dav: Arc::clone(&self.dav),
            page: opened.page,
            path: path.to_owned(),
            file,
            on_status: self.status_listener(id),
            poll: self.poll,
            restore,
        });
        let _ = slot.set(session.clone());
        Some(Arc::new(OpenPage {
            id,
            path: path.to_owned(),
            session: Arc::new(session.clone()),
            reload: Some(session),
            close_view: opened.close,
            account,
            document,
            found: Mutex::new(files),
            kept: Mutex::default(),
        }))
    }

    #[allow(clippy::too_many_arguments)]
    fn open_doc(
        &self,
        id: u64,
        account: Account,
        path: &str,
        file: LiveFile,
        can_edit: bool,
        document: String,
        found: Vec<Kept>,
    ) -> Option<Arc<OpenPage>> {
        let slot = Arc::new(OnceLock::new());
        let hooks = DocHooks { session: Arc::clone(&slot), service: self.me.clone(), id };
        let opened = self.host.open_doc(Arc::new(hooks))?;
        let (mut files, mut restore) = (Vec::new(), Vec::new());
        for kept in found {
            if let Unsaved::Doc(text) = kept.unsaved {
                files.push(kept.path);
                restore.push(text);
            }
        }
        let session = DocSession::new(DocSessionOptions {
            dav: Arc::clone(&self.dav),
            page: opened.page,
            path: path.to_owned(),
            title: page_name(path),
            file,
            can_edit,
            on_status: self.status_listener(id),
            poll: self.poll,
            restore,
        });
        let _ = slot.set(session.clone());
        Some(Arc::new(OpenPage {
            id,
            path: path.to_owned(),
            session: Arc::new(session),
            reload: None,
            close_view: opened.close,
            account,
            document,
            found: Mutex::new(files),
            kept: Mutex::default(),
        }))
    }

    async fn close_now(&self) {
        let Some(open) = guard(&self.open).clone() else { return };
        self.keep_unsaved(&open).await;
        self.flush().await;
        self.keep_unsaved(&open).await;
        *guard(&self.open) = None;
        *guard(&self.state) = None;
        open.session.dispose().await;
        (open.close_view)();
    }

    async fn keep_unsaved(&self, open: &OpenPage) {
        let unsaved = match open.session.rest().await {
            Rest::Unsaved(unsaved) => unsaved,
            Rest::Saved => return open.forget_kept(),
            Rest::Unknown => return,
        };
        let (folder, key) = self.keys.unsaved_place(&open.account, &open.path);
        let document = if open.document.is_empty() { open.session.document() } else { open.document.clone() };
        match tokio::task::spawn_blocking(move || unsaved::write(&folder, &key, &document, &unsaved)).await {
            Ok(Ok(path)) => {
                open.forget_kept();
                guard(&open.kept).push(path);
            }
            _ => tracing::warn!("The unsaved changes of a live page could not be kept."),
        }
    }

    async fn sign_out(&self) {
        let state = guard(&self.state).clone();
        within(SIGN_OUT_LIMIT, self.close()).await;
        if let Some(state) = state {
            self.show(PageState { kind: None, phase: "signed-out", can_edit: false, ..state });
        }
    }

    fn show_status(&self, id: u64, status: Status) {
        let Some(open) = guard(&self.open).clone().filter(|open| open.id == id) else { return };
        if status.phase == "saved" {
            open.forget_kept();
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
    PageState { path: path.to_owned(), name: page_name(path), kind: None, phase: "loading", can_edit: false, kept_changes: false }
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

    mod unsaved_changes {
        use super::super::*;
        use crate::dav::Head;
        use crate::effects::EffectSlot;
        use crate::http::{Fetch, Request, Response};
        use crate::live::file::{Contents, encode_live_app, parse_live_app};
        use crate::live::host::{Handle, LossListener};
        use crate::live::types::{AppPage, DocPage, TryLive};
        use crate::live::unsaved::{SET_ASIDE_SUFFIX, UNSAVED_FOLDER};
        use crate::store::{Record, SharedCipher, Store};
        use async_trait::async_trait;
        use codebot_services::FakeCipher;
        use std::collections::BTreeSet;

        const MARK: &str = "<div id=\"cloudsync-live-state\" hidden></div>";
        const PATH: &str = "/Live Pages/Plan.live";

        struct NoFetch;

        #[async_trait]
        impl Fetch for NoFetch {
            async fn fetch(&self, _request: Request) -> Result<Response, String> {
                Err("offline".into())
            }
        }

        #[derive(Default)]
        struct Server {
            text: Mutex<String>,
            version: AtomicU64,
            refuses: AtomicBool,
            locked: AtomicBool,
            replaced: AtomicBool,
        }

        impl Server {
            fn etag(&self) -> String {
                format!("e{}", self.version.load(Ordering::SeqCst))
            }

            fn set(&self, text: &str) {
                *guard(&self.text) = text.to_owned();
                self.version.fetch_add(1, Ordering::SeqCst);
            }
        }

        #[async_trait]
        impl LiveDav for Server {
            async fn search(&self) -> Result<List, Failure> {
                Ok(List { pages: Vec::new(), complete: true })
            }

            async fn get(&self, _path: &str, _max_bytes: usize) -> Result<LiveFile, Failure> {
                Ok(LiveFile { bytes: guard(&self.text).clone().into_bytes(), etag: self.etag() })
            }

            async fn head(&self, _path: &str) -> Result<Head, Failure> {
                let file_id = if self.replaced.load(Ordering::SeqCst) { "8" } else { "7" };
                Ok(Head { etag: self.etag(), can_edit: !self.locked.load(Ordering::SeqCst), file_id: file_id.into() })
            }

            async fn put(&self, _path: &str, text: &str, if_match: Option<&str>) -> Result<String, Failure> {
                if self.refuses.load(Ordering::SeqCst) {
                    return Err(Failure { reason: Reason::Unreachable, message: "offline".into() });
                }
                if self.locked.load(Ordering::SeqCst) {
                    return Err(Failure { reason: Reason::Forbidden, message: "read only".into() });
                }
                if if_match != Some(self.etag().as_str()) {
                    return Err(Failure { reason: Reason::Precondition, message: "changed".into() });
                }
                self.set(text);
                Ok(self.etag())
            }
        }

        #[derive(Default)]
        struct Page {
            lines: Mutex<BTreeSet<String>>,
            storage: Mutex<Storage>,
        }

        fn lines(text: &str) -> BTreeSet<String> {
            text.lines().filter(|line| *line != MARK).map(str::to_owned).collect()
        }

        impl Page {
            fn text(&self) -> String {
                let lines: Vec<String> = guard(&self.lines).iter().cloned().collect();
                format!("{MARK}\n{}", lines.join("\n"))
            }
        }

        #[async_trait]
        impl DocPage for Page {
            async fn load(&self, text: &str, _editable: bool, _title: &str) -> Result<(), Failure> {
                *guard(&self.lines) = lines(text);
                Ok(())
            }

            async fn remote(&self, text: &str) -> Result<(), Failure> {
                guard(&self.lines).append(&mut lines(text));
                Ok(())
            }

            async fn serialize(&self) -> Result<Option<String>, Failure> {
                Ok(Some(self.text()))
            }
        }

        #[async_trait]
        impl AppPage for Page {
            fn load(&self, _html: &str, storage: &Storage, _restore: Option<&str>) {
                *guard(&self.storage) = storage.clone();
            }

            async fn dump(&self) -> Option<Storage> {
                Some(guard(&self.storage).clone())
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
        }

        #[derive(Default)]
        struct Host(Mutex<Arc<Page>>);

        impl Host {
            fn page(&self) -> Arc<Page> {
                guard(&self.0).clone()
            }

            fn fresh(&self) -> Arc<Page> {
                let page = Arc::new(Page::default());
                *guard(&self.0) = Arc::clone(&page);
                page
            }
        }

        impl PageHost for Host {
            fn open_app(&self, _account: Account, _path: &str, _events: Arc<dyn AppEvents>) -> Option<Handle<dyn AppPage>> {
                Some(Handle { page: self.fresh(), close: Arc::new(|| {}) })
            }

            fn open_doc(&self, _events: Arc<dyn DocEvents>) -> Option<Handle<dyn DocPage>> {
                Some(Handle { page: self.fresh(), close: Arc::new(|| {}) })
            }

            fn place(&self, _bounds: Option<Bounds>) {}

            fn dispose(&self) {}

            fn on_window_unavailable(&self, _listener: LossListener) {}
        }

        struct Setup {
            folder: tempfile::TempDir,
            server: Arc<Server>,
            host: Arc<Host>,
            service: Arc<LivePagesService>,
        }

        impl Setup {
            fn files(&self, end: &str) -> usize {
                let Ok(entries) = std::fs::read_dir(self.folder.path().join(UNSAVED_FOLDER)) else { return 0 };
                entries.filter(|entry| entry.as_ref().unwrap().file_name().to_string_lossy().ends_with(end)).count()
            }

            fn kept(&self) -> usize {
                self.files(".json")
            }

            fn set_aside(&self) -> usize {
                self.files(SET_ASIDE_SUFFIX)
            }

            fn says_that_changes_are_kept(&self) -> bool {
                guard(&self.service.state).as_ref().unwrap().json()["keptChanges"] == json!(true)
            }
        }

        async fn setup(text: &str) -> Setup {
            let folder = tempfile::tempdir().unwrap();
            let cipher: SharedCipher = Arc::new(FakeCipher { persist: true });
            let store = Store::new(folder.path().join("sync.json"), cipher);
            let record = Record {
                server_url: "https://cloud.example".into(),
                login_name: "me".into(),
                user_id: "me".into(),
                app_password: "app-password-123".into(),
            };
            store.write(record).await.unwrap();
            let server = Arc::new(Server::default());
            server.set(text);
            let host = Arc::new(Host::default());
            let service = LivePagesService::new(LivePagesOptions {
                dav: Arc::clone(&server) as Arc<dyn LiveDav>,
                host: Arc::clone(&host) as Arc<dyn PageHost>,
                keys: LocalKeys::new(folder.path().join("keys.json")),
                cloud_sync: CloudSync::new(store, Arc::new(NoFetch), EffectSlot::default()),
                poll: Some(Duration::from_millis(10)),
            });
            Setup { folder, server, host, service }
        }

        async fn until(what: &str, done: impl Fn() -> bool) {
            for _ in 0..500 {
                if done() {
                    return;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            panic!("{what}");
        }

        async fn open(setup: &Setup) {
            setup.service.open(PATH).await;
            until("the page opens", || guard(&setup.service.state).as_ref().is_some_and(|state| state.phase == "live" || state.phase == "saved")).await;
        }

        #[tokio::test]
        async fn a_document_that_did_not_save_gets_its_changes_back() {
            let setup = setup(&format!("{MARK}\nfirst")).await;
            open(&setup).await;
            setup.server.refuses.store(true, Ordering::SeqCst);
            guard(&setup.host.page().lines).insert("mine".into());
            setup.service.close().await;
            assert_eq!(setup.kept(), 1);
            setup.server.set(&format!("{MARK}\nfirst\ntheirs"));
            setup.server.refuses.store(false, Ordering::SeqCst);
            setup.service.open(PATH).await;
            until("both changes are on the server", || guard(&setup.server.text).ends_with("first\nmine\ntheirs")).await;
            until("the kept copy is removed", || setup.kept() == 0).await;
            assert!(!setup.says_that_changes_are_kept());
            setup.service.close().await;
            assert_eq!((setup.kept(), setup.set_aside()), (0, 0));
        }

        #[tokio::test]
        async fn a_page_app_that_did_not_save_gets_its_changes_back() {
            let one = |name: &str| -> Storage { [(name.to_owned(), "1".to_owned())].into_iter().collect() };
            let setup = setup(&encode_live_app("<p>app</p>", &one("first"))).await;
            open(&setup).await;
            setup.server.refuses.store(true, Ordering::SeqCst);
            guard(&setup.host.page().storage).insert("mine".into(), "1".into());
            setup.service.close().await;
            assert_eq!(setup.kept(), 1);
            let mut newer = one("first");
            newer.insert("theirs".into(), "1".into());
            setup.server.set(&encode_live_app("<p>app</p>", &newer));
            setup.server.refuses.store(false, Ordering::SeqCst);
            setup.service.open(PATH).await;
            until("both changes are on the server", || {
                let Contents::App { storage, .. } = parse_live_app(&guard(&setup.server.text)) else { return false };
                ["first", "mine", "theirs"].iter().all(|name| storage.contains_key(*name))
            })
            .await;
            setup.service.close().await;
            assert_eq!(setup.kept(), 0);
        }

        fn note(text: &str) -> Storage {
            [("note".to_owned(), text.to_owned())].into_iter().collect()
        }

        fn note_on(server: &Server) -> String {
            let Contents::App { storage, .. } = parse_live_app(&guard(&server.text)) else { panic!("no page app") };
            storage["note"].clone()
        }

        #[tokio::test]
        async fn newer_text_on_the_server_stays_and_the_edit_is_set_aside() {
            let setup = setup(&encode_live_app("<p>app</p>", &note("old"))).await;
            open(&setup).await;
            setup.server.refuses.store(true, Ordering::SeqCst);
            guard(&setup.host.page().storage).insert("note".into(), "mine".into());
            setup.service.close().await;
            assert_eq!(setup.kept(), 1);
            setup.server.set(&encode_live_app("<p>app</p>", &note("theirs")));
            setup.server.refuses.store(false, Ordering::SeqCst);
            open(&setup).await;
            assert!(setup.says_that_changes_are_kept());
            assert_eq!(guard(&setup.host.page().storage)["note"], "theirs");
            setup.service.close().await;
            assert_eq!(note_on(&setup.server), "theirs");
            assert_eq!((setup.kept(), setup.set_aside()), (0, 1));
            open(&setup).await;
            assert!(!setup.says_that_changes_are_kept());
            setup.service.close().await;
            assert_eq!((setup.kept(), setup.set_aside()), (0, 1));
        }

        #[tokio::test]
        async fn a_new_document_at_the_same_path_does_not_get_the_old_changes() {
            let doc = setup(&format!("{MARK}\nfirst")).await;
            let app = setup(&encode_live_app("<p>app</p>", &note("old"))).await;
            for setup in [&doc, &app] {
                open(setup).await;
                setup.server.refuses.store(true, Ordering::SeqCst);
                guard(&setup.host.page().lines).insert("mine".into());
                guard(&setup.host.page().storage).insert("note".into(), "mine".into());
                setup.service.close().await;
                assert_eq!(setup.kept(), 1);
                setup.server.replaced.store(true, Ordering::SeqCst);
                setup.server.refuses.store(false, Ordering::SeqCst);
                open(setup).await;
                assert!(setup.says_that_changes_are_kept());
                setup.service.close().await;
                assert!(!guard(&setup.server.text).contains("mine"));
                assert_eq!((setup.kept(), setup.set_aside()), (0, 1));
            }
        }

        #[tokio::test]
        async fn changes_stay_when_the_edit_right_is_taken_away() {
            let doc = setup(&format!("{MARK}\nfirst")).await;
            let app = setup(&encode_live_app("<p>app</p>", &note("old"))).await;
            for setup in [&doc, &app] {
                open(setup).await;
                setup.server.locked.store(true, Ordering::SeqCst);
                guard(&setup.host.page().lines).insert("mine".into());
                guard(&setup.host.page().storage).insert("note".into(), "mine".into());
                setup.service.close().await;
                assert_eq!(setup.kept(), 1);
                setup.service.open(PATH).await;
                setup.service.close().await;
                assert_eq!(setup.kept(), 1, "a page that is read only keeps the file");
                setup.server.locked.store(false, Ordering::SeqCst);
                setup.service.open(PATH).await;
                until("the change is on the server", || guard(&setup.server.text).contains("mine")).await;
                setup.service.close().await;
                assert_eq!((setup.kept(), setup.set_aside()), (0, 0));
            }
        }

        #[tokio::test]
        async fn a_change_that_makes_the_page_too_large_stays_on_this_computer() {
            let setup = setup(&encode_live_app("<p>app</p>", &note("old"))).await;
            open(&setup).await;
            guard(&setup.host.page().storage).insert("note".into(), "x".repeat(LIVE_STORAGE_MAX_BYTES + 1));
            setup.service.close().await;
            assert_eq!(note_on(&setup.server), "old");
            assert_eq!(setup.kept(), 1);
        }

        #[tokio::test]
        async fn a_saved_document_leaves_no_copy() {
            let setup = setup(&format!("{MARK}\nfirst")).await;
            open(&setup).await;
            guard(&setup.host.page().lines).insert("mine".into());
            setup.service.close().await;
            assert!(guard(&setup.server.text).contains("mine"));
            assert_eq!(setup.kept(), 0);
        }
    }
}
