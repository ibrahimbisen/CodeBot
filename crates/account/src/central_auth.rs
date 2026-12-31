//! `CentralAuthManager` (`central-auth-manager.ts`): the account state, the stored session, the requests to the
//! account service and the browser sign-in.
//!
//! The state is the renderer's `CentralAuthState` as JSON (the same keys in the same order). A change goes to the
//! listeners at once, in order, like the `changed` event of the Electron class.
use std::cell::Cell;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use serde_json::{Map, Value, json};
use tokio::sync::{Notify, watch};
use tokio::task::AbortHandle;
use tokio_util::sync::CancellationToken;

use crate::cipher::SessionCipher;
use crate::errors::{ApiError, AuthError, auth_api_issue, central_auth_issue, service_unavailable_text};
use crate::http::{FetchError, Request, Response, Transport};
use crate::js;
use crate::mobile_connect::{self, HostBinding, LINK_TOKEN};
use crate::ports::SignInBrowser;
use crate::records::{self, Decoded};
use crate::sign_in::{self, COMPANY_SIGN_IN_WAIT, Params, SignInFailure};
use crate::texts;

mod remote;

pub use remote::RelayCaller;

pub const CENTRAL_AUTH_FILE: &str = "codebot-central-auth-v1.bin";
pub const UNCONFIGURED_API_URL: &str = "http://account-service.invalid";
const HOST_ID_HEADER: &str = "X-CodeBot-Host";
const HOST_TOKEN_HEADER: &str = "X-CodeBot-Host-Token";
const DEFAULT_TIMEOUT: Duration = Duration::from_secs(10);
const UNAVAILABLE_RETRY_DELAYS_MS: [f64; 5] = [5_000.0, 10_000.0, 20_000.0, 30_000.0, 60_000.0];
const MAX_UNAVAILABLE_RETRY_AFTER_SECONDS: f64 = 3_600.0;
const FILTER_PAGE_STATUSES: [u16; 5] = [200, 401, 403, 407, 451];
const INTERCEPTED_TLS_CODES: [&str; 9] = [
    "SELF_SIGNED_CERT_IN_CHAIN",
    "DEPTH_ZERO_SELF_SIGNED_CERT",
    "UNABLE_TO_GET_ISSUER_CERT",
    "UNABLE_TO_GET_ISSUER_CERT_LOCALLY",
    "UNABLE_TO_VERIFY_LEAF_SIGNATURE",
    "CERT_UNTRUSTED",
    "ERR_TLS_CERT_ALTNAME_INVALID",
    "ERR_CERT_AUTHORITY_INVALID",
    "ERR_CERT_COMMON_NAME_INVALID",
];

pub type Listener = Arc<dyn Fn(&Value) + Send + Sync>;

/// `CentralAuthManagerOptions`.
pub struct Options {
    pub api_url: Option<String>,
    pub mobile_connect_api_url: Option<String>,
    pub storage_path: PathBuf,
    pub cipher: Arc<dyn SessionCipher>,
    pub transport: Arc<dyn Transport>,
    pub startup_retry_window: Duration,
    pub startup_request_timeout: Duration,
    pub startup_retry_delays: Vec<Duration>,
    pub sign_in_wait: Duration,
    pub confirm_session_at_start: bool,
}

impl Options {
    pub fn new(storage_path: PathBuf, cipher: Arc<dyn SessionCipher>, transport: Arc<dyn Transport>) -> Self {
        Self {
            api_url: None,
            mobile_connect_api_url: None,
            storage_path,
            cipher,
            transport,
            startup_retry_window: Duration::from_secs(30),
            startup_request_timeout: Duration::from_secs(3),
            startup_retry_delays: [250, 500, 1_000, 2_000].map(Duration::from_millis).to_vec(),
            sign_in_wait: COMPANY_SIGN_IN_WAIT,
            confirm_session_at_start: false,
        }
    }
}

/// `RequestInit`: the method, the headers and the body.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Init {
    pub method: &'static str,
    pub headers: Vec<(String, String)>,
    pub body: Option<Vec<u8>>,
}

impl Init {
    pub fn method(method: &'static str) -> Self {
        Self { method, headers: Vec::new(), body: None }
    }

    /// `{ method, headers: { "Content-Type": "application/json" }, body: JSON.stringify(body) }`.
    pub fn json(method: &'static str, body: &Value) -> Self {
        Self {
            method,
            headers: vec![("Content-Type".to_owned(), "application/json".to_owned())],
            body: Some(serde_json::to_vec(body).unwrap_or_default()),
        }
    }

    /// `new Headers(init).set(name, value)`.
    pub fn with_header(mut self, name: &str, value: &str) -> Self {
        self.headers.retain(|(existing, _)| !existing.eq_ignore_ascii_case(name));
        self.headers.push((name.to_owned(), value.to_owned()));
        self
    }
}

#[derive(Debug, Clone, PartialEq)]
struct StoredLink {
    host: HostBinding,
    token: String,
    created_at: f64,
}

impl StoredLink {
    fn to_value(&self) -> Value {
        json!({ "host": self.host.to_value(), "token": self.token, "createdAt": js::number(self.created_at) })
    }

    /// `restoreMobileConnectLink(value)`.
    fn restore(value: Option<&Value>) -> Option<Self> {
        let value = value?.as_object()?;
        let host = HostBinding::from_value(value.get("host")?)?;
        let token = value.get("token")?.as_str().filter(|token| LINK_TOKEN.is_match(token))?;
        let created_at = value.get("createdAt")?.as_f64().filter(|n| n.is_finite())?;
        Some(Self { host, token: token.to_owned(), created_at })
    }
}

/// A one-time result that several callers wait for (`Deferred`).
#[derive(Clone)]
struct Deferred<T: Clone>(Arc<watch::Sender<Option<T>>>);

impl<T: Clone> Deferred<T> {
    fn new() -> Self {
        Self(Arc::new(watch::channel(None).0))
    }

    fn done(&self, value: T) {
        self.0.send_if_modified(|slot| {
            if slot.is_some() {
                return false;
            }
            *slot = Some(value);
            true
        });
    }

    fn same(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }

    async fn wait(&self) -> T {
        let mut receiver = self.0.subscribe();
        match receiver.wait_for(Option::is_some).await {
            Ok(value) => value.clone().expect("checked"),
            Err(_) => unreachable!("the sender lives in self"),
        }
    }
}

#[derive(Clone)]
struct Cancel {
    id: u64,
    token: CancellationToken,
}

struct Shared {
    state: Value,
    state_version: u64,
    session_token: Option<String>,
    stored_session_token: Option<String>,
    session_user: Option<(String, Value)>,
    stored_user_json: Option<String>,
    team_host_tokens: Vec<(String, String)>,
    mobile_connect_link: Option<StoredLink>,
    session_account_id: Option<String>,
    initialization: Option<Deferred<Value>>,
    profile_refresh: Option<Deferred<Value>>,
    profile_refresh_generation: u64,
    company_sign_in_cancel: Option<Cancel>,
    company_sign_in_test_cancel: Option<Cancel>,
    unavailable_retry_timer: Option<(u64, AbortHandle)>,
    unavailable_retry_failures: usize,
    disposed: bool,
    api_url: String,
    mobile_connect_api_url: Option<String>,
    configured: bool,
    browser: Option<Arc<dyn SignInBrowser>>,
    remote_ticket_jwks: Option<Value>,
}

impl Shared {
    fn host_token(&self, host_id: &str) -> Option<String> {
        let key = host_id.to_lowercase();
        self.team_host_tokens.iter().find(|(id, _)| *id == key).map(|(_, token)| token.clone())
    }

    fn set_host_token(&mut self, host_id: &str, token: &str) {
        let key = host_id.to_lowercase();
        match self.team_host_tokens.iter_mut().find(|(id, _)| *id == key) {
            Some(entry) => entry.1 = token.to_owned(),
            None => self.team_host_tokens.push((key, token.to_owned())),
        }
    }

    fn forget_session(&mut self) {
        self.session_token = None;
        self.session_user = None;
        self.session_account_id = None;
        self.team_host_tokens.clear();
        self.mobile_connect_link = None;
    }

    fn mobile_api_url(&self) -> String {
        self.mobile_connect_api_url.clone().unwrap_or_else(|| self.api_url.clone())
    }

    fn status(&self) -> &str {
        self.state.get("status").and_then(Value::as_str).unwrap_or_default()
    }

    fn is_unavailable(&self) -> bool {
        self.status() == "error" && self.state.pointer("/issue/code").and_then(Value::as_str) == Some("auth_api_unavailable")
    }
}

struct Inner {
    storage_path: PathBuf,
    cipher: Arc<dyn SessionCipher>,
    transport: Arc<dyn Transport>,
    startup_retry_window: Duration,
    startup_request_timeout: Duration,
    startup_retry_delays: Vec<Duration>,
    sign_in_wait: Duration,
    confirm_session_at_start: bool,
    shared: Mutex<Shared>,
    session_writes: tokio::sync::Mutex<()>,
    listeners: Mutex<Vec<(u64, Listener)>>,
    emit: Mutex<()>,
    pending: AtomicUsize,
    idle: Notify,
    ids: AtomicU64,
}

thread_local! {
    static EMITTING: Cell<bool> = const { Cell::new(false) };
}

/// One running operation of the manager (`#owned`): `dispose` waits for all of them.
struct Owned(Arc<Inner>);

