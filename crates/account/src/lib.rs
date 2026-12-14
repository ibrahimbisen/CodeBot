//! The account of the app (`central-auth-manager.ts`, `account-service-settings.ts`, `account-service-access.ts`,
//! `company-sign-in-browser.ts`, `loopback-callback-server.ts`, `mobile-connect-host.ts` and
//! `ipc/account-handlers.ts`): the sign-in to the account service, the stored session, the account's profile and
//! the `auth:*` app channels.
//!
//! - [`Account::new`] makes the account of an app data folder; [`Account::start`] runs Electron's start
//!   (`centralAuth.initialize()`); [`Account::stop`] is the teardown (`centralAuth.dispose()`).
//! - [`rpc::register`] answers [`RENDERER_METHODS`] and sends [`RENDERER_EVENTS`].
//! - Other services use [`Account::central_auth`] (`CentralAuthManager`) and [`CentralAuth::subscribe`].
pub mod central_auth;
pub mod cipher;
pub mod errors;
pub mod http;
pub mod inputs;
pub mod js;
pub mod json_errors;
pub mod mobile_connect;
pub mod ports;
pub mod profile_refresh;
pub mod records;
pub mod remote_records;
pub mod remote_ticket;
pub mod rpc;
pub mod service;
pub mod service_check;
pub mod settings;
pub mod sign_in;
pub mod texts;

use std::path::PathBuf;
use std::sync::{Arc, Mutex, OnceLock, PoisonError};

use async_trait::async_trait;
use codebot_bridge::server::{Call, EventSink, Registry};
use serde_json::Value;
use tokio::sync::mpsc;

pub use central_auth::{CentralAuth, Init, Options, RelayCaller};
pub use errors::{ApiError, AuthError};
pub use rpc::{RENDERER_EVENTS, RENDERER_METHODS};

use crate::cipher::{AppSessionCipher, SessionCipher};
use crate::http::{HttpTransport, Transport};
use crate::ports::{AccountHost, NoHost, SignInBrowser};
use crate::settings::SettingsStore;

/// `CODEBOT_E2E_SIGN_IN_PAGE_FILE`: in a build that is not packaged the sign-in page address goes to this file, not
/// to the browser.
pub const SIGN_IN_PAGE_FILE_VARIABLE: &str = "CODEBOT_E2E_SIGN_IN_PAGE_FILE";

/// The value of [`SIGN_IN_PAGE_FILE_VARIABLE`] once [`take_sign_in_page_file`] took it out of the environment.
static TAKEN_SIGN_IN_PAGE_FILE: OnceLock<Option<PathBuf>> = OnceLock::new();

/// Electron's `signInPageOpener`: reads [`SIGN_IN_PAGE_FILE_VARIABLE`] and deletes it from the environment, so that
/// child processes (agents, tools, local servers) do not get it. [`AccountConfig::from_env`] then uses the value taken
/// here. The app's `main()` calls it while the process has one thread (changing the environment is not sound once
/// other threads may read it); without that call (the sidecar, tests) the variable is read and stays.
#[allow(unsafe_code)]
pub fn take_sign_in_page_file() {
    let value = std::env::var_os(SIGN_IN_PAGE_FILE_VARIABLE);
    if value.is_some() {
        // SAFETY: called from `main()` before any other thread starts (see above), so nothing reads the environment
        // at the same time.
        unsafe { std::env::remove_var(SIGN_IN_PAGE_FILE_VARIABLE) };
    }
    let _ = TAKEN_SIGN_IN_PAGE_FILE.set(value.filter(|v| !v.is_empty()).map(PathBuf::from));
}

fn sign_in_page_file_from_env() -> Option<PathBuf> {
    match TAKEN_SIGN_IN_PAGE_FILE.get() {
        Some(taken) => taken.clone(),
        None => std::env::var_os(SIGN_IN_PAGE_FILE_VARIABLE).filter(|v| !v.is_empty()).map(PathBuf::from),
    }
}

