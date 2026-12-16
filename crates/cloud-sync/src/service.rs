use crate::effects::EffectSlot;
use crate::http::Fetch;
use crate::js;
use crate::login::{self, Credentials, Failure, Login, User};
use crate::store::{Record, Store};
use crate::texts;
use futures_util::future::BoxFuture;
use serde_json::{Value, json};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;
use tokio_util::sync::CancellationToken;

const POLL_INTERVAL: Duration = Duration::from_secs(2);
/// Most poll errors in a row before the sign-in ends (waits grow 4, 8, 16, 32, 32 s).
const POLL_MAX_FAILURES: u32 = 5;

pub type Listener = Arc<dyn Fn(&Value) + Send + Sync>;
pub type SignOutHook = Arc<dyn Fn() -> BoxFuture<'static, ()> + Send + Sync>;
/// Electron's `registerSecretValue` of `@codebot/logging`: the app password of a saved account is hidden in logs.
pub type SecretHook = Arc<dyn Fn(&str) + Send + Sync>;

#[derive(Clone)]
struct Pending {
    id: u64,
    cancel: CancellationToken,
    server_url: String,
}

#[derive(Default)]
struct State {
    pending: Option<Pending>,
    expired: bool,
    error: Option<String>,
}

pub struct CloudSync {
    store: Store,
    fetch: Arc<dyn Fetch>,
    effects: EffectSlot,
    state: Mutex<State>,
    listeners: Mutex<Vec<(u64, Listener)>>,
    before_sign_out: Mutex<Vec<(u64, SignOutHook)>>,
    secrets: Mutex<Option<SecretHook>>,
    ids: AtomicU64,
    scope: CancellationToken,
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

pub fn same(left: Option<&Arc<Record>>, right: Option<&Arc<Record>>) -> bool {
    match (left, right) {
        (Some(left), Some(right)) => Arc::ptr_eq(left, right),
        (None, None) => true,
        _ => false,
    }
}

impl CloudSync {
    pub fn new(store: Store, fetch: Arc<dyn Fetch>, effects: EffectSlot) -> Arc<Self> {
        Arc::new(Self {
            store,
            fetch,
            effects,
            state: Mutex::new(State::default()),
            listeners: Mutex::new(Vec::new()),
            before_sign_out: Mutex::new(Vec::new()),
            secrets: Mutex::new(None),
            ids: AtomicU64::new(1),
            scope: CancellationToken::new(),
        })
    }

    fn next_id(&self) -> u64 {
        self.ids.fetch_add(1, Ordering::SeqCst)
    }

    pub fn fetch(&self) -> Arc<dyn Fetch> {
        Arc::clone(&self.fetch)
    }

    pub async fn load(self: &Arc<Self>) {
        let this = Arc::clone(self);
        let loaded = tokio::task::spawn_blocking(move || this.store.load()).await.unwrap_or_else(|error| Err(Failure(error.to_string())));
        if let Err(Failure(cause)) = loaded {
            lock(&self.state).error = Some(texts::CLOUD_SYNC_FILE_UNREADABLE.to_owned());
            tracing::warn!(cause, "The Cloud Sync file could not be read.");
            return;
        }
        let Some(record) = self.store.read() else { return };
        self.secret(&record.app_password);
        let this = Arc::clone(self);
        self.spawn(async move { this.check_access().await });
    }

    fn spawn(&self, work: impl std::future::Future<Output = ()> + Send + 'static) {
        let scope = self.scope.clone();
        tokio::spawn(async move {
            tokio::select! {
                () = scope.cancelled() => {}
                () = work => {}
            }
        });
    }

    pub fn status(&self) -> Value {
        let state = lock(&self.state);
        self.status_of(&state)
    }

    fn status_of(&self, state: &State) -> Value {
        let record = self.store.read();
        let phase = if state.pending.is_some() {
            "pending"
        } else if record.is_none() {
            "signed-out"
        } else if state.expired {
            "expired"
        } else {
            "signed-in"
        };
        let server_url = state.pending.as_ref().map(|pending| pending.server_url.clone()).or_else(|| record.as_ref().map(|record| record.server_url.clone()));
        json!({
            "state": phase,
            "serverUrl": server_url,
            "account": record.as_ref().map(|record| record.login_name.clone()),
            "error": state.error,
        })
    }