impl Drop for Owned {
    fn drop(&mut self) {
        if self.0.pending.fetch_sub(1, Ordering::SeqCst) == 1 {
            self.0.idle.notify_waiters();
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Stage {
    Read,
    Decrypt,
    Decode,
    Encrypt,
    Write,
}

impl Stage {
    fn name(self) -> &'static str {
        match self {
            Self::Read => "read",
            Self::Decrypt => "decrypt",
            Self::Decode => "decode",
            Self::Encrypt => "encrypt",
            Self::Write => "write",
        }
    }
}

/// A failure of the stored session file, with the stage and Node's error code for the log.
#[derive(Debug, Clone)]
struct StoreFailure {
    error: AuthError,
    code: Option<&'static str>,
    missing: bool,
}

impl StoreFailure {
    fn io(error: &std::io::Error, syscall: &str, path: &std::path::Path) -> Self {
        let (code, _) = crate::settings::errno_text(error);
        Self {
            error: AuthError::Message(crate::settings::node_fs_error(error, syscall, path)),
            code: Some(code),
            missing: error.kind() == std::io::ErrorKind::NotFound,
        }
    }

    fn other(error: AuthError) -> Self {
        Self { error, code: None, missing: false }
    }

    fn log(&self, message: &str, stage: Stage) {
        tracing::warn!(target: "central-auth", stage = stage.name(), error = error_name(&self.error), code = self.code, "{message}");
    }
}

fn error_name(error: &AuthError) -> &'static str {
    match error {
        AuthError::Fetch(_) => "TypeError",
        AuthError::Syntax(_) => "SyntaxError",
        AuthError::Timeout => "TimeoutError",
        AuthError::Zod(_) => "ZodError",
        AuthError::Api(_) => "AuthApiError",
        AuthError::NetworkBlocked(_) | AuthError::Message(_) | AuthError::Reported { .. } => "Error",
    }
}

/// `CentralAuthManager`. Cheap to clone.
#[derive(Clone)]
pub struct CentralAuth {
    inner: Arc<Inner>,
}

impl CentralAuth {
    pub fn new(options: Options) -> Self {
        let configured = options.api_url.is_some();
        let shared = Shared {
            state: json!({ "status": "loading" }),
            state_version: 0,
            session_token: None,
            stored_session_token: None,
            session_user: None,
            stored_user_json: None,
            team_host_tokens: Vec::new(),
            mobile_connect_link: None,
            session_account_id: None,
            initialization: None,
            profile_refresh: None,
            profile_refresh_generation: 0,
            company_sign_in_cancel: None,
            company_sign_in_test_cancel: None,
            unavailable_retry_timer: None,
            unavailable_retry_failures: 0,
            disposed: false,
            api_url: options.api_url.clone().unwrap_or_else(|| UNCONFIGURED_API_URL.to_owned()),
            mobile_connect_api_url: options.mobile_connect_api_url.clone(),
            configured,
            browser: None,
            remote_ticket_jwks: None,
        };
        Self {
            inner: Arc::new(Inner {
                storage_path: options.storage_path,
                cipher: options.cipher,
                transport: options.transport,
                startup_retry_window: options.startup_retry_window,
                startup_request_timeout: options.startup_request_timeout,
                startup_retry_delays: options.startup_retry_delays,
                sign_in_wait: options.sign_in_wait,
                confirm_session_at_start: options.confirm_session_at_start,
                shared: Mutex::new(shared),
                session_writes: tokio::sync::Mutex::new(()),
                listeners: Mutex::new(Vec::new()),
                emit: Mutex::new(()),
                pending: AtomicUsize::new(0),
                idle: Notify::new(),
                ids: AtomicU64::new(1),
            }),
        }
    }

    fn shared(&self) -> MutexGuard<'_, Shared> {
        self.inner.shared.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn owned(&self) -> Owned {
        self.inner.pending.fetch_add(1, Ordering::SeqCst);
        Owned(Arc::clone(&self.inner))
    }

    fn next_id(&self) -> u64 {
        self.inner.ids.fetch_add(1, Ordering::SeqCst)
    }

    /// Sets the browser of the sign-in pages (`companySignInBrowser`). Without one the sign-in answers
    /// `sign_in_unavailable`, like an Electron app without it.
    pub fn set_browser(&self, browser: Option<Arc<dyn SignInBrowser>>) {
        self.shared().browser = browser;
    }

    /// `on("changed", listener)`. Returns the id for [`CentralAuth::unsubscribe`].
    pub fn subscribe(&self, listener: Listener) -> u64 {
        let id = self.next_id();
        self.inner.listeners.lock().unwrap_or_else(PoisonError::into_inner).push((id, listener));
        id
    }

    pub fn unsubscribe(&self, id: u64) {
        self.inner.listeners.lock().unwrap_or_else(PoisonError::into_inner).retain(|(existing, _)| *existing != id);
    }

    pub fn is_configured(&self) -> bool {
        self.shared().configured
    }

    /// `getState()`.
    pub fn get_state(&self) -> Value {
        self.shared().state.clone()
    }

    pub fn has_session(&self) -> bool {
        self.shared().session_token.is_some()
    }

    pub fn can_persist_session(&self) -> bool {
        self.inner.cipher.can_persist()
    }

    /// `resolveApiUrl(path)`.
    pub fn resolve_api_url(&self, path: &str) -> Result<String, AuthError> {
        let base = self.shared().api_url.clone();
        js::resolve(path, &base).map(|url| url.to_string())
    }

    /// `getSignedInUser()`.
    pub fn get_signed_in_user(&self) -> Result<Value, AuthError> {
        let shared = self.shared();
        match (shared.status(), shared.state.get("user")) {
            ("signed_in", Some(user)) => Ok(user.clone()),
            _ => Err(ApiError::new(401, "unauthorized", texts::SIGN_IN_FIRST).into()),
        }
    }

    /// `hostSiteCredential(hostId)`.
    pub fn host_site_credential(&self, host_id: &str) -> Option<Value> {
        self.shared().host_token(host_id).map(|token| json!({ "hostId": host_id, "machineToken": token }))
    }

    /// `useHostCredential(hostId, machineToken)`.
    pub fn use_host_credential(&self, host_id: &str, machine_token: Option<&str>) {
        let mut shared = self.shared();
        match machine_token {
            Some(token) => shared.set_host_token(host_id, token),
            None => {
                let key = host_id.to_lowercase();
                shared.team_host_tokens.retain(|(id, _)| *id != key);
            }
        }
    }

    /// `#setState(state)`.
    fn set_state(&self, state: Value) -> Value {
        let reentrant = EMITTING.with(Cell::get);
        let _order = (!reentrant).then(|| self.inner.emit.lock().unwrap_or_else(PoisonError::into_inner));
        let write = {
            let mut shared = self.shared();
            let mut write = false;
            if state.get("status").and_then(Value::as_str) == Some("signed_in") {
                let user = state.get("user").cloned().unwrap_or(Value::Null);
                shared.session_account_id = user.get("id").and_then(Value::as_str).map(str::to_owned);
                if let Some(token) = shared.session_token.clone() {
                    let json_text = serde_json::to_string(&user).unwrap_or_default();
                    shared.session_user = Some((token, user));
                    write = shared.stored_user_json.as_deref() != Some(json_text.as_str()) && !shared.disposed;
                }
            }
            shared.state = state.clone();
            shared.state_version += 1;
            write
        };
        if write {
            let auth = self.clone();
            let owned = self.owned();
            tokio::spawn(async move {
                let _owned = owned;
                let cipher = Arc::clone(&auth.inner.cipher);
                if blocking(move || cipher.can_persist()).await {
                    let _ = auth.write_stored_session(false).await;
                }
            });
        }
        let listeners: Vec<Listener> =
            self.inner.listeners.lock().unwrap_or_else(PoisonError::into_inner).iter().map(|(_, l)| Arc::clone(l)).collect();
        EMITTING.with(|flag| flag.set(true));
        for listener in listeners {
            listener(&state);
        }
        EMITTING.with(|flag| flag.set(reentrant));
        state
    }

    fn resolve_user_avatar(&self, user: &Value) -> Value {
        let base = self.shared().api_url.clone();
        let mut user = user.clone();
        if let Some(object) = user.as_object_mut() {
            let resolved = match object.get("avatarUrl").and_then(Value::as_str).filter(|url| !url.is_empty()) {
                Some(url) => js::resolve(url, &base).map(|url| Value::String(url.to_string())).unwrap_or(Value::Null),
                None => Value::Null,
            };
            object.insert("avatarUrl".to_owned(), resolved);
        }
        user
    }

    /// `#requestEffect(path, init, decoder, timeoutMs)` through the transport of the manager (`notConfiguredGuard`,
    /// `detectBlockingNetwork`, `accountServiceFetch`).
    pub async fn request<T>(
        &self,
        path: &str,
        init: Init,
        timeout: Duration,
        decode: impl FnOnce(Value, &Response) -> Result<T, AuthError>,
    ) -> Result<T, AuthError> {
        let response = self.fetch(path, init, timeout).await?;
        if !response.ok() {
            return Err(api_error_from_response(&response).into());
        }
        let value = if response.status == 204 { Value::Null } else { js::parse_json_body(&response.body)? };
        decode(value, &response)
    }