/// What [`Account::new`] needs.
pub struct AccountConfig {
    /// `app.getPath("userData")`.
    pub user_data: PathBuf,
    /// `CODEBOT_AUTH_API_URL`.
    pub environment_url: Option<String>,
    /// `CODEBOT_E2E_SIGN_IN_PAGE_FILE` when the app is not packaged (`signInPageOpener`).
    pub sign_in_page_file: Option<PathBuf>,
    /// The cipher of the stored session; `None`: the app's secret storage (`secret-storage.key` and the system key).
    pub cipher: Option<Arc<dyn SessionCipher>>,
    /// The network; `None`: HTTPS with the system's trust store.
    pub transport: Option<Arc<dyn Transport>>,
}

impl AccountConfig {
    pub fn new(user_data: PathBuf) -> Self {
        Self { user_data, environment_url: None, sign_in_page_file: None, cipher: None, transport: None }
    }

    /// The settings from the environment, as Electron reads them: `CODEBOT_AUTH_API_URL`, and
    /// `CODEBOT_E2E_SIGN_IN_PAGE_FILE` only when the app is not packaged.
    pub fn from_env(user_data: PathBuf, packaged: bool) -> Self {
        let mut config = Self::new(user_data);
        config.environment_url = std::env::var(settings::ENVIRONMENT_VARIABLE).ok();
        if !packaged {
            config.sign_in_page_file = sign_in_page_file_from_env();
        }
        config
    }
}

/// The sign-in browser: the test file, or the opener that the shell sets.
struct Browser {
    opener: Mutex<Option<Arc<dyn SignInBrowser>>>,
    page_file: Option<PathBuf>,
}

#[async_trait]
impl SignInBrowser for Browser {
    async fn open(&self, url: &str) -> Result<(), String> {
        if let Some(file) = &self.page_file {
            return tokio::fs::write(file, url).await.map_err(|error| error.to_string());
        }
        let opener = self.opener.lock().unwrap_or_else(PoisonError::into_inner).clone();
        match opener {
            Some(opener) => opener.open(url).await,
            None => Err(texts::APP_NOT_READY.to_owned()),
        }
    }
}

/// Sends an app event to the renderer windows (the core's `channels::Context::emit`).
pub type Emitter = Arc<dyn Fn(&str, Value) + Send + Sync>;