    pub fn on_changed(&self, listener: Listener) -> u64 {
        let id = self.next_id();
        lock(&self.listeners).push((id, listener));
        id
    }

    pub fn off_changed(&self, id: u64) {
        lock(&self.listeners).retain(|(known, _)| *known != id);
    }

    /// Where the secrets go that Electron registers with `registerSecretValue`: the login poll token and the new app
    /// password (`cloud-sync-login.ts`), the saved app password at `load` (`cloud-sync-service.ts`).
    pub fn on_secret(&self, hook: SecretHook) {
        *lock(&self.secrets) = Some(hook);
    }

    fn secret(&self, value: &str) {
        let hook = lock(&self.secrets).clone();
        if let Some(register) = hook {
            register(value);
        }
    }

    pub fn on_before_sign_out(&self, hook: SignOutHook) -> u64 {
        let id = self.next_id();
        lock(&self.before_sign_out).push((id, hook));
        id
    }

    pub fn off_before_sign_out(&self, id: u64) {
        lock(&self.before_sign_out).retain(|(known, _)| *known != id);
    }

    pub fn record(&self) -> Option<Arc<Record>> {
        self.store.read()
    }

    pub fn report_unauthorized(&self, record: Option<&Arc<Record>>) {
        let Some(record) = record else { return };
        {
            let mut state = lock(&self.state);
            if !same(self.store.read().as_ref(), Some(record)) || state.expired {
                return;
            }
            state.expired = true;
        }
        self.emit();
    }

    fn emit(&self) {
        let status = self.status();
        let listeners: Vec<Listener> = lock(&self.listeners).iter().map(|(_, listener)| Arc::clone(listener)).collect();
        for listener in listeners {
            listener(&status);
        }
    }

    fn is_pending(&self, pending: &Pending) -> bool {
        lock(&self.state).pending.as_ref().is_some_and(|current| current.id == pending.id)
    }

    pub async fn connect(self: &Arc<Self>, server_url: &str) -> Result<Value, Failure> {
        let server_url = login::normalize_url(server_url)?;
        let pending = Pending { id: self.next_id(), cancel: CancellationToken::new(), server_url: server_url.clone() };
        {
            let mut state = lock(&self.state);
            if let Some(old) = state.pending.take() {
                old.cancel.cancel();
            }
            state.pending = Some(pending.clone());
            state.error = None;
        }
        self.emit();
        let started = login::start_login(self.fetch.as_ref(), &server_url, &pending.cancel).await;
        let login = match started {
            Ok(login) => {
                self.secret(&login.token);
                login
            }
            Err(failure) => {
                self.fail(&pending, failure);
                return Ok(self.status());
            }
        };
        if !self.is_pending(&pending) {
            return Ok(self.status());
        }
        let this = Arc::clone(self);
        self.spawn(async move { this.finish(pending, login).await });
        Ok(self.status())
    }

    pub fn cancel(&self) -> Value {
        {
            let mut state = lock(&self.state);
            if let Some(old) = state.pending.take() {
                old.cancel.cancel();
            }
            state.error = None;
        }
        self.emit();
        self.status()
    }

    pub async fn disconnect(&self) -> Result<Value, Failure> {
        if let Some(old) = lock(&self.state).pending.take() {
            old.cancel.cancel();
        }
        self.prepare_sign_out().await;
        let record = self.store.read();
        self.store.clear().await?;
        {
            let mut state = lock(&self.state);
            state.expired = false;
            state.error = None;
        }
        if let Some(record) = record
            && let Err(Failure(cause)) = login::revoke_password(self.fetch.as_ref(), &record.server_url, &record.credentials()).await
        {
            lock(&self.state).error = Some(texts::CLOUD_SYNC_REVOKE_FAILED.to_owned());
            tracing::warn!(cause, "The Cloud Sync app password could not be revoked.");
        }
        self.emit();
        Ok(self.status())
    }

    pub fn dispose(&self) {
        if let Some(old) = lock(&self.state).pending.take() {
            old.cancel.cancel();
        }
        lock(&self.listeners).clear();
        lock(&self.before_sign_out).clear();
        self.scope.cancel();
    }

    async fn finish(self: Arc<Self>, pending: Pending, login: Login) {
        if let Err(failure) = self.poll_until_done(&pending, &login).await {
            self.fail(&pending, failure);
        }
    }