    /// The transport call of a request: the response, or the error `fetch` throws.
    async fn fetch(&self, path: &str, init: Init, timeout: Duration) -> Result<Response, AuthError> {
        self.fetch_with(path, init, timeout, false).await
    }

    async fn fetch_with(&self, path: &str, init: Init, timeout: Duration, redirect_error: bool) -> Result<Response, AuthError> {
        let (base, configured) = {
            let shared = self.shared();
            (shared.api_url.clone(), shared.configured)
        };
        let url = js::resolve(path, &base)?;
        if !configured {
            return Err(AuthError::Fetch(None));
        }
        let mut request = Request::new(init.method, url, timeout);
        request.headers = init.headers;
        request.body = init.body;
        request.redirect_error = redirect_error;
        let blocked = || {
            let base = self.shared().api_url.clone();
            let host = url::Url::parse(&base)
                .map(|url| match (url.host_str(), url.port()) {
                    (Some(host), Some(port)) => format!("{host}:{port}"),
                    (Some(host), None) => host.to_owned(),
                    _ => String::new(),
                })
                .unwrap_or_default();
            AuthError::NetworkBlocked(texts::network_blocked(&host))
        };
        let response = match self.inner.transport.fetch(request).await {
            Ok(response) => response,
            Err(FetchError::Timeout) => return Err(AuthError::Timeout),
            Err(FetchError::Network(code)) => {
                if code.as_deref().is_some_and(|code| INTERCEPTED_TLS_CODES.contains(&code)) {
                    return Err(blocked());
                }
                return Err(AuthError::Fetch(code));
            }
        };
        if is_filter_page(&response) {
            return Err(blocked());
        }
        Ok(response)
    }

    /// `#authorizedRequestEffect(path, init, decoder, timeoutMs)`.
    pub async fn authorized_request<T>(
        &self,
        path: &str,
        init: Init,
        timeout: Option<Duration>,
        decode: impl FnOnce(Value, &Response) -> Result<T, AuthError>,
    ) -> Result<T, AuthError> {
        let token = self.shared().session_token.clone();
        let Some(token) = token else {
            return Err(ApiError::sign_in_required().into());
        };
        let init = init.with_header("Authorization", &format!("Bearer {token}"));
        let result = self.request(path, init, timeout.unwrap_or(DEFAULT_TIMEOUT), decode).await;
        if let Err(error) = &result
            && error.is_api_status(401)
            && path != "/v1/auth/logout"
        {
            self.end_revoked_session(&token, path == "/v1/me").await;
        }
        result
    }

    async fn authorized(&self, path: &str, init: Init, decode: fn(&Value) -> Decoded) -> Decoded {
        self.authorized_request(path, init, None, |value, _| decode(&value)).await
    }

    /// `requestAuthorized(path, init, decoder, timeoutMs)`: the decoded JSON answer (`null` when there is none).
    pub async fn request_authorized(&self, path: &str, init: Init, timeout: Option<Duration>) -> Result<Value, AuthError> {
        let _owned = self.owned();
        self.authorized_request(path, init, timeout, |value, _| Ok(value)).await
    }

    /// `downloadAuthorized(path, timeoutMs = 30_000)`.
    pub async fn download_authorized(&self, path: &str, timeout: Option<Duration>) -> Result<Vec<u8>, AuthError> {
        let _owned = self.owned();
        let token = self.shared().session_token.clone();
        let Some(token) = token else {
            return Err(ApiError::sign_in_required().into());
        };
        let init = Init::method("GET").with_header("Authorization", &format!("Bearer {token}"));
        let response = self.fetch(path, init, timeout.unwrap_or(Duration::from_secs(30))).await?;
        if !response.ok() {
            return Err(api_error_from_response(&response).into());
        }
        Ok(response.body)
    }

    /// `#endRevokedSession(sessionToken, confirmed)`: the service ended the session; this device signs out.
    async fn end_revoked_session(&self, token: &str, confirmed: bool) {
        if !confirmed {
            let init = Init::method("GET").with_header("Authorization", &format!("Bearer {token}"));
            let check = self.request("/v1/me", init, DEFAULT_TIMEOUT, |value, _| records::decode_user(&value)).await;
            match check {
                Err(error) if error.is_api_status(401) => {}
                _ => return,
            }
        }
        if self.shared().session_token.as_deref() != Some(token) {
            return;
        }
        tracing::warn!(target: "central-auth", "The account service ended the session. This device is signed out.");
        self.end_company_sign_in_test();
        if self.clear_stored_session().await.is_err() {
            return;
        }
        if self.shared().status() == "signed_in" {
            self.set_state(json!({ "status": "signed_out" }));
        }
    }

    /// `#startupRequestEffect`: transient failures are tried again within the start window; time when the process
    /// was blocked does not count.
    async fn startup_request<T>(
        &self,
        path: &str,
        token: Option<&str>,
        decode: impl Fn(&Value) -> Result<T, AuthError>,
    ) -> Result<T, AuthError> {
        let window = self.inner.startup_retry_window.as_secs_f64() * 1_000.0;
        let start = Instant::now();
        let elapsed = || start.elapsed().as_secs_f64() * 1_000.0;
        let mut deadline = window;
        let mut retry_index = 0;
        let mut last_failure: Option<AuthError> = None;
        loop {
            let remaining = deadline - elapsed();
            if remaining <= 0.0 {
                return Err(last_failure.unwrap_or_else(|| AuthError::message(texts::SERVICE_UNAVAILABLE)));
            }
            let timeout_ms = (self.inner.startup_request_timeout.as_secs_f64() * 1_000.0).min(remaining).max(1.0);
            let started = elapsed();
            let mut init = Init::method("GET");
            if let Some(token) = token {
                init = init.with_header("Authorization", &format!("Bearer {token}"));
            }
            let result = self.request(path, init, Duration::from_secs_f64(timeout_ms / 1_000.0), |value, _| decode(&value)).await;
            let error = match result {
                Ok(value) => return Ok(value),
                Err(error) => error,
            };
            deadline += (elapsed() - started - timeout_ms).max(0.0);
            if !is_transient_startup_error(&error) {
                return Err(error);
            }
            let delays = &self.inner.startup_retry_delays;
            let planned = delays.get(retry_index.min(delays.len().saturating_sub(1))).map_or(0.0, |d| d.as_secs_f64() * 1_000.0);
            let delay = planned.min((deadline - elapsed()).max(0.0));
            if delay <= 0.0 {
                return Err(error);
            }
            last_failure = Some(error);
            let slept = elapsed();
            tokio::time::sleep(Duration::from_secs_f64(delay / 1_000.0)).await;
            deadline += (elapsed() - slept - delay).max(0.0);
            retry_index += 1;
        }
    }

    /// `initialize()`: one run at a time; callers during a run get its result.
    pub async fn initialize(&self) -> Value {
        let (pending, running) = {
            let mut shared = self.shared();
            match shared.initialization.clone() {
                Some(running) => (running, true),
                None => {
                    let pending = Deferred::new();
                    shared.initialization = Some(pending.clone());
                    if let Some((_, timer)) = shared.unavailable_retry_timer.take() {
                        timer.abort();
                    }
                    (pending, false)
                }
            }
        };
        if running {
            return pending.wait().await;
        }
        let auth = self.clone();
        let owned = self.owned();
        let run = pending.clone();
        tokio::spawn(async move {
            let _owned = owned;
            let state = match auth.initialize_work().await {
                Ok(state) => {
                    auth.shared().unavailable_retry_failures = 0;
                    state
                }
                Err(error) => auth.set_initialization_error(error),
            };
            run.done(state);
            let mut shared = auth.shared();
            if shared.initialization.as_ref().is_some_and(|current| current.same(&run)) {
                shared.initialization = None;
            }
        });
        pending.wait().await
    }

    /// `retry()`.
    pub async fn retry(&self) -> Value {
        self.read_secret_storage_again().await;
        self.initialize().await
    }

    async fn read_secret_storage_again(&self) {
        let cipher = Arc::clone(&self.inner.cipher);
        blocking(move || cipher.read_again()).await;
    }

    async fn initialize_work(&self) -> Result<Value, AuthError> {
        if !self.shared().configured {
            return Ok(self.set_state(json!({ "status": "signed_out" })));
        }
        self.set_state(json!({ "status": "loading" }));
        let mut keyring_changed = false;
        let mut store_silent = false;
        let cipher = Arc::clone(&self.inner.cipher);
        if blocking(move || cipher.can_persist()).await {
            let mut stage = Stage::Read;
            if let Err(failure) = self.restore_from_file(&mut stage).await
                && !failure.missing
            {
                self.shared().forget_session();
                failure.log("The stored account session could not be restored.", stage);
                let cipher = Arc::clone(&self.inner.cipher);
                keyring_changed = stage == Stage::Decrypt && blocking(move || cipher.keyring_changed()).await;
            }
        } else {
            let cipher = Arc::clone(&self.inner.cipher);
            store_silent = blocking(move || cipher.store_silent()).await;
            tracing::warn!(target: "central-auth", "The stored account session was not read: secure storage is unavailable.");
        }
        let token = self.shared().session_token.clone();
        // Without a session the start does not wait for the service: the app works signed out, and the sign-in
        // reports an unreachable service. Every app has the built-in service, so an offline start must not wait.
        let Some(token) = token else {
            let state = if keyring_changed {
                json!({ "status": "signed_out", "reason": "keyring_changed" })
            } else if store_silent {
                json!({ "status": "signed_out", "reason": "secret_store_unanswered" })
            } else {
                json!({ "status": "signed_out" })
            };
            return Ok(self.set_state(state));
        };
        let stored_user = self.shared().session_user.as_ref().filter(|(owner, _)| *owner == token).map(|(_, user)| user.clone());
        if let (Some(user), false) = (stored_user, self.inner.confirm_session_at_start) {
            let state = self.set_state(json!({ "status": "signed_in", "user": user }));
            let auth = self.clone();
            let owned = self.owned();
            tokio::spawn(async move {
                let _owned = owned;
                auth.confirm_restored_session(&token).await;
            });
            return Ok(state);
        }
        match self.startup_request("/v1/me", Some(&token), records::decode_user).await {
            Ok(user) => {
                let user = self.resolve_user_avatar(&user);
                Ok(self.set_state(json!({ "status": "signed_in", "user": user })))
            }
            Err(error) if error.is_api_status(401) => {
                self.clear_stored_session().await?;
                Ok(self.set_state(json!({ "status": "signed_out" })))
            }
            Err(error) => Err(error),
        }
    }