/// The account of the app: the settings store, the manager, the host port and the event sink of the renderer.
pub struct Account {
    settings: SettingsStore,
    transport: Arc<dyn Transport>,
    central_auth: CentralAuth,
    browser: Arc<Browser>,
    host: Mutex<Arc<dyn AccountHost>>,
    refresh_servers: Mutex<Option<Arc<dyn Fn() + Send + Sync>>>,
    emitter: Arc<Mutex<Option<Emitter>>>,
    sink: Arc<Mutex<Option<EventSink>>>,
    events: mpsc::UnboundedSender<(&'static str, Value)>,
    listener: u64,
    profile_refresh: profile_refresh::ProfileRefresh,
}

impl Account {
    /// Must be called inside a tokio runtime.
    pub fn new(config: AccountConfig) -> Arc<Self> {
        let settings = SettingsStore::in_folder(&config.user_data, config.environment_url.as_deref());
        let api_url = settings.url().unwrap_or_else(|error| {
            tracing::warn!(target: "central-auth", "{error}");
            None
        });
        let cipher = config.cipher.unwrap_or_else(|| Arc::new(AppSessionCipher::new(&config.user_data)));
        let transport = config.transport.unwrap_or_else(|| Arc::new(HttpTransport::new()));
        let mut options =
            Options::new(config.user_data.join(central_auth::CENTRAL_AUTH_FILE), cipher, Arc::clone(&transport));
        options.api_url = api_url;
        let central_auth = CentralAuth::new(options);
        let browser = Arc::new(Browser { opener: Mutex::new(None), page_file: config.sign_in_page_file });
        central_auth.set_browser(Some(Arc::clone(&browser) as Arc<dyn SignInBrowser>));
        let sink: Arc<Mutex<Option<EventSink>>> = Arc::default();
        let (events, mut queue) = mpsc::unbounded_channel::<(&'static str, Value)>();
        let target = Arc::clone(&sink);
        tokio::spawn(async move {
            while let Some((event, value)) = queue.recv().await {
                let sink = target.lock().unwrap_or_else(PoisonError::into_inner).clone();
                if let Some(sink) = sink {
                    sink.emit(event, value).await;
                }
            }
        });
        let emitter: Arc<Mutex<Option<Emitter>>> = Arc::default();
        let direct = Arc::clone(&emitter);
        let forward = events.clone();
        let listener = central_auth.subscribe(Arc::new(move |state: &Value| {
            let emit = direct.lock().unwrap_or_else(PoisonError::into_inner).clone();
            match emit {
                Some(emit) => emit(rpc::AUTH_EVENT, state.clone()),
                None => {
                    let _ = forward.send((rpc::AUTH_EVENT, state.clone()));
                }
            }
        }));
        let profile_refresh = profile_refresh::ProfileRefresh::new(central_auth.clone());
        Arc::new(Self {
            profile_refresh,
            settings,
            transport,
            central_auth,
            browser,
            host: Mutex::new(Arc::new(NoHost)),
            refresh_servers: Mutex::new(None),
            emitter,
            sink,
            events,
            listener,
        })
    }

    /// Electron's start: `centralAuth.initialize()` in the background.
    pub fn start(&self) {
        let auth = self.central_auth.clone();
        tokio::spawn(async move {
            auth.initialize().await;
        });
    }

    /// The teardown (`TEARDOWN_ORDER.centralAuth`: `centralAuth.dispose()`).
    pub async fn stop(&self) {
        self.central_auth.unsubscribe(self.listener);
        self.central_auth.dispose().await;
    }

    pub fn central_auth(&self) -> &CentralAuth {
        &self.central_auth
    }

    /// The profile refresh while the main window has the focus (`mainWindow.on("focus" | "blur")`).
    pub fn profile_refresh(&self) -> &profile_refresh::ProfileRefresh {
        &self.profile_refresh
    }

    pub fn transport(&self) -> &Arc<dyn Transport> {
        &self.transport
    }

    pub fn settings(&self) -> &SettingsStore {
        &self.settings
    }

    /// The host service (SRV2). Until it is set the host is not configured and has no server.
    pub fn set_host(&self, host: Arc<dyn AccountHost>) {
        *self.host.lock().unwrap_or_else(PoisonError::into_inner) = host;
    }

    pub fn host(&self) -> Arc<dyn AccountHost> {
        Arc::clone(&self.host.lock().unwrap_or_else(PoisonError::into_inner))
    }

    /// The browser of the sign-in pages (Electron `shell.openExternal`).
    pub fn set_opener(&self, opener: Arc<dyn SignInBrowser>) {
        *self.browser.opener.lock().unwrap_or_else(PoisonError::into_inner) = Some(opener);
    }

    /// `refreshServers()` after an accepted ownership transfer (SRV1).
    pub fn set_refresh_servers(&self, refresh: Arc<dyn Fn() + Send + Sync>) {
        *self.refresh_servers.lock().unwrap_or_else(PoisonError::into_inner) = Some(refresh);
    }

    fn refresh_servers(&self) {
        let refresh = self.refresh_servers.lock().unwrap_or_else(PoisonError::into_inner).clone();
        if let Some(refresh) = refresh {
            refresh();
        }
    }

    /// Where the events go: the renderer windows. Without it they go to the event sink of the newest call.
    pub fn set_emitter(&self, emit: Emitter) {
        *self.emitter.lock().unwrap_or_else(PoisonError::into_inner) = Some(emit);
    }

    /// `forwardOwnerTransfersChanged()`: the renderer reads the ownership transfers again.
    pub fn owner_transfers_changed(&self) {
        let emit = self.emitter.lock().unwrap_or_else(PoisonError::into_inner).clone();
        match emit {
            Some(emit) => emit(rpc::OWNER_TRANSFERS_CHANGED_EVENT, Value::Null),
            None => {
                let _ = self.events.send((rpc::OWNER_TRANSFERS_CHANGED_EVENT, Value::Null));
            }
        }
    }

    fn remember(&self, call: &Call) {
        *self.sink.lock().unwrap_or_else(PoisonError::into_inner) = Some(call.events.clone());
    }
}

/// [`rpc::register`].
pub fn register(registry: &mut Registry, account: &Arc<Account>) {
    rpc::register(registry, account);
}