    async fn poll_until_done(&self, pending: &Pending, login: &Login) -> Result<(), Failure> {
        self.effects.get().open_link(&login.login_url).await.map_err(Failure)?;
        let mut failures: u32 = 0;
        while self.is_pending(pending) {
            if js::now_ms() >= login.expires_at {
                return Err(Failure::text(texts::CLOUD_SYNC_SIGN_IN_EXPIRED));
            }
            tokio::time::sleep(POLL_INTERVAL).await;
            if !self.is_pending(pending) {
                return Ok(());
            }
            let polled = match login::poll_login(self.fetch.as_ref(), login, &pending.cancel).await {
                Ok(polled) => polled,
                Err(failure) => {
                    if !self.is_pending(pending) {
                        return Ok(());
                    }
                    // One network error or 5xx does not end the sign-in: retry with a growing wait.
                    // A refusal (4xx) ends the sign-in at once. The sign-in still ends at `login.expires_at`.
                    failures += 1;
                    if failure.0 != texts::CLOUD_SYNC_UNREACHABLE || failures > POLL_MAX_FAILURES {
                        return Err(failure);
                    }
                    tokio::time::sleep(POLL_INTERVAL * (1u32 << failures.min(4))).await;
                    continue;
                }
            };
            failures = 0;
            let Some(credentials) = polled else {
                continue;
            };
            self.secret(&credentials.app_password);
            match self.save_sign_in(pending, &credentials).await {
                Ok(true) => self.emit(),
                Ok(false) => {
                    self.discard(pending, &credentials).await;
                    return Ok(());
                }
                Err(failure) => {
                    self.discard(pending, &credentials).await;
                    return Err(failure);
                }
            }
        }
        Ok(())
    }

    async fn save_sign_in(&self, pending: &Pending, credentials: &Credentials) -> Result<bool, Failure> {
        let user = login::read_user(self.fetch.as_ref(), &pending.server_url, credentials).await?;
        let User::Known(user_id) = user else {
            return Err(Failure::text(texts::CLOUD_SYNC_SIGN_IN_REFUSED));
        };
        if !self.is_pending(pending) {
            return Ok(false);
        }
        self.prepare_sign_out().await;
        if !self.is_pending(pending) {
            return Ok(false);
        }
        let record = Record {
            server_url: pending.server_url.clone(),
            login_name: credentials.login_name.clone(),
            user_id,
            app_password: credentials.app_password.clone(),
        };
        self.store.write(record).await?;
        {
            let mut state = lock(&self.state);
            if state.pending.as_ref().is_some_and(|current| current.id == pending.id) {
                state.pending = None;
                state.expired = false;
                return Ok(true);
            }
        }
        self.store.clear().await?;
        self.emit();
        Ok(false)
    }

    async fn discard(&self, pending: &Pending, credentials: &Credentials) {
        if let Err(Failure(cause)) = login::revoke_password(self.fetch.as_ref(), &pending.server_url, credentials).await {
            tracing::warn!(cause, "An unused app password could not be revoked.");
        }
    }

    async fn prepare_sign_out(&self) {
        let hooks: Vec<SignOutHook> = lock(&self.before_sign_out).iter().map(|(_, hook)| Arc::clone(hook)).collect();
        for hook in hooks {
            hook().await;
        }
    }

    async fn check_access(self: Arc<Self>) {
        let Some(record) = self.store.read() else { return };
        match login::read_user(self.fetch.as_ref(), &record.server_url, &record.credentials()).await {
            Ok(user) => {
                let refused = user == User::Refused;
                {
                    let mut state = lock(&self.state);
                    if !same(self.store.read().as_ref(), Some(&record)) {
                        return;
                    }
                    state.expired = refused;
                }
                if refused {
                    self.emit();
                }
            }
            Err(Failure(cause)) => tracing::warn!(cause, "Cloud Sync could not be checked."),
        }
    }

    fn fail(&self, pending: &Pending, failure: Failure) {
        {
            let mut state = lock(&self.state);
            let current = state.pending.as_ref().is_some_and(|current| current.id == pending.id);
            if !current || pending.cancel.is_cancelled() {
                return;
            }
            state.pending = None;
            state.error = Some(failure.0);
        }
        self.emit();
    }
}