    async fn restore_from_file(&self, stage: &mut Stage) -> Result<(), StoreFailure> {
        let path = self.inner.storage_path.clone();
        let bytes = tokio::fs::read(&path).await.map_err(|error| StoreFailure::io(&error, "open", &path))?;
        let encrypted = js::buffer_from_base64(&String::from_utf8_lossy(&bytes));
        *stage = Stage::Decrypt;
        let cipher = Arc::clone(&self.inner.cipher);
        let value = blocking(move || cipher.decrypt(&encrypted)).await.map_err(StoreFailure::other)?;
        *stage = Stage::Decode;
        let mut shared = self.shared();
        restore_stored_session(&mut shared, &value).map_err(StoreFailure::other)?;
        shared.stored_session_token = shared.session_token.clone();
        Ok(())
    }

    async fn confirm_restored_session(&self, token: &str) {
        let answer = self.startup_request("/v1/me", Some(token), records::decode_user).await;
        {
            let shared = self.shared();
            if shared.disposed || shared.session_token.as_deref() != Some(token) {
                return;
            }
        }
        let user = match answer {
            Ok(user) => user,
            Err(error) if error.is_api_status(401) => return self.end_revoked_session(token, true).await,
            Err(error) => {
                tracing::warn!(target: "central-auth", error = error_name(&error), "The account service did not confirm the stored session.");
                return;
            }
        };
        let current = {
            let shared = self.shared();
            if shared.status() != "signed_in" {
                return;
            }
            shared.state.get("user").cloned().unwrap_or(Value::Null)
        };
        let user = self.resolve_user_avatar(&user);
        if serde_json::to_string(&user).ok() != serde_json::to_string(&current).ok() {
            self.set_state(json!({ "status": "signed_in", "user": user }));
        }
    }

    /// `#setInitializationError(error)`.
    fn set_initialization_error(&self, error: AuthError) -> Value {
        if let AuthError::NetworkBlocked(text) = &error {
            self.schedule_unavailable_retry(None);
            return self.set_state(json!({ "status": "error", "issue": { "code": "auth_api_unavailable", "message": text } }));
        }
        if let AuthError::Api(api) = &error
            && api.status < 500
        {
            return self.set_state(json!({ "status": "error", "issue": auth_api_issue(api) }));
        }
        let (message, reference) = service_unavailable_text(&error);
        self.schedule_unavailable_retry(Some(&error));
        let mut issue = Map::new();
        issue.insert("code".to_owned(), json!("auth_api_unavailable"));
        issue.insert("message".to_owned(), json!(message));
        if let Some(reference) = reference {
            issue.insert("reference".to_owned(), json!(reference));
        }
        if let Some(seconds) = error.api().and_then(|api| api.retry_after_seconds) {
            issue.insert("retryAfterSeconds".to_owned(), js::number(seconds));
        }
        self.set_state(json!({ "status": "error", "issue": issue }))
    }

    fn cancel_unavailable_retry(&self) {
        if let Some((_, timer)) = self.shared().unavailable_retry_timer.take() {
            timer.abort();
        }
    }

    /// `#scheduleUnavailableRetry(error)`: 5 s, 10 s, 20 s, 30 s, then each 60 s (or the service's `Retry-After`, at
    /// most an hour), with a random part of +/- 25 %.
    fn schedule_unavailable_retry(&self, error: Option<&AuthError>) {
        self.cancel_unavailable_retry();
        let retry_after_ms = error
            .and_then(AuthError::api)
            .map_or(0.0, |api| api.retry_after_seconds.unwrap_or(0.0).min(MAX_UNAVAILABLE_RETRY_AFTER_SECONDS) * 1_000.0);
        let id = self.next_id();
        let mut shared = self.shared();
        if shared.disposed {
            return;
        }
        let index = shared.unavailable_retry_failures.min(UNAVAILABLE_RETRY_DELAYS_MS.len() - 1);
        let delay = UNAVAILABLE_RETRY_DELAYS_MS[index].max(retry_after_ms);
        shared.unavailable_retry_failures += 1;
        let jitter = 0.75 + rand::random::<f64>() * 0.5;
        let wait = Duration::from_millis((delay * jitter).round() as u64);
        let auth = self.clone();
        let task = tokio::spawn(async move {
            tokio::time::sleep(wait).await;
            auth.clear_retry_timer(id);
            let _owned = auth.owned();
            auth.unavailable_retry().await;
        });
        shared.unavailable_retry_timer = Some((id, task.abort_handle()));
    }

    fn clear_retry_timer(&self, id: u64) {
        let mut shared = self.shared();
        if shared.unavailable_retry_timer.as_ref().is_some_and(|(current, _)| *current == id) {
            shared.unavailable_retry_timer = None;
        }
    }

    async fn unavailable_retry(&self) {
        let blocked = |auth: &Self| {
            let shared = auth.shared();
            shared.disposed || shared.initialization.is_some() || !shared.is_unavailable()
        };
        if blocked(self) {
            return;
        }
        let token = self.shared().session_token.clone();
        let timeout = self.inner.startup_request_timeout;
        let probe = match token {
            Some(token) => {
                let init = Init::method("GET").with_header("Authorization", &format!("Bearer {token}"));
                self.request("/v1/me", init, timeout, |value, _| records::decode_user(&value).map(|_| ())).await
            }
            None => self.request("/health/live", Init::method("GET"), timeout, |value, _| records::decode_health(&value).map(|_| ())).await,
        };
        if blocked(self) {
            return;
        }
        if let Err(error) = probe
            && (matches!(error, AuthError::NetworkBlocked(_)) || is_transient_startup_error(&error))
        {
            self.schedule_unavailable_retry(Some(&error));
            return;
        }
        self.initialize().await;
    }

    /// `stopProfileRefresh()`.
    pub fn stop_profile_refresh(&self) {
        self.shared().profile_refresh_generation += 1;
    }

    /// `refreshProfile()`: the account's profile again from `/v1/me`; failures keep the state.
    pub async fn refresh_profile(&self) -> Value {
        let _owned = self.owned();
        let start = {
            let mut shared = self.shared();
            if let Some(running) = shared.profile_refresh.clone() {
                Err(Some(running))
            } else {
                match (shared.session_token.clone(), shared.status() == "signed_in") {
                    (Some(token), true) => {
                        let pending = Deferred::new();
                        shared.profile_refresh = Some(pending.clone());
                        let user = shared.state.get("user").cloned().unwrap_or(Value::Null);
                        Ok((pending, shared.state_version, token, shared.profile_refresh_generation, user))
                    }
                    _ => Err(None),
                }
            }
        };
        let (pending, version, token, generation, user) = match start {
            Ok(start) => start,
            Err(Some(running)) => return running.wait().await,
            Err(None) => return self.get_state(),
        };
        let state = self.refresh_profile_work(version, &token, generation, &user).await;
        self.shared().profile_refresh = None;
        pending.done(state.clone());
        state
    }

    async fn refresh_profile_work(&self, version: u64, token: &str, generation: u64, before: &Value) -> Value {
        let Ok(user) = self.authorized("/v1/me", Init::method("GET"), records::decode_user).await else {
            return self.get_state();
        };
        {
            let shared = self.shared();
            if shared.state_version != version
                || shared.session_token.as_deref() != Some(token)
                || generation != shared.profile_refresh_generation
            {
                return shared.state.clone();
            }
        }
        if user.get("id") != before.get("id") {
            return self.get_state();
        }
        let resolved = self.resolve_user_avatar(&user);
        let same = ["name", "email", "avatarUrl", "analyticsEnabled", "chatColor"].iter().all(|key| resolved.get(key) == before.get(key));
        if same {
            return self.get_state();
        }
        self.set_state(json!({ "status": "signed_in", "user": resolved }))
    }

    /// `setApiUrl(apiUrl)`: a new account service signs this device out.
    pub async fn set_api_url(&self, api_url: Option<&str>) -> Result<Value, AuthError> {
        let _owned = self.owned();
        let (changed, has_token) = {
            let shared = self.shared();
            let current = shared.configured.then(|| shared.api_url.clone());
            (api_url.map(str::to_owned) != current, shared.session_token.is_some())
        };
        if !changed {
            return Ok(self.get_state());
        }
        self.end_company_sign_in();
        self.cancel_unavailable_retry();
        self.stop_profile_refresh();
        if has_token {
            self.clear_stored_session().await?;
        }
        {
            let mut shared = self.shared();
            shared.configured = api_url.is_some();
            shared.api_url = api_url.unwrap_or(UNCONFIGURED_API_URL).to_owned();
            shared.mobile_connect_api_url = None;
        }
        Ok(self.set_state(json!({ "status": "signed_out" })))
    }

    fn end_company_sign_in(&self) {
        if let Some(cancel) = self.shared().company_sign_in_cancel.take() {
            cancel.token.cancel();
        }
    }

    fn end_company_sign_in_test(&self) {
        if let Some(cancel) = self.shared().company_sign_in_test_cancel.take() {
            cancel.token.cancel();
        }
    }

    fn sign_in_cancel_is(&self, id: u64) -> bool {
        self.shared().company_sign_in_cancel.as_ref().is_some_and(|cancel| cancel.id == id)
    }

    /// `signIn()`: the browser sign-in starts; the answer is the state at once.
    pub fn sign_in(&self) -> Value {
        self.sign_in_with(false)
    }

    /// `signIn({ createAccount })`: as `sign_in`. With `create_account` the sign-in page of a server that keeps its
    /// own accounts opens on its "create account" form. A server with an identity provider ignores it.
    pub fn sign_in_with(&self, create_account: bool) -> Value {
        self.end_company_sign_in();
        let (status, configured, browser) = {
            let shared = self.shared();
            (shared.status().to_owned(), shared.configured, shared.browser.clone())
        };
        if status == "signed_in" {
            return self.get_state();
        }
        if !configured {
            return self.set_state(json!({
                "status": "browser_sign_in",
                "issue": { "code": "account_service_not_configured", "message": texts::ACCOUNT_SERVICE_NOT_CONFIGURED },
            }));
        }
        let Some(browser) = browser else {
            return self.set_state(json!({
                "status": "browser_sign_in",
                "issue": { "code": "sign_in_unavailable", "message": texts::SIGN_IN_UNAVAILABLE },
            }));
        };
        let cancel = Cancel { id: self.next_id(), token: CancellationToken::new() };
        self.shared().company_sign_in_cancel = Some(cancel.clone());
        let state = self.set_state(json!({ "status": "browser_sign_in" }));
        let auth = self.clone();
        let owned = self.owned();
        tokio::spawn(async move {
            let _owned = owned;
            auth.run_browser_sign_in(browser, cancel, create_account).await;
        });
        state
    }

    /// `cancelSignIn()`.
    pub fn cancel_sign_in(&self) -> Value {
        self.end_company_sign_in();
        if self.shared().status() != "browser_sign_in" {
            return self.get_state();
        }
        self.set_state(json!({ "status": "signed_out" }))
    }

    pub async fn password_sign_in(&self, input: PasswordSignIn) -> Value {
        let _owned = self.owned();
        let (status, configured, api_url) = {
            let shared = self.shared();
            (shared.status().to_owned(), shared.configured, shared.api_url.clone())
        };
        if status == "signed_in" {
            return json!({ "ok": true, "state": self.get_state() });
        }
        if !configured {
            return password_problem("unavailable", None);
        }
        if crate::settings::normalize_url(&api_url).is_err() {
            return password_problem("https_required", None);
        }
        self.end_company_sign_in();
        if self.shared().status() == "browser_sign_in" {
            self.set_state(json!({ "status": "signed_out" }));
        }
        let path = if input.create_account { "/v1/auth/password/sign-up" } else { "/v1/auth/password/sign-in" };
        let mut body = json!({ "email": input.email, "password": input.password });
        if input.create_account
            && let Some(name) = input.name.as_deref().map(js::trim).filter(|name| !name.is_empty())
        {
            body["name"] = json!(name);
        }
        let answer = self
            .request(path, Init::json("POST", &body), DEFAULT_TIMEOUT, |value, _| records::decode_session(&value))
            .await;
        let session = match answer {
            Ok(session) => session,
            Err(error) => return password_failure(&error),
        };
        match self.apply_claimed_session(&session).await {
            Ok(_) => json!({ "ok": true, "state": self.get_state() }),
            Err(_) => password_problem("failed", None),
        }
    }

    async fn run_browser_sign_in(&self, browser: Arc<dyn SignInBrowser>, cancel: Cancel, create_account: bool) {
        let verifier = js::random_base64url(32);
        let challenge = {
            use base64::Engine;
            use sha2::Digest;
            base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(sha2::Sha256::digest(verifier.as_bytes()))
        };
        let signed_in: Result<(), SignInFailure> = async {
            let params = sign_in::await_company_sign_in(Some(browser), cancel.token.clone(), self.inner.sign_in_wait, |redirect_uri, state| {
                let mut body = json!({ "redirectUri": redirect_uri, "codeChallenge": challenge, "state": state });
                if create_account {
                    body["screen"] = json!("create-account");
                }
                async move {
                    self.request("/v1/auth/oidc/start", Init::json("POST", &body), DEFAULT_TIMEOUT, |value, _| {
                        records::decode_authorization_url(&value)
                    })
                    .await
                }
            })
            .await?;
            let Some(code) = params.get("code").filter(|code| !code.is_empty()) else {
                return Err(SignInFailure::Browser("sign_in_failed".to_owned()));
            };
            let body = json!({ "code": code, "codeVerifier": verifier });
            let session = self
                .request("/v1/auth/oidc/exchange", Init::json("POST", &body), DEFAULT_TIMEOUT, |value, _| records::decode_session(&value))
                .await
                .map_err(SignInFailure::Operation)?;
            if !self.sign_in_cancel_is(cancel.id) {
                let token = session["sessionToken"].as_str().unwrap_or_default();
                let init = Init::method("POST").with_header("Authorization", &format!("Bearer {token}"));
                let _ = self.request("/v1/auth/logout", init, DEFAULT_TIMEOUT, |value, _| records::decode_void(&value)).await;
                return Ok(());
            }
            self.shared().company_sign_in_cancel = None;
            self.apply_claimed_session(&session).await.map(|_| ()).map_err(SignInFailure::Operation)
        }
        .await;
        let Err(failure) = signed_in else { return };
        if !self.sign_in_cancel_is(cancel.id) {
            return;
        }
        if failure == SignInFailure::Browser("cancelled".to_owned()) {
            return;
        }
        self.shared().company_sign_in_cancel = None;
        self.set_state(json!({ "status": "browser_sign_in", "issue": browser_sign_in_issue(&failure) }));
    }

    /// `#applyClaimedSession(session)`: the new session is stored first; then the state is signed in.
    async fn apply_claimed_session(&self, session: &Value) -> Result<Value, AuthError> {
        let token = session["sessionToken"].as_str().unwrap_or_default().to_owned();
        let user_id = session.pointer("/user/id").and_then(Value::as_str).map(str::to_owned);
        self.read_secret_storage_again().await;
        let (previous_token, previous_link) = {
            let mut shared = self.shared();
            if shared.session_account_id.is_some() && shared.session_account_id != user_id {
                shared.team_host_tokens.clear();
            }
            let previous = (shared.session_token.take(), shared.mobile_connect_link.take());
            shared.session_token = Some(token);
            previous
        };
        if let Err(error) = self.write_stored_session(true).await {
            let mut shared = self.shared();
            shared.session_token = previous_token;
            shared.mobile_connect_link = previous_link;
            return Err(error);
        }
        let user = self.resolve_user_avatar(&session["user"]);
        self.set_state(json!({ "status": "signed_in", "user": user }));
        Ok(user)
    }

    /// `#writeStoredSession({ required })`: one write at a time; a write always runs to its end.
    async fn write_stored_session(&self, required: bool) -> Result<(), AuthError> {
        let auth = self.clone();
        tokio::spawn(async move {
            let _write = auth.inner.session_writes.lock().await;
            auth.write_stored_session_now(required).await
        })
        .await
        .unwrap_or_else(|error| Err(AuthError::Message(error.to_string())))
    }

    async fn write_stored_session_now(&self, required: bool) -> Result<(), AuthError> {
        let token = self.shared().session_token.clone();
        let Some(token) = token else { return Ok(()) };
        let path = self.inner.storage_path.clone();
        let cipher = Arc::clone(&self.inner.cipher);
        if !blocking(move || cipher.can_persist()).await {
            tracing::warn!(target: "central-auth", "The account session was not stored: secure storage is unavailable.");
            if !required {
                return self.remove_other_stored_session(&token).await;
            }
            remove_file(&path).await?;
            self.shared().stored_session_token = None;
            return Err(AuthError::message("The session could not be stored."));
        }
        let mut temporary = path.clone().into_os_string();
        temporary.push(format!(".{}.tmp", uuid::Uuid::new_v4()));
        let temporary = PathBuf::from(temporary);
        let (text, user_json) = {
            let shared = self.shared();
            let user = shared.session_user.as_ref().filter(|(owner, _)| *owner == token).map(|(_, user)| user.clone());
            let mut stored = Map::new();
            stored.insert("version".to_owned(), json!(2));
            stored.insert("sessionToken".to_owned(), json!(token));
            let tokens: Map<String, Value> = shared.team_host_tokens.iter().map(|(id, value)| (id.clone(), json!(value))).collect();
            stored.insert("teamHostTokens".to_owned(), Value::Object(tokens));
            if let Some(link) = &shared.mobile_connect_link {
                stored.insert("mobileConnectLink".to_owned(), link.to_value());
            }
            let user_json = user.as_ref().map(|user| serde_json::to_string(user).unwrap_or_default());
            if let Some(user) = user {
                stored.insert("user".to_owned(), user);
            }
            (Value::Object(stored).to_string(), user_json)
        };
        let mut stage = Stage::Encrypt;
        let written: Result<(), StoreFailure> = async {
            let cipher = Arc::clone(&self.inner.cipher);
            let sealed = blocking(move || cipher.encrypt(&text)).await.map_err(StoreFailure::other)?;
            let encoded = js::to_base64(&sealed);
            stage = Stage::Write;
            if let Some(parent) = path.parent() {
                tokio::fs::create_dir_all(parent).await.map_err(|error| StoreFailure::io(&error, "mkdir", parent))?;
            }
            write_private(&temporary, encoded.as_bytes()).await.map_err(|error| StoreFailure::io(&error, "open", &temporary))?;
            tokio::fs::rename(&temporary, &path).await.map_err(|error| StoreFailure::io(&error, "rename", &temporary))?;
            Ok(())
        }
        .await;
        let _ = tokio::fs::remove_file(&temporary).await;
        match written {
            Ok(()) => {
                let mut shared = self.shared();
                shared.stored_session_token = Some(token);
                shared.stored_user_json = user_json;
                Ok(())
            }
            Err(failure) => {
                failure.log("The account session was not stored.", stage);
                if required {
                    return Err(failure.error);
                }
                self.remove_other_stored_session(&token).await
            }
        }
    }

    async fn remove_other_stored_session(&self, token: &str) -> Result<(), AuthError> {
        if self.shared().stored_session_token.as_deref() == Some(token) {
            return Ok(());
        }
        remove_file(&self.inner.storage_path).await?;
        self.shared().stored_session_token = None;
        Ok(())
    }

    /// `#clearStoredSessionEffect()`.
    async fn clear_stored_session(&self) -> Result<(), AuthError> {
        self.shared().forget_session();
        let auth = self.clone();
        tokio::spawn(async move {
            let _write = auth.inner.session_writes.lock().await;
            remove_file(&auth.inner.storage_path).await
        })
        .await
        .unwrap_or_else(|error| Err(AuthError::Message(error.to_string())))?;
        let mut shared = self.shared();
        shared.stored_session_token = None;
        shared.stored_user_json = None;
        Ok(())
    }

    /// `logout()`.
    pub async fn logout(&self) -> Result<Value, AuthError> {
        let _owned = self.owned();
        self.end_company_sign_in();
        self.end_company_sign_in_test();
        if self.has_session() {
            let _ = self.authorized("/v1/auth/logout", Init::method("POST"), records::decode_void).await;
        }
        self.clear_stored_session().await?;
        Ok(self.set_state(json!({ "status": "signed_out" })))
    }

    fn signed_in_token(&self) -> Result<String, AuthError> {
        self.shared().session_token.clone().ok_or_else(|| ApiError::sign_in_required().into())
    }

    /// The new state with one field of the user from the answer, when the session and the state did not change.
    fn update_user_field(&self, token: &str, key: &str, value: Value) -> Value {
        let user = {
            let shared = self.shared();
            if shared.session_token.as_deref() != Some(token) || shared.status() != "signed_in" {
                return shared.state.clone();
            }
            let mut user = shared.state.get("user").cloned().unwrap_or(Value::Null);
            if let Some(object) = user.as_object_mut() {
                object.insert(key.to_owned(), value);
            }
            user
        };
        self.set_state(json!({ "status": "signed_in", "user": user }))
    }

    /// `updateAvatar(image)`: `null` removes the picture.
    pub async fn update_avatar(&self, image: Option<(String, Vec<u8>)>) -> Result<Value, AuthError> {
        let _owned = self.owned();
        let token = self.signed_in_token()?;
        let init = match image {
            Some((mime_type, bytes)) => Init { method: "PUT", headers: vec![("Content-Type".to_owned(), mime_type)], body: Some(bytes) },
            None => Init::method("DELETE"),
        };
        let user = self.authorized("/v1/me/avatar", init, records::decode_user).await?;
        let resolved = self.resolve_user_avatar(&user);
        Ok(self.update_user_field(&token, "avatarUrl", resolved["avatarUrl"].clone()))
    }

    /// `updateName(name)`.
    pub async fn update_name(&self, name: &str) -> Result<Value, AuthError> {
        let _owned = self.owned();
        let token = self.signed_in_token()?;
        let user = self.authorized("/v1/me/profile", Init::json("PATCH", &json!({ "name": name })), records::decode_user).await?;
        Ok(self.update_user_field(&token, "name", user["name"].clone()))
    }

    /// `updateChatColor(chatColor)`: a service without chat colors answers 404.
    pub async fn update_chat_color(&self, chat_color: Option<&str>) -> Result<Value, AuthError> {
        let _owned = self.owned();
        let token = self.signed_in_token()?;
        let user = self
            .authorized("/v1/me/chat-color", Init::json("PUT", &json!({ "chatColor": chat_color })), records::decode_user)
            .await
            .map_err(|error| {
                if error.is_api_status(404) {
                    ApiError::new(404, "chat_color_unavailable", texts::CHAT_COLOR_UNAVAILABLE).into()
                } else {
                    error
                }
            })?;
        Ok(self.update_user_field(&token, "chatColor", user.get("chatColor").cloned().unwrap_or(Value::Null)))
    }

    /// `createMobileConnect(host)`: a ticket for the QR code, with its end in this computer's clock.
    pub async fn create_mobile_connect(&self, host: &HostBinding) -> Result<Value, AuthError> {
        let _owned = self.owned();
        let requested_at = js::now_ms();
        let (ticket, expires_at, server_date) = self
            .authorized_request("/v1/mobile-auth/ticket", Init::json("POST", &json!({ "host": host.to_value() })), None, |value, response| {
                let ticket = records::decode_ticket(&value)?;
                Ok((ticket["ticket"].as_str().unwrap_or_default().to_owned(), ticket["expiresAt"].as_f64(), response.header("Date").map(str::to_owned)))
            })
            .await?;
        let received_at = js::now_ms();
        let expires_at = expires_at.unwrap_or(f64::NAN) - mobile_connect::server_clock_offset_ms(server_date.as_deref(), requested_at, received_at);
        if ticket.is_empty() || !expires_at.is_finite() || expires_at <= received_at {
            return Err(AuthError::message("The account service returned an invalid Mobile Connect ticket."));
        }
        let api = self.shared().mobile_api_url();
        Ok(json!({ "qrData": mobile_connect::create_url(&api, &ticket, Some(host))?, "expiresAt": js::number(expires_at) }))
    }

    /// `cancelMobileConnect(host)`.
    pub async fn cancel_mobile_connect(&self, host: Option<&HostBinding>) -> Result<(), AuthError> {
        let _owned = self.owned();
        let Some(host) = host else { return Ok(()) };
        let path = format!("/v1/mobile-auth/ticket?host={}", js::encode_uri_component(&host.host_id));
        self.authorized_request(&path, Init::method("DELETE"), None, |_, _| Ok(())).await
    }

    fn link_view(&self, stored: &StoredLink) -> Result<Value, AuthError> {
        let api = self.shared().mobile_api_url();
        Ok(json!({ "url": mobile_connect::create_url(&api, &stored.token, Some(&stored.host))?, "createdAt": js::number(stored.created_at) }))
    }

    /// `getMobileConnectLink(host)`.
    pub fn get_mobile_connect_link(&self, host: Option<&HostBinding>) -> Result<Value, AuthError> {
        let stored = {
            let shared = self.shared();
            match (&shared.mobile_connect_link, host) {
                (Some(stored), Some(host)) if shared.status() == "signed_in" && stored.host == *host => stored.clone(),
                _ => return Ok(Value::Null),
            }
        };
        self.link_view(&stored)
    }

    /// `createMobileConnectLink(host)`: a lasting link, kept in the stored session.
    pub async fn create_mobile_connect_link(&self, host: &HostBinding) -> Result<Value, AuthError> {
        let _owned = self.owned();
        let token_before = self.shared().session_token.clone();
        let (link, created_at) = self
            .authorized_request("/v1/mobile-auth/link", Init::json("POST", &json!({ "host": host.to_value() })), None, |value, _| {
                let link = records::decode_mobile_connect_link(&value)?;
                Ok((link["link"].as_str().unwrap_or_default().to_owned(), link["createdAt"].as_f64().unwrap_or(f64::NAN)))
            })
            .await?;
        if !LINK_TOKEN.is_match(&link) || !created_at.is_finite() {
            return Err(AuthError::message("The account service returned an invalid Mobile Connect link."));
        }
        let stored = StoredLink { host: host.clone(), token: link, created_at };
        let same_session = {
            let mut shared = self.shared();
            let same = shared.session_token == token_before;
            if same {
                shared.mobile_connect_link = Some(stored.clone());
            }
            same
        };
        if same_session {
            self.write_stored_session(false).await?;
        }
        self.link_view(&stored)
    }

    /// `revokeMobileConnectLink(host)`.
    pub async fn revoke_mobile_connect_link(&self, host: Option<&HostBinding>) -> Result<(), AuthError> {
        let _owned = self.owned();
        let stored_host = self.shared().mobile_connect_link.as_ref().map(|link| link.host.host_id.clone());
        let Some(host_id) = stored_host.or_else(|| host.map(|host| host.host_id.clone())) else { return Ok(()) };
        let path = format!("/v1/mobile-auth/link?host={}", js::encode_uri_component(&host_id));
        self.authorized_request(&path, Init::method("DELETE"), None, |_, _| Ok(())).await?;
        let removed = {
            let mut shared = self.shared();
            let ours = shared.mobile_connect_link.as_ref().is_some_and(|link| link.host.host_id == host_id);
            if ours {
                shared.mobile_connect_link = None;
            }
            ours
        };
        if removed {
            self.write_stored_session(false).await?;
        }
        Ok(())
    }

    /// `listMobileConnectedDevices(host)`.
    pub async fn list_mobile_connected_devices(&self, host: Option<&HostBinding>) -> Result<Value, AuthError> {
        let _owned = self.owned();
        let Some(host) = host else { return Ok(json!([])) };
        let path = format!("/v1/mobile-auth/devices?host={}", js::encode_uri_component(&host.host_id));
        self.authorized(&path, Init::method("GET"), records::decode_mobile_devices).await
    }

    /// `listAccountSessions()`.
    pub async fn list_account_sessions(&self) -> Result<Value, AuthError> {
        let _owned = self.owned();
        let list = self.authorized("/v1/mobile-auth/devices?includeDesktop=true", Init::method("GET"), records::decode_account_sessions).await?;
        Ok(list["sessions"].clone())
    }

    /// `revokeAccountSession(sessionId)`.
    pub async fn revoke_account_session(&self, session_id: &str) -> Result<(), AuthError> {
        let _owned = self.owned();
        let path = format!("/v1/mobile-auth/devices/{}?includeDesktop=true", js::encode_uri_component(session_id));
        self.authorized_request(&path, Init::method("DELETE"), None, |_, _| Ok(())).await
    }

    /// `revokeMobileConnectedDevice(sessionId)`.
    pub async fn revoke_mobile_connected_device(&self, session_id: &str) -> Result<(), AuthError> {
        let _owned = self.owned();
        let path = format!("/v1/mobile-auth/devices/{}", js::encode_uri_component(session_id));
        self.authorized_request(&path, Init::method("DELETE"), None, |_, _| Ok(())).await
    }

    /// `companySignInSettings(hostId)`.
    pub async fn company_sign_in_settings(&self, host_id: &str) -> Result<Value, AuthError> {
        let _owned = self.owned();
        self.authorized(&company_sign_in_path(host_id), Init::method("GET"), records::decode_company_sign_in_settings).await
    }

    /// `testCompanySignIn(hostId, input)`: the provider's page in the browser; the answer is the tested email.
    pub async fn test_company_sign_in(&self, host_id: &str, input: &Value) -> Result<Value, AuthError> {
        let _owned = self.owned();
        let browser = self.shared().browser.clone();
        let Some(browser) = browser else {
            return Err(company_sign_in_error("company_sign_in_unavailable").into());
        };
        self.end_company_sign_in_test();
        let cancel = Cancel { id: self.next_id(), token: CancellationToken::new() };
        self.shared().company_sign_in_test_cancel = Some(cancel.clone());
        let path = format!("{}/test", company_sign_in_path(host_id));
        let result = sign_in::await_company_sign_in(Some(browser), cancel.token.clone(), self.inner.sign_in_wait, |return_to, client_state| {
            let mut body = input.as_object().cloned().unwrap_or_default();
            body.insert("returnTo".to_owned(), json!(return_to));
            body.insert("clientState".to_owned(), json!(client_state));
            let path = path.clone();
            async move {
                self.authorized_request(&path, Init::json("POST", &Value::Object(body)), None, |value, _| records::decode_authorization_url(&value))
                    .await
            }
        })
        .await;
        {
            let mut shared = self.shared();
            if shared.company_sign_in_test_cancel.as_ref().is_some_and(|current| current.id == cancel.id) {
                shared.company_sign_in_test_cancel = None;
            }
        }
        let params: Params = result.map_err(|failure| match failure {
            SignInFailure::Browser(code) => company_sign_in_error(&code).into(),
            SignInFailure::Operation(error) => error,
        })?;
        match params.get("email").filter(|email| !email.is_empty()) {
            Some(email) if params.get("status") == Some("passed") => Ok(json!({ "email": email })),
            _ => Err(company_sign_in_error("company_sign_in_failed").into()),
        }
    }

    /// `cancelCompanySignInTest()`.
    pub fn cancel_company_sign_in_test(&self) {
        self.end_company_sign_in_test();
    }

    /// `setCompanySignInEnabled(hostId, enabled)`.
    pub async fn set_company_sign_in_enabled(&self, host_id: &str, enabled: bool) -> Result<Value, AuthError> {
        let _owned = self.owned();
        let path = company_sign_in_path(host_id);
        self.authorized(&path, Init::json("PUT", &json!({ "enabled": enabled })), records::decode_void).await?;
        self.authorized(&path, Init::method("GET"), records::decode_company_sign_in_settings).await
    }

    /// `removeCompanySignIn(hostId)`.
    pub async fn remove_company_sign_in(&self, host_id: &str) -> Result<Value, AuthError> {
        let _owned = self.owned();
        let path = company_sign_in_path(host_id);
        self.authorized(&path, Init::method("DELETE"), records::decode_void).await?;
        self.authorized(&path, Init::method("GET"), records::decode_company_sign_in_settings).await
    }

    /// `createCompanySignInScimToken(hostId)`.
    pub async fn create_company_sign_in_scim_token(&self, host_id: &str) -> Result<Value, AuthError> {
        let _owned = self.owned();
        let path = format!("{}/scim-token", company_sign_in_path(host_id));
        self.authorized(&path, Init::method("POST"), records::decode_scim_token).await
    }

    /// `revokeCompanySignInScimToken(hostId)`.
    pub async fn revoke_company_sign_in_scim_token(&self, host_id: &str) -> Result<Value, AuthError> {
        let _owned = self.owned();
        let path = company_sign_in_path(host_id);
        self.authorized(&format!("{path}/scim-token"), Init::method("DELETE"), records::decode_void).await?;
        self.authorized(&path, Init::method("GET"), records::decode_company_sign_in_settings).await
    }

    /// `incomingOwnerTransfers()`.
    pub async fn incoming_owner_transfers(&self) -> Result<Value, AuthError> {
        let _owned = self.owned();
        self.authorized("/v2/remote/owner-transfers/", Init::method("GET"), records::decode_incoming_owner_transfers).await
    }

    /// `acceptOwnerTransfer(transferId)`.
    pub async fn accept_owner_transfer(&self, transfer_id: &str) -> Result<Value, AuthError> {
        let _owned = self.owned();
        let path = format!("/v2/remote/owner-transfers/{}/accept", js::encode_uri_component(transfer_id));
        self.authorized(&path, Init::method("POST"), records::decode_accepted_owner_transfer).await
    }

    /// `declineOwnerTransfer(transferId)`.
    pub async fn decline_owner_transfer(&self, transfer_id: &str) -> Result<(), AuthError> {
        let _owned = self.owned();
        let path = format!("/v2/remote/owner-transfers/{}/decline", js::encode_uri_component(transfer_id));
        self.authorized(&path, Init::method("POST"), records::decode_void).await.map(|_| ())
    }

    /// `pendingOwnerTransfer(hostId)`.
    pub async fn pending_owner_transfer(&self, host_id: &str) -> Result<Value, AuthError> {
        let _owned = self.owned();
        let path = format!("/v2/remote/hosts/{}/owner-transfer", js::encode_uri_component(host_id));
        self.authorized(&path, Init::method("GET"), records::decode_pending_owner_transfer).await
    }

    /// `startOwnerTransfer(hostId, email)`.
    pub async fn start_owner_transfer(&self, host_id: &str, email: &str) -> Result<Value, AuthError> {
        let _owned = self.owned();
        let path = format!("/v2/remote/hosts/{}/owner-transfer", js::encode_uri_component(host_id));
        self.authorized(&path, Init::json("POST", &json!({ "email": email })), records::decode_owner_transfer).await
    }

    /// `cancelOwnerTransfer(hostId)`.
    pub async fn cancel_owner_transfer(&self, host_id: &str) -> Result<(), AuthError> {
        let _owned = self.owned();
        let path = format!("/v2/remote/hosts/{}/owner-transfer", js::encode_uri_component(host_id));
        self.authorized(&path, Init::method("DELETE"), records::decode_void).await.map(|_| ())
    }

    /// `#hostMachineToken(hostId)`.
    pub fn host_machine_token(&self, host_id: &str) -> Result<String, AuthError> {
        self.shared().host_token(host_id).ok_or_else(|| AuthError::message(texts::HOST_CREDENTIAL_UNAVAILABLE))
    }

    /// `#hostHeaders(hostId, init)`: the host id and its machine token as headers.
    pub fn with_host_headers(&self, host_id: &str, init: Init) -> Result<Init, AuthError> {
        let token = self.host_machine_token(host_id)?;
        Ok(init.with_header(HOST_ID_HEADER, host_id).with_header(HOST_TOKEN_HEADER, &token))
    }

    /// `createTeamAuthTicket(serverId)`.
    pub async fn create_team_auth_ticket(&self, server_id: &str) -> Result<String, AuthError> {
        let _owned = self.owned();
        let ticket = self.authorized("/v1/team-auth/ticket", Init::json("POST", &json!({ "serverId": server_id })), records::decode_ticket).await?;
        let text = ticket["ticket"].as_str().unwrap_or_default();
        if text.is_empty() || !ticket["expiresAt"].as_f64().is_some_and(f64::is_finite) {
            return Err(AuthError::message("The account service returned an invalid team ticket."));
        }
        Ok(text.to_owned())
    }

    /// `createServerClaim()`: a one-time claim of this account for a new server (`POST /v2/server-claims`).
    pub async fn create_server_claim(&self) -> Result<Value, AuthError> {
        let _owned = self.owned();
        let claim = self.authorized("/v2/server-claims", Init::method("POST"), records::decode_server_claim).await?;
        Ok(claim)
    }

    /// `redeemServerClaim(claim)`: the issue, or `null` when the claim signed this device in.
    pub async fn redeem_server_claim(&self, claim: &str) -> Value {
        let _owned = self.owned();
        let result = async {
            let session = self
                .request("/v2/server-claims/redeem", Init::json("POST", &json!({ "claim": claim })), DEFAULT_TIMEOUT, |value, _| {
                    records::decode_session(&value)
                })
                .await?;
            self.apply_claimed_session(&session).await
        }
        .await;
        match result {
            Ok(_) => Value::Null,
            Err(error) => central_auth_issue(&error, "server_claim_failed"),
        }
    }

    /// `dispose()`: timers and sign-ins end; the running operations and the last session write finish.
    pub async fn dispose(&self) {
        self.shared().disposed = true;
        self.cancel_unavailable_retry();
        self.stop_profile_refresh();
        self.end_company_sign_in();
        self.end_company_sign_in_test();
        loop {
            let idle = self.inner.idle.notified();
            tokio::pin!(idle);
            idle.as_mut().enable();
            if self.inner.pending.load(Ordering::SeqCst) == 0 {
                break;
            }
            idle.await;
        }
        drop(self.inner.session_writes.lock().await);
    }
}

/// `#restoreStoredSession(value)`: a bare token (the old format) or the version 2 JSON.
fn restore_stored_session(shared: &mut Shared, value: &str) -> Result<(), AuthError> {
    shared.session_user = None;
    shared.stored_user_json = None;
    if !js::trim_start(value).starts_with('{') {
        shared.session_token = Some(value.to_owned());
        shared.team_host_tokens.clear();
        shared.mobile_connect_link = None;
        return Ok(());
    }
    let stored = serde_json::from_str::<Value>(value).map_err(|_| AuthError::Syntax(crate::json_errors::v8_json_error(value)))?;
    let version_two = stored.get("version").and_then(Value::as_f64) == Some(2.0);
    let token = match stored.get("sessionToken").and_then(Value::as_str) {
        Some(token) if stored.is_object() && version_two => token.to_owned(),
        _ => return Err(AuthError::message("Invalid protected account session.")),
    };
    shared.session_token = Some(token.clone());
    shared.team_host_tokens.clear();
    if let Some(tokens) = stored.get("teamHostTokens").and_then(Value::as_object) {
        for (server_id, value) in tokens {
            let valid_id = server_id.len() == 36 && server_id.chars().all(|c| c.is_ascii_hexdigit() || c == '-');
            if let (true, Some(machine)) = (valid_id, value.as_str().filter(|t| LINK_TOKEN.is_match(t))) {
                shared.set_host_token(server_id, machine);
            }
        }
    }
    shared.mobile_connect_link = StoredLink::restore(stored.get("mobileConnectLink"));
    if let Ok(user) = records::decode_user(stored.get("user").unwrap_or(&Value::Null)) {
        shared.stored_user_json = serde_json::to_string(&user).ok();
        shared.session_user = Some((token, user));
    }
    Ok(())
}

/// `AuthApiError.fromResponseEffect(response)`.
pub fn api_error_from_response(response: &Response) -> ApiError {
    let retry_after = parse_retry_after_seconds(response.header("Retry-After"));
    let value = js::parse_json_body(&response.body).unwrap_or(Value::Null);
    let error = value.get("error").filter(|error| error.is_object() && value.is_object());
    let fields = error.and_then(|error| Some((error.get("code")?.as_str()?, error.get("message")?.as_str()?)));
    let mut api = match fields {
        Some((code, message)) => {
            let message = if code == "remote_permission_denied" { texts::REMOTE_ACCESS_DENIED } else { message };
            let mut api = ApiError::new(response.status, code, message);
            api.reference = error.and_then(|error| error.get("reference")).and_then(Value::as_str).filter(|r| js::safe_reference(r)).map(str::to_owned);
            api
        }
        None => ApiError::new(response.status, "auth_api_error", texts::SERVICE_ERROR),
    };
    api.retry_after_seconds = retry_after;
    api
}

/// `parseRetryAfterSeconds(value)`: whole seconds, or an HTTP date.
fn parse_retry_after_seconds(value: Option<&str>) -> Option<f64> {
    let trimmed = js::trim(value?);
    if !trimmed.is_empty() && trimmed.bytes().all(|b| b.is_ascii_digit()) {
        let seconds: f64 = trimmed.parse().ok()?;
        return (seconds > 0.0).then_some(seconds);
    }
    let retry_at = js::parse_http_date(trimmed);
    if !retry_at.is_finite() {
        return None;
    }
    let seconds = ((retry_at - js::now_ms()) / 1_000.0).ceil();
    (seconds > 0.0).then_some(seconds)
}

fn is_filter_page(response: &Response) -> bool {
    FILTER_PAGE_STATUSES.contains(&response.status)
        && !response.has_header("cf-ray")
        && response.header("content-type").is_some_and(|value| value.to_lowercase().starts_with("text/html"))
}

/// `isTransientStartupError(error)`.
fn is_transient_startup_error(error: &AuthError) -> bool {
    match error {
        AuthError::NetworkBlocked(_) => false,
        AuthError::Api(api) => api.status >= 500,
        _ => true,
    }
}

fn company_sign_in_path(host_id: &str) -> String {
    format!("/v2/remote/hosts/{}/company-sign-in", js::encode_uri_component(host_id))
}

/// `companySignInError(code)`.
fn company_sign_in_error(code: &str) -> ApiError {
    ApiError::new(400, code, texts::company_sign_in_error(code))
}

/// `browserSignInIssue(failure)`.
fn browser_sign_in_issue(failure: &SignInFailure) -> Value {
    match failure {
        SignInFailure::Browser(code) => auth_api_issue(&ApiError::new(400, code, texts::browser_sign_in_error(code))),
        SignInFailure::Operation(error) => central_auth_issue(error, "sign_in_failed"),
    }
}

pub struct PasswordSignIn {
    pub email: String,
    pub password: String,
    pub name: Option<String>,
    pub create_account: bool,
}

const PASSWORD_PROBLEMS: &[&str] = &[
    "wrong_password",
    "email_invalid",
    "email_taken",
    "password_short",
    "password_long",
    "name_invalid",
    "sign_up_closed",
    "rate_limited",
    "account_disabled",
    "https_required",
];

fn password_problem(problem: &str, retry_after_seconds: Option<f64>) -> Value {
    let mut answer = json!({ "ok": false, "problem": problem });
    if let Some(seconds) = retry_after_seconds.filter(|seconds| seconds.is_finite() && *seconds > 0.0) {
        answer["retryAfterSeconds"] = json!(seconds);
    }
    answer
}

fn password_failure(error: &AuthError) -> Value {
    match error {
        AuthError::Api(api) if PASSWORD_PROBLEMS.contains(&api.code.as_str()) => {
            password_problem(&api.code, api.retry_after_seconds)
        }
        AuthError::Api(api) if api.status == 404 => password_problem("unavailable", None),
        AuthError::Api(api) if api.status == 429 => password_problem("rate_limited", api.retry_after_seconds),
        AuthError::Api(api) if api.status >= 500 => password_problem("unreachable", None),
        AuthError::Fetch(_) | AuthError::Timeout | AuthError::NetworkBlocked(_) => password_problem("unreachable", None),
        _ => password_problem("failed", None),
    }
}

async fn blocking<T: Send + 'static>(work: impl FnOnce() -> T + Send + 'static) -> T {
    match tokio::task::spawn_blocking(work).await {
        Ok(value) => value,
        Err(error) => std::panic::resume_unwind(error.into_panic()),
    }
}

/// `rm(path, { force: true })`.
async fn remove_file(path: &std::path::Path) -> Result<(), AuthError> {
    match tokio::fs::remove_file(path).await {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(AuthError::Message(crate::settings::node_fs_error(&error, "rm", path))),
    }
}

/// `writeFile(path, data, { mode: 0o600 })` then `chmod(path, 0o600)`.
async fn write_private(path: &std::path::Path, data: &[u8]) -> std::io::Result<()> {
    let path = path.to_path_buf();
    let data = data.to_vec();
    blocking(move || {
        use std::io::Write;
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create(true).truncate(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut file = options.open(&path)?;
        file.write_all(&data)?;
        drop(file);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600))?;
        }
        Ok(())
    })
    .await
}
