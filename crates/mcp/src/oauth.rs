//! `src/backend/mcp-oauth-provider.ts`, `src/main/mcp-oauth-store.ts` and `src/main/mcp-oauth-redirect-server.ts`: the
//! OAuth sign-in of the web MCP servers.
//!
//! - The sign-in finds the authorization server (protected resource metadata, then authorization server metadata),
//!   registers CodeBot as a native app when the server has no stored app for it (dynamic client registration), and
//!   opens the authorization page (PKCE S256 and a random `state`) with the caller's opener: the browser of the
//!   computer, or a private tab of the host for a sign-in that a peer starts.
//! - The authorization page sends the code to the listener on `127.0.0.1` (port 28417 when it is free), path
//!   `/mcp-auth` or `/callback`. A pasted callback address also gives the code ([`McpOAuth::receive_sign_in_address`]).
//! - The code goes to the token endpoint. The tokens are kept in `codebot-mcp-oauth-v1.json` of the data folder, each
//!   record encrypted with the app's secret cipher (the format of the Electron app, so both read the same file).
//! - [`McpOAuth::access_token`] refreshes a token that expires in 60 seconds or less.
//!
//! A saved sign-in app, a built-in client or the client metadata document replaces the registration when it applies.
//! Without the listener the redirect is `codebot://mcp-auth`. Sign-out and forget revoke the tokens in the background.
//!
//! The agents reach a signed-in server through the sign-in proxy ([`crate::oauth_proxy`]), never with the token.
//!
//! The tokens, the codes, the verifiers and the client secrets are never logged. Each one goes to the process
//! redaction list when it is first seen.
use crate::fetch::{FetchRequest, FetchResponse, SharedFetch};
use crate::http::{AuthCall, HttpAuth, fetch_within_origin};
use crate::oauth_discovery::{
    discover_authorization_server, discover_protected_resource, is_protected_resource_metadata,
    names_authorization_server,
};
use crate::probe::{MCP_TOKEN_TIMEOUT, McpSignIn, ProbeOAuth, TokenSource, mcp_oauth_account_key, normalize_resource};
use crate::texts::text;
use crate::{BoxFuture, Code, Failure};
use base64::Engine as _;
use serde_json::{Map, Value, json};
use std::collections::{BTreeMap, HashMap};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::sync::{oneshot, watch};

/// `MCP_OAUTH_FILE` of `application-services.ts`.
pub const MCP_OAUTH_FILE: &str = "codebot-mcp-oauth-v1.json";
/// `MCP_OAUTH_REDIRECT_PORT`.
pub const MCP_OAUTH_REDIRECT_PORT: u16 = 28_417;
/// `MCP_OAUTH_REDIRECT_PATH`.
const REDIRECT_PATH: &str = "/mcp-auth";
/// `MCP_OAUTH_CALLBACK_PATH`.
const CALLBACK_PATH: &str = "/callback";
/// `MCP_SIGN_IN_TIMEOUT_MS` (`ipc-mcp-servers.ts`).
pub const MCP_SIGN_IN_TIMEOUT: Duration = Duration::from_secs(5 * 60);
/// `TOKEN_REFRESH_MARGIN_MS`.
const TOKEN_REFRESH_MARGIN_MS: i64 = 60_000;
/// `MAX_ENVELOPE_BYTES`.
const MAX_FILE_BYTES: usize = 256 * 1024;
/// `MCP_CLIENT_NAME`.
const CLIENT_NAME: &str = "CodeBot";
/// How long the redirect page waits for the code exchange before it answers.
const EXCHANGE_WAIT: Duration = Duration::from_secs(30);
const HEADER_LIMIT: usize = 16 * 1024;
pub const MCP_OAUTH_DEEP_LINK: &str = "codebot://mcp-auth";
const REVOCATION_TIMEOUT: Duration = Duration::from_secs(5);
/// `MAX_NEEDED_SCOPE_LENGTH`.
const MAX_NEEDED_SCOPE_LENGTH: usize = 1_024;

/// `McpRefreshOutcome`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RefreshOutcome {
    Refreshed,
    Kept,
    Unusable,
    Lost,
}

/// `McpSignInOffer`: whether a web server that has no sign-in yet can be signed in to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SignInOffer {
    None,
    Offered,
    /// The server takes sign-ins, but no app of CodeBot is registered and it registers none (a sign-in app is needed).
    Refused,
}

impl SignInOffer {
    pub fn as_str(self) -> &'static str {
        match self {
            SignInOffer::None => "none",
            SignInOffer::Offered => "offered",
            SignInOffer::Refused => "refused",
        }
    }
}

fn client_metadata_url() -> String {
    std::env::var("CODEBOT_MCP_CLIENT_METADATA_URL")
        .ok()
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| "https://mcp-oauth.codebot.invalid/oauth/mcp-client.json".to_owned())
}

fn relay_url() -> String {
    std::env::var("CODEBOT_MCP_OAUTH_RELAY_URL")
        .ok()
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| "https://mcp-oauth.codebot.invalid/oauth/mcp-callback".to_owned())
}

struct BuiltInClient {
    resource: &'static str,
    issuer: &'static str,
    client_id: &'static str,
}

const BUILT_IN_CLIENTS: &[BuiltInClient] = &[BuiltInClient {
    resource: "https://mcp.facebook.com/ads",
    issuer: "https://www.facebook.com/ads",
    client_id: "1479376854168579",
}];

fn built_in_resource_key(url: &str) -> Option<String> {
    let resource = normalize_resource(url)?;
    let parsed = url::Url::parse(&resource).ok()?;
    Some(format!("{}{}", parsed.origin().ascii_serialization(), parsed.path().trim_end_matches('/')))
}

fn built_in_clients(resource: &str) -> Vec<&'static BuiltInClient> {
    let Some(key) = built_in_resource_key(resource) else { return Vec::new() };
    BUILT_IN_CLIENTS.iter().filter(|client| built_in_resource_key(client.resource).as_deref() == Some(key.as_str())).collect()
}

fn built_in_client(resource: &str, issuer: Option<&str>) -> Option<&'static BuiltInClient> {
    let issuer = issuer?;
    built_in_clients(resource).into_iter().find(|client| issuers_match(client.issuer, issuer))
}

fn built_in_information(client: &BuiltInClient) -> Map<String, Value> {
    let mut information = Map::new();
    information.insert("client_id".to_owned(), json!(client.client_id));
    information.insert("redirect_uris".to_owned(), json!([relay_url()]));
    information.insert("token_endpoint_auth_method".to_owned(), json!("none"));
    information.insert("issuer".to_owned(), json!(client.issuer));
    information
}

fn app_information(app: &Map<String, Value>, redirect: &str) -> Option<Map<String, Value>> {
    let client_id = app.get("clientId").and_then(Value::as_str).filter(|id| !id.is_empty())?;
    let mut information = Map::new();
    information.insert("client_id".to_owned(), json!(client_id));
    if let Some(secret) = app.get("clientSecret").and_then(Value::as_str).filter(|secret| !secret.is_empty()) {
        information.insert("client_secret".to_owned(), json!(secret));
    }
    information.insert("redirect_uris".to_owned(), json!([redirect]));
    if let Some(issuer) = app.get("issuer").and_then(Value::as_str) {
        information.insert("issuer".to_owned(), json!(issuer));
    }
    Some(information)
}

fn document_client(redirect: &str, issuer: Option<&str>) -> Map<String, Value> {
    let mut client = Map::new();
    client.insert("client_id".to_owned(), json!(client_metadata_url()));
    client.insert("redirect_uris".to_owned(), json!([redirect]));
    client.insert("token_endpoint_auth_method".to_owned(), json!("none"));
    if let Some(issuer) = issuer {
        client.insert("issuer".to_owned(), json!(issuer));
    }
    client
}

fn supports_document(metadata: Option<&Value>) -> bool {
    metadata.is_some_and(|metadata| metadata["client_id_metadata_document_supported"].as_bool() == Some(true))
}

fn supports_public_client(metadata: Option<&Value>) -> bool {
    metadata
        .and_then(|metadata| metadata["token_endpoint_auth_methods_supported"].as_array())
        .is_some_and(|methods| methods.iter().any(|method| method.as_str() == Some("none")))
}

fn credential_client(record: &Map<String, Value>, key: &str, issuer: &str) -> Option<Map<String, Value>> {
    if let Some(app) = record.get("app").and_then(Value::as_object) {
        if app.get("issuer").and_then(Value::as_str).is_some_and(|bound| !issuers_match(bound, issuer)) {
            return None;
        }
        return app_information(app, "");
    }
    if let Some(client) = built_in_client(key, Some(issuer)) {
        return Some(built_in_information(client));
    }
    let client = record.get("client").and_then(Value::as_object)?;
    if client.get("issuer").and_then(Value::as_str).is_some_and(|bound| !issuers_match(bound, issuer)) {
        return None;
    }
    Some(client.clone())
}

fn credential_issuer(record: &Map<String, Value>) -> Option<String> {
    record
        .get("tokens")
        .and_then(|tokens| tokens["issuer"].as_str())
        .or_else(|| record.get("discovery").and_then(|discovery| discovery["authorizationServerUrl"].as_str()))
        .map(str::to_owned)
}

async fn revoke_tokens(fetch: SharedFetch, key: String, record: Map<String, Value>) {
    let Some(tokens) = record.get("tokens").cloned() else { return };
    let Some(issuer) = credential_issuer(&record) else { return };
    let Some(client) = credential_client(&record, &key, &issuer) else { return };
    let origin = url::Url::parse(&key).map(|url| url.origin().ascii_serialization()).unwrap_or_default();
    let metadata = match tokio::time::timeout(REVOCATION_TIMEOUT, discover_authorization_server(&issuer, &fetch)).await {
        Ok(Ok(metadata)) => metadata,
        Ok(Err(_)) | Err(_) => None,
    };
    let Some(endpoint) = metadata
        .as_ref()
        .and_then(|metadata| metadata["revocation_endpoint"].as_str())
        .filter(|endpoint| url::Url::parse(endpoint).is_ok())
        .map(str::to_owned)
    else {
        return;
    };
    let methods = metadata
        .as_ref()
        .and_then(|metadata| metadata.get("revocation_endpoint_auth_methods_supported").cloned())
        .or_else(|| metadata.as_ref().and_then(|metadata| metadata.get("token_endpoint_auth_methods_supported").cloned()))
        .unwrap_or_else(|| json!([]));
    let auth = json!({ "token_endpoint_auth_methods_supported": methods });
    for hint in ["refresh_token", "access_token"] {
        let Some(token) = tokens[hint].as_str().filter(|token| !token.is_empty()) else { continue };
        let form = vec![("token", token.to_owned()), ("token_type_hint", hint.to_owned())];
        let request = client_request(&endpoint, &client, Some(&auth), form);
        let status = match tokio::time::timeout(REVOCATION_TIMEOUT, fetch.fetch(request)).await {
            Err(_) => "timeout".to_owned(),
            Ok(Err(_)) => "error".to_owned(),
            Ok(Ok(mut response)) => {
                let ok = response.ok();
                let status = response.status;
                response.cancel_body();
                if ok { "ok".to_owned() } else { format!("http {status}") }
            }
        };
        if status != "ok" {
            tracing::warn!(target: "mcp-oauth", origin = %origin, hint, status = %status, "An MCP token was not revoked.");
        }
    }
}

/// The app's secret cipher (Electron `safeStorage`).
pub trait RecordCipher: Send + Sync {
    fn encrypt(&self, plain: &str) -> Result<Vec<u8>, String>;
    fn decrypt(&self, sealed: &[u8]) -> Result<String, String>;
}

/// The cipher when it is known (the app sets it after the agent host starts).
pub type CipherSource = Arc<dyn Fn() -> Option<Arc<dyn RecordCipher>> + Send + Sync>;

/// `McpSignInOpener`: shows the authorization page.
pub type Opener = Arc<dyn Fn(String) -> BoxFuture<'static, Result<(), String>> + Send + Sync>;

fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |elapsed| i64::try_from(elapsed.as_millis()).unwrap_or(i64::MAX))
}

/// `registerSecretValue(value)` for the sign-in proxy.
pub(crate) fn register_secret_value(value: &str) {
    register_secret(Some(value));
}

/// `writeFileAtomically(path, content)`, readable only by the user (the proxy's settings file).
pub(crate) fn write_private_file(path: &std::path::Path, content: &[u8]) -> std::io::Result<()> {
    write_atomically(path, content)
}

/// `registerSecretValue(value)`.
fn register_secret(value: Option<&str>) {
    if let Some(value) = value.filter(|value| !value.is_empty()) {
        codebot_runtime::redaction::register_secret_values([value], false);
    }
}

fn register_record_secrets(record: &Map<String, Value>) {
    let tokens = record.get("tokens");
    register_secret(tokens.and_then(|tokens| tokens["access_token"].as_str()));
    register_secret(tokens.and_then(|tokens| tokens["refresh_token"].as_str()));
    register_secret(record.get("client").and_then(|client| client["client_secret"].as_str()));
    register_secret(record.get("app").and_then(|app| app["clientSecret"].as_str()));
}

// ---------------------------------------------------------------- the store (`McpOAuthStore`)

#[derive(Default)]
struct StoreState {
    loaded: bool,
    /// The file could not be read: no write replaces it.
    failed: bool,
    records: BTreeMap<String, Map<String, Value>>,
    /// The records that this cipher cannot open: they stay in the file.
    unreadable: BTreeMap<String, String>,
}

/// `McpOAuthStore`: `{ version: 1, servers: { <resource>: base64(encrypt(JSON(record))) } }`.
pub struct OAuthStore {
    path: PathBuf,
    cipher: CipherSource,
    state: Mutex<StoreState>,
}

impl OAuthStore {
    pub fn new(path: PathBuf, cipher: CipherSource) -> Self {
        Self { path, cipher, state: Mutex::new(StoreState::default()) }
    }

    fn state(&self) -> std::sync::MutexGuard<'_, StoreState> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// `load()` on first use (when the cipher is known).
    fn ensure_loaded(&self, state: &mut StoreState) {
        if state.loaded {
            return;
        }
        let Some(cipher) = (self.cipher)() else { return };
        state.loaded = true;
        state.failed = false;
        state.records.clear();
        state.unreadable.clear();
        let source = match std::fs::read_to_string(&self.path) {
            Ok(source) => source,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return,
            Err(error) => {
                tracing::warn!(target: "mcp-oauth", kind = ?error.kind(), "CodeBot could not read the MCP sign-in file. It was left unchanged.");
                state.failed = true;
                return;
            }
        };
        if source.len() > MAX_FILE_BYTES {
            tracing::warn!(target: "mcp-oauth", "The MCP sign-in file is too large. It was left unchanged.");
            state.failed = true;
            return;
        }
        let servers = serde_json::from_str::<Value>(&source).ok().filter(|envelope| envelope["version"] == json!(1));
        let Some(Value::Object(servers)) = servers.map(|mut envelope| envelope["servers"].take()) else {
            tracing::warn!(target: "mcp-oauth", "The MCP sign-in file is unreadable. It was left unchanged.");
            state.failed = true;
            return;
        };
        for (resource, sealed) in servers {
            let Some(sealed) = sealed.as_str() else {
                state.failed = true;
                return;
            };
            let opened = base64::engine::general_purpose::STANDARD
                .decode(sealed)
                .ok()
                .and_then(|bytes| cipher.decrypt(&bytes).ok())
                .and_then(|plain| serde_json::from_str::<Value>(&plain).ok());
            match opened {
                Some(Value::Object(record)) => {
                    register_record_secrets(&record);
                    state.records.insert(resource, record);
                }
                _ => {
                    state.unreadable.insert(resource, sealed.to_owned());
                }
            }
        }
        if state.records.is_empty() && !state.unreadable.is_empty() {
            tracing::warn!(target: "mcp-oauth", "The MCP sign-in file is unreadable. It was left unchanged.");
            state.failed = true;
        }
    }

    /// `read(resource)`.
    pub fn read(&self, key: &str) -> Option<Map<String, Value>> {
        let mut state = self.state();
        self.ensure_loaded(&mut state);
        state.records.get(key).cloned()
    }

    /// `write(resource, record)`: a record without an app, a client, tokens, a discovery or `lostAt` is removed.
    pub fn write(&self, key: &str, record: Map<String, Value>) -> Result<(), Failure> {
        let mut state = self.state();
        self.ensure_loaded(&mut state);
        if !state.loaded {
            return Err(Failure::error(text("error.backend.mcpSignInAppUnavailable")));
        }
        if state.failed {
            return Err(Failure::error(text("error.mcp.signInFileUnreadable")));
        }
        register_record_secrets(&record);
        let mut next = state.records.clone();
        let empty = ["app", "client", "tokens", "discovery", "lostAt"].iter().all(|field| record.get(*field).is_none());
        if empty {
            next.remove(key);
        } else {
            next.insert(key.to_owned(), record);
        }
        self.commit(&mut state, next)
    }

    /// `clear(resource)`.
    pub fn clear(&self, key: &str) -> Result<(), Failure> {
        let mut state = self.state();
        self.ensure_loaded(&mut state);
        if !state.loaded || state.failed || !state.records.contains_key(key) {
            return Ok(());
        }
        let mut next = state.records.clone();
        next.remove(key);
        self.commit(&mut state, next)
    }

    fn commit(&self, state: &mut StoreState, next: BTreeMap<String, Map<String, Value>>) -> Result<(), Failure> {
        let Some(cipher) = (self.cipher)() else {
            return Err(Failure::error(text("error.backend.mcpSignInAppUnavailable")));
        };
        // `preservedUnread`: an unreadable record stays until a new sign-in replaces it.
        let preserved: BTreeMap<String, String> = state
            .unreadable
            .iter()
            .filter(|(resource, _)| {
                next.get(*resource).is_none_or(|record| record.get("tokens").is_none() && record.get("app").is_none())
            })
            .map(|(resource, sealed)| (resource.clone(), sealed.clone()))
            .collect();
        if next.is_empty() && preserved.is_empty() {
            match std::fs::remove_file(&self.path) {
                Ok(()) => {}
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(error) => return Err(Failure::error(format!("The MCP sign-in file could not be removed ({:?}).", error.kind()))),
            }
        } else {
            let mut servers = Map::new();
            for (resource, record) in &next {
                let sealed = cipher.encrypt(&Value::Object(record.clone()).to_string()).map_err(Failure::error)?;
                servers.insert(resource.clone(), Value::String(base64::engine::general_purpose::STANDARD.encode(sealed)));
            }
            for (resource, sealed) in &preserved {
                servers.insert(resource.clone(), Value::String(sealed.clone()));
            }
            let content = format!("{}\n", json!({ "version": 1, "servers": servers }));
            write_atomically(&self.path, content.as_bytes())
                .map_err(|error| Failure::error(format!("The MCP sign-in file could not be saved ({:?}).", error.kind())))?;
        }
        state.records = next;
        state.unreadable = preserved;
        Ok(())
    }
}

/// `writeFileAtomically(path, content, { createDirectory: true })`, readable only by the user.
fn write_atomically(path: &std::path::Path, content: &[u8]) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let name = path.file_name().map(|name| name.to_string_lossy().to_string()).unwrap_or_default();
    let temporary = path.with_file_name(format!(".{name}.{}.tmp", rand::random::<u32>()));
    {
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut file = options.open(&temporary)?;
        std::io::Write::write_all(&mut file, content)?;
        file.sync_all()?;
    }
    std::fs::rename(&temporary, path).inspect_err(|_| {
        let _ = std::fs::remove_file(&temporary);
    })
}

// ---------------------------------------------------------------- the sign-in attempts

/// What the authorization page gave.
enum Grant {
    Code(String),
    Refused,
    Cancelled,
}

/// The facts of one sign-in that the probe reads to describe a failure.
#[derive(Default)]
struct Flow {
    authorization_server: Option<String>,
    server_metadata: Option<Value>,
    resource_metadata: Option<Value>,
    /// The `resource` parameter (RFC 8707) when the protected resource metadata names one.
    resource: Option<String>,
    client: Option<Map<String, Value>>,
    verifier: Option<String>,
    redirect_uri: Option<String>,
    opened_url: Option<String>,
    secrets: Vec<String>,
    registration_pending: bool,
    from_app: bool,
    built_in: bool,
    registration_status: Option<u16>,
    redirect_refused: bool,
    other_address: Option<String>,
    cancelled: bool,
    refused: bool,
    /// The page sent a code or a refusal.
    answered: bool,
    abandoned: bool,
    settled: bool,
    exchange_failed: bool,
}

impl Flow {
    fn record_secret(&mut self, value: Option<&str>) {
        if let Some(value) = value.filter(|value| !value.is_empty()) {
            register_secret(Some(value));
            if !self.secrets.iter().any(|known| known == value) {
                self.secrets.push(value.to_owned());
            }
        }
    }
}

/// `SignInAttempt`.
struct Attempt {
    key: String,
    state: String,
    /// The redirect address of an earlier sign-in of the address that got no answer.
    carried: Option<String>,
    grant: Mutex<Option<oneshot::Sender<Grant>>>,
    exchanged: watch::Sender<Option<bool>>,
    flow: Mutex<Flow>,
}

impl Attempt {
    fn flow(&self) -> std::sync::MutexGuard<'_, Flow> {
        self.flow.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// `unanswered()`: the redirect address of the opened page, else the carried one.
    fn unanswered(&self) -> Option<String> {
        self.flow().redirect_uri.clone().or_else(|| self.carried.clone())
    }

    /// `receiveAuthorizationCode` / `refuseAuthorization`: `false` when the page already answered.
    fn deliver(&self, grant: Grant) -> bool {
        let sender = self.grant.lock().unwrap_or_else(PoisonError::into_inner).take();
        let Some(sender) = sender else { return false };
        match grant {
            Grant::Refused => {
                let mut flow = self.flow();
                flow.refused = true;
                flow.answered = true;
            }
            Grant::Code(_) => self.flow().answered = true,
            Grant::Cancelled => {}
        }
        sender.send(grant).is_ok()
    }
}

#[derive(Default)]
struct Attempts(Mutex<Vec<Arc<Attempt>>>);

impl Attempts {
    fn list(&self) -> std::sync::MutexGuard<'_, Vec<Arc<Attempt>>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn by_state(&self, state: &str) -> Option<Arc<Attempt>> {
        self.list().iter().find(|attempt| attempt.state == state).cloned()
    }

    fn of_key(&self, key: &str) -> Vec<Arc<Attempt>> {
        self.list().iter().filter(|attempt| attempt.key == key).cloned().collect()
    }

    fn remove(&self, attempt: &Arc<Attempt>) {
        self.list().retain(|known| !Arc::ptr_eq(known, attempt));
    }
}

// ---------------------------------------------------------------- `McpOAuth`

/// `McpOAuth`: the sign-ins and the stored tokens of the web MCP servers.
pub struct McpOAuth {
    store: OAuthStore,
    fetch: SharedFetch,
    open: Opener,
    attempts: Arc<Attempts>,
    redirect: tokio::sync::OnceCell<Option<String>>,
    preferred_port: u16,
    refreshing: tokio::sync::Mutex<()>,
    /// `#unanswered`: per address, the redirect address of the last sign-in whose page sent nothing back.
    unanswered: Mutex<HashMap<String, String>>,
    /// `deepLinkRedirectUrl()`: `codebot://mcp-auth` when this app receives that link.
    deep_link: Arc<dyn Fn() -> Option<String> + Send + Sync>,
    closed: tokio_util::sync::CancellationToken,
}

/// `McpSignInAddressOutcome`.
pub type AddressOutcome = &'static str;

impl McpOAuth {
    /// `new McpOAuth(options)`: `open` shows the pages of the sign-ins that have no opener of their own.
    pub fn new(path: PathBuf, cipher: CipherSource, fetch: SharedFetch, open: Opener) -> Self {
        Self::with_port(path, cipher, fetch, open, MCP_OAUTH_REDIRECT_PORT)
    }

    pub fn with_port(path: PathBuf, cipher: CipherSource, fetch: SharedFetch, open: Opener, port: u16) -> Self {
        Self {
            store: OAuthStore::new(path, cipher),
            fetch,
            open,
            attempts: Arc::default(),
            redirect: tokio::sync::OnceCell::new(),
            preferred_port: port,
            refreshing: tokio::sync::Mutex::new(()),
            unanswered: Mutex::default(),
            deep_link: Arc::new(|| None),
            closed: tokio_util::sync::CancellationToken::new(),
        }
    }

    /// Sets `deepLinkRedirectUrl`: the `codebot://mcp-auth` link when this app receives it.
    #[must_use]
    pub fn with_deep_link(mut self, deep_link: Arc<dyn Fn() -> Option<String> + Send + Sync>) -> Self {
        self.deep_link = deep_link;
        self
    }

    /// The deep link redirect of the sign-ins of this computer.
    pub fn deep_link(&self) -> Option<String> {
        (self.deep_link)()
    }

    /// The opener of the sign-ins without an opener of their own.
    pub fn default_opener(&self) -> Opener {
        Arc::clone(&self.open)
    }

    /// `redirectUrl`: the listener's address (started on first use).
    async fn redirect_url(&self) -> Option<String> {
        self.redirect
            .get_or_init(|| async {
                match start_redirect_server(self.preferred_port, Arc::clone(&self.attempts), self.closed.clone()).await {
                    Ok(port) => Some(format!("http://127.0.0.1:{port}{REDIRECT_PATH}")),
                    Err(error) => {
                        tracing::warn!(target: "mcp-oauth", kind = ?error.kind(), "CodeBot could not listen for MCP sign-ins on this computer, so the codebot:// link is used instead.");
                        Some(MCP_OAUTH_DEEP_LINK.to_owned())
                    }
                }
            })
            .await
            .clone()
    }

    /// `accessToken(url)`: the stored token, refreshed first when it expires in 60 seconds or less.
    pub async fn access_token(&self, url: &str) -> Result<Option<String>, Failure> {
        let Some(key) = mcp_oauth_account_key(url) else { return Ok(None) };
        let Some(stored) = self.store.read(&key) else { return Ok(None) };
        let Some(fallback) = stored.get("tokens").and_then(|tokens| tokens["access_token"].as_str()).map(str::to_owned)
        else {
            return Ok(None);
        };
        if !expiring_soon(&stored, TOKEN_REFRESH_MARGIN_MS) || credential_issuer(&stored).is_none() {
            return Ok(Some(fallback));
        }
        self.timed_refresh(&key, false).await;
        Ok(self.store.read(&key).and_then(|record| record.get("tokens")?["access_token"].as_str().map(str::to_owned)))
    }

    /// `refreshAccessToken(url, rejected)`: the server refused `rejected`. A newer stored token is given as is; else
    /// the token is refreshed, and a sign-in that cannot be refreshed ends (`lostAt`). `None`: no usable token.
    pub async fn refresh_access_token(&self, url: &str, rejected: &str) -> Result<Option<String>, Failure> {
        let Some(key) = mcp_oauth_account_key(url) else { return Ok(None) };
        let Some(stored) = self.store.read(&key) else { return Ok(None) };
        let Some(tokens) = stored.get("tokens") else { return Ok(None) };
        let current = tokens["access_token"].as_str().unwrap_or_default().to_owned();
        if current != rejected {
            return Ok(Some(current));
        }
        if !tokens["refresh_token"].is_string() || credential_issuer(&stored).is_none() {
            return self.end(&key, rejected);
        }
        if self.timed_refresh(&key, true).await == RefreshOutcome::Unusable {
            return self.end(&key, rejected);
        }
        let next = self.store.read(&key).and_then(|record| record.get("tokens")?["access_token"].as_str().map(str::to_owned));
        Ok(next.filter(|next| next != rejected))
    }

    /// `endRefusedSignIn(url, rejected)`: `true` when the sign-in ended (or has no token).
    pub fn end_refused_sign_in(&self, url: &str, rejected: &str) -> Result<bool, Failure> {
        let Some(key) = mcp_oauth_account_key(url) else { return Ok(false) };
        Ok(self.end(&key, rejected)?.is_none())
    }

    /// `recordScopeRefusal(url, rejected, scope)`: the server asked for more access than `rejected` has, so the next
    /// sign-in asks for the scope too (`neededScope`).
    pub fn record_scope_refusal(&self, url: &str, rejected: &str, scope: Option<&str>) -> Result<(), Failure> {
        let Some(key) = mcp_oauth_account_key(url) else { return Ok(()) };
        let Some(stored) = self.store.read(&key) else { return Ok(()) };
        if stored.get("tokens").and_then(|tokens| tokens["access_token"].as_str()) != Some(rejected) {
            return Ok(());
        }
        let saved = stored.get("neededScope").and_then(Value::as_str).map(str::to_owned);
        let union = scope_union(&[saved.as_deref().unwrap_or_default(), scope.unwrap_or_default()]);
        let needed = if union.encode_utf16().count() <= MAX_NEEDED_SCOPE_LENGTH { union } else { saved.clone().unwrap_or_default() };
        if Some(&needed) == saved.as_ref() {
            return Ok(());
        }
        let mut next = stored;
        next.insert("neededScope".to_owned(), Value::String(needed));
        self.store.write(&key, next)
    }

    /// `#end(key, rejected)`: the newer token, or `None` once the refused sign-in ended.
    fn end(&self, key: &str, rejected: &str) -> Result<Option<String>, Failure> {
        let Some(mut stored) = self.store.read(key) else { return Ok(None) };
        let Some(current) = stored.get("tokens").map(|tokens| tokens["access_token"].as_str().unwrap_or_default().to_owned())
        else {
            return Ok(None);
        };
        if current != rejected {
            return Ok(Some(current));
        }
        stored.remove("tokens");
        stored.remove("obtainedAt");
        stored.insert("lostAt".to_owned(), json!(now_ms()));
        self.store.write(key, stored)?;
        Ok(None)
    }

    /// `#refresh(key)` with its time limit: a refresh that takes too long keeps the token.
    async fn timed_refresh(&self, key: &str, force: bool) -> RefreshOutcome {
        match tokio::time::timeout(MCP_TOKEN_TIMEOUT, self.refresh(key, force)).await {
            Ok(Ok(outcome)) => outcome,
            Ok(Err(_)) | Err(_) => RefreshOutcome::Kept,
        }
    }

    /// `McpOAuthClientProvider.refresh`: a failure that the server gives for the grant or the client ends the sign-in
    /// (`lostAt`); other failures keep the token. Without `force` only a token that is about to expire is refreshed.
    async fn refresh(&self, key: &str, force: bool) -> Result<RefreshOutcome, Failure> {
        let _running = self.refreshing.lock().await;
        let Some(stored) = self.store.read(key) else { return Ok(RefreshOutcome::Kept) };
        if !force && !expiring_soon(&stored, TOKEN_REFRESH_MARGIN_MS) {
            return Ok(RefreshOutcome::Kept);
        }
        let tokens = stored.get("tokens").cloned().unwrap_or(Value::Null);
        let issuer = stored
            .get("discovery")
            .and_then(|discovery| discovery["authorizationServerUrl"].as_str())
            .or_else(|| tokens["issuer"].as_str())
            .map(str::to_owned);
        let Some(issuer) = issuer else { return Ok(RefreshOutcome::Unusable) };
        let Some(refresh_token) = tokens["refresh_token"].as_str().map(str::to_owned) else { return Ok(RefreshOutcome::Kept) };
        if tokens["issuer"].as_str().is_some_and(|bound| !issuers_match(bound, &issuer)) {
            return Ok(RefreshOutcome::Unusable);
        }
        let Some(client) = credential_client(&stored, key, &issuer) else { return Ok(RefreshOutcome::Unusable) };
        let metadata = discover_authorization_server(&issuer, &self.fetch).await?;
        let server_url = normalize_resource(key).unwrap_or_else(|| key.to_owned());
        let resource = match discover_protected_resource(&server_url, &self.fetch).await {
            Ok(document) => selected_resource(&server_url, &document).ok().flatten(),
            Err(_) => None,
        };
        let mut form = vec![("grant_type", "refresh_token".to_owned()), ("refresh_token", refresh_token.clone())];
        if let Some(resource) = &resource {
            form.push(("resource", resource.clone()));
        }
        let endpoint = token_endpoint(&issuer, metadata.as_ref())?;
        match token_request(&self.fetch, &endpoint, &client, metadata.as_ref(), form).await {
            Ok(mut fresh) => {
                if fresh.get("refresh_token").is_none() {
                    fresh.insert("refresh_token".to_owned(), Value::String(refresh_token));
                }
                fresh.insert("issuer".to_owned(), Value::String(issuer));
                let mut record = self.store.read(key).unwrap_or_default();
                let current = record.get("tokens").and_then(|tokens| tokens["refresh_token"].as_str());
                if current != tokens["refresh_token"].as_str() {
                    if record.get("tokens").is_none() {
                        let mut ended = stored;
                        ended.insert("tokens".to_owned(), Value::Object(fresh));
                        self.revoke(key.to_owned(), Some(ended));
                    }
                    return Ok(RefreshOutcome::Kept);
                }
                record.insert("tokens".to_owned(), Value::Object(fresh));
                record.insert("obtainedAt".to_owned(), json!(now_ms()));
                record.remove("lostAt");
                self.store.write(key, record)?;
                Ok(RefreshOutcome::Refreshed)
            }
            Err(failure) => {
                let client_refused = failure.is("InvalidClientError") || failure.is("UnauthorizedClientError");
                if !client_refused && !failure.is("InvalidGrantError") {
                    // `refreshCanPass(cause)`: a network failure or a passing server failure keeps the token.
                    let passes = !is_oauth_class(failure.class)
                        || matches!(failure.class, "ServerError" | "TemporarilyUnavailableError" | "TooManyRequestsError");
                    return Ok(if passes { RefreshOutcome::Kept } else { RefreshOutcome::Unusable });
                }
                let mut current = self.store.read(key).unwrap_or_default();
                let same = current.get("tokens").and_then(|tokens| tokens["refresh_token"].as_str())
                    == Some(refresh_token.as_str());
                if !same {
                    return Ok(RefreshOutcome::Kept);
                }
                current.remove("tokens");
                current.remove("obtainedAt");
                if client_refused {
                    current.remove("client");
                }
                current.insert("lostAt".to_owned(), json!(now_ms()));
                self.store.write(key, current)?;
                Ok(RefreshOutcome::Lost)
            }
        }
    }

    /// `signIn(url, open, deepLinkRedirectUrl)`: `None` for an address that cannot sign in. `deep_link` is the
    /// `codebot://` redirect that a retry may use when the `localhost` address got no answer.
    pub fn sign_in(self: &Arc<Self>, url: &str, open: Option<Opener>, deep_link: Option<String>) -> Option<Arc<OAuthSignIn>> {
        let key = mcp_oauth_account_key(url)?;
        let last = self.attempts.of_key(&key).last().and_then(|attempt| attempt.unanswered());
        let kept = self.unanswered.lock().unwrap_or_else(PoisonError::into_inner).remove(&key);
        let carried = last.or(kept);
        let (exchanged, _) = watch::channel(None);
        let (grant, receiver) = oneshot::channel();
        let attempt = Arc::new(Attempt {
            key: key.clone(),
            state: random_text(32),
            carried,
            grant: Mutex::new(Some(grant)),
            exchanged,
            flow: Mutex::new(Flow::default()),
        });
        self.attempts.list().push(Arc::clone(&attempt));
        let deep_link = match &open {
            Some(_) => deep_link,
            None => self.deep_link(),
        };
        Some(Arc::new(OAuthSignIn {
            core: Arc::new(SignInCore {
                oauth: Arc::clone(self),
                server_url: normalize_resource(&key).unwrap_or_else(|| key.clone()),
                key,
                attempt,
                open: open.unwrap_or_else(|| Arc::clone(&self.open)),
                deep_link,
                grant: tokio::sync::Mutex::new(Some(receiver)),
            }),
        }))
    }

    pub fn close(&self) {
        self.closed.cancel();
        let attempts = std::mem::take(&mut *self.attempts.list());
        for attempt in &attempts {
            attempt.flow().cancelled = true;
            attempt.deliver(Grant::Cancelled);
        }
        self.unanswered.lock().unwrap_or_else(PoisonError::into_inner).clear();
    }

    /// `cancelSignIn(url)`: `true` when a sign-in was running.
    pub fn cancel_sign_in(&self, url: &str) -> bool {
        let Some(key) = mcp_oauth_account_key(url) else { return false };
        let attempts = self.attempts.of_key(&key);
        for attempt in &attempts {
            if attempt.flow().refused {
                continue;
            }
            attempt.flow().cancelled = true;
            attempt.deliver(Grant::Cancelled);
        }
        !attempts.is_empty()
    }

    /// `signInLink(url)`: the page of the newest sign-in.
    pub fn sign_in_link(&self, url: &str) -> Option<String> {
        let key = mcp_oauth_account_key(url)?;
        self.attempts.of_key(&key).iter().rev().find_map(|attempt| attempt.flow().opened_url.clone())
    }

    /// `receiveSignInAddress(url, address)`: `received`, `invalid` or `ended`.
    pub fn receive_sign_in_address(&self, url: &str, address: &str) -> AddressOutcome {
        let Some(page) = self.sign_in_link(url) else { return "ended" };
        let state = url::Url::parse(&page).ok().and_then(|page| crate::net::query_param(&page, "state"));
        let Some(attempt) = state.as_deref().and_then(|state| self.attempts.by_state(state)) else { return "ended" };
        let Some(query) = crate::net::relay_callback_query(address, Some(&attempt.state)) else { return "invalid" };
        let code = url::form_urlencoded::parse(query.as_bytes())
            .find(|(name, _)| name == "code")
            .map(|(_, value)| value.into_owned())
            .filter(|code| !code.is_empty());
        let open = attempt.grant.lock().unwrap_or_else(PoisonError::into_inner).is_some();
        if !open {
            return "received";
        }
        let delivered = match code {
            Some(code) => attempt.deliver(Grant::Code(code)),
            None => attempt.deliver(Grant::Refused),
        };
        if delivered { "received" } else { "ended" }
    }

    /// `signedIn(url)`.
    pub fn signed_in(&self, url: &str) -> bool {
        let Some(record) = mcp_oauth_account_key(url).and_then(|key| self.store.read(&key)) else { return false };
        let Some(tokens) = record.get("tokens") else { return false };
        tokens.get("refresh_token").is_some_and(|token| token.is_string()) || !expiring_soon(&record, 0)
    }

    /// `needsSignIn(url)`.
    pub fn needs_sign_in(&self, url: &str) -> bool {
        let Some(record) = mcp_oauth_account_key(url).and_then(|key| self.store.read(&key)) else { return false };
        if record.get("tokens").is_some() {
            return record.get("neededScope").is_some();
        }
        record.get("lostAt").is_some() || record.get("app").is_some()
    }

    /// `hasSignIn(url)`: the address has tokens, a lost sign-in or a sign-in app (its agents go through the proxy).
    pub fn has_sign_in(&self, url: &str) -> bool {
        let Some(record) = mcp_oauth_account_key(url).and_then(|key| self.store.read(&key)) else { return false };
        record.get("tokens").is_some() || record.get("lostAt").is_some() || record.get("app").is_some()
    }

    /// `signInOffer(url)`: `none` for a server with tokens or without an authorization server; `refused` when the
    /// authorization server registers no app and none is saved for it.
    pub async fn sign_in_offer(&self, url: &str) -> SignInOffer {
        let Some(key) = mcp_oauth_account_key(url) else { return SignInOffer::None };
        let record = self.store.read(&key);
        if record.as_ref().is_some_and(|record| record.get("tokens").is_some()) {
            return SignInOffer::None;
        }
        let server_url = normalize_resource(&key).unwrap_or_else(|| key.clone());
        let issuer = match tokio::time::timeout(MCP_TOKEN_TIMEOUT, names_authorization_server(&server_url, &self.fetch)).await {
            Ok(Ok(Some(issuer))) => issuer,
            _ => return SignInOffer::None,
        };
        let client = record.as_ref().and_then(|record| record.get("client")).and_then(Value::as_object);
        let app = record.as_ref().is_some_and(|record| record.get("app").is_some());
        let bound = client.is_some_and(|client| {
            client.get("issuer").and_then(Value::as_str).is_none_or(|bound| issuers_match(bound, &issuer))
        });
        if app || bound {
            return SignInOffer::Offered;
        }
        // `acceptsNewClient`: no metadata, a registration endpoint, or the client metadata document.
        let metadata = match tokio::time::timeout(MCP_TOKEN_TIMEOUT, discover_authorization_server(&issuer, &self.fetch)).await {
            Ok(Ok(metadata)) => metadata,
            _ => None,
        };
        let accepts = metadata.as_ref().is_none_or(|metadata| {
            metadata["registration_endpoint"].as_str().is_some_and(|endpoint| !endpoint.is_empty()) || supports_document(Some(metadata))
        });
        if accepts { SignInOffer::Offered } else { SignInOffer::Refused }
    }

    /// `signOut(url)`: the sign-in app stays, the rest goes, and the tokens are revoked in the background.
    pub fn sign_out(&self, url: &str) -> Result<(), Failure> {
        let Some(key) = mcp_oauth_account_key(url) else { return Ok(()) };
        self.cancel_sign_in(url);
        let record = self.store.read(&key);
        match record.as_ref().and_then(|record| record.get("app").cloned()) {
            Some(app) => self.store.write(&key, Map::from_iter([("app".to_owned(), app)]))?,
            None => self.store.clear(&key)?,
        }
        self.revoke(key, record);
        Ok(())
    }

    /// `forget(url)`: the record goes, and the tokens are revoked in the background.
    pub fn forget(&self, url: &str) -> Result<(), Failure> {
        let Some(key) = mcp_oauth_account_key(url) else { return Ok(()) };
        self.cancel_sign_in(url);
        self.unanswered.lock().unwrap_or_else(PoisonError::into_inner).remove(&key);
        let record = self.store.read(&key);
        self.store.clear(&key)?;
        self.revoke(key, record);
        Ok(())
    }

    fn revoke(&self, key: String, record: Option<Map<String, Value>>) {
        let Some(record) = record.filter(|record| record.get("tokens").is_some()) else { return };
        let Ok(runtime) = tokio::runtime::Handle::try_current() else { return };
        runtime.spawn(revoke_tokens(Arc::clone(&self.fetch), key, record));
    }

    fn own_redirect_url(&self) -> String {
        self.redirect
            .get()
            .cloned()
            .flatten()
            .unwrap_or_else(|| format!("http://127.0.0.1:{}{REDIRECT_PATH}", self.preferred_port))
    }

    pub fn sign_in_app_redirect_url(&self, url: &str) -> String {
        match built_in_clients(url).first() {
            Some(_) => relay_url(),
            None => self.own_redirect_url(),
        }
    }

    pub fn default_redirect_url(&self) -> String {
        self.own_redirect_url()
    }

    pub fn sign_in_app(&self, url: &str) -> Option<Value> {
        let key = mcp_oauth_account_key(url)?;
        let record = self.store.read(&key)?;
        let app = record.get("app").and_then(Value::as_object)?;
        Some(json!({
            "clientId": app.get("clientId").and_then(Value::as_str).unwrap_or_default(),
            "secretSaved": app.get("clientSecret").is_some_and(Value::is_string),
            "scope": app.get("scope").and_then(Value::as_str).unwrap_or_default(),
        }))
    }

    pub fn save_sign_in_app(
        &self,
        url: &str,
        client_id: &str,
        client_secret: Option<&str>,
        scope: &str,
    ) -> Result<bool, Failure> {
        let Some(key) = mcp_oauth_account_key(url) else {
            return Err(Failure::error(text("error.backend.mcpSignInAppUrl")));
        };
        let record = self.store.read(&key).unwrap_or_default();
        let saved = record.get("app").and_then(Value::as_object).cloned();
        let saved_secret = saved.as_ref().and_then(|app| app.get("clientSecret")).and_then(Value::as_str).map(str::to_owned);
        let client_id = client_id.trim();
        let scope = scope.trim();
        let secret = match client_secret {
            None => saved_secret.clone(),
            Some(secret) => Some(secret.to_owned()).filter(|secret| !secret.is_empty()),
        };
        let mut app = Map::new();
        app.insert("clientId".to_owned(), json!(client_id));
        if let Some(secret) = &secret {
            app.insert("clientSecret".to_owned(), json!(secret));
        }
        if !scope.is_empty() {
            app.insert("scope".to_owned(), json!(scope));
        }
        let same_client = saved.as_ref().is_some_and(|saved| {
            saved.get("clientId").and_then(Value::as_str) == Some(client_id) && saved_secret == secret
        });
        let keeps_issuer = same_client || (secret.is_some() && secret == saved_secret);
        if keeps_issuer && let Some(issuer) = saved.as_ref().and_then(|saved| saved.get("issuer")).cloned() {
            app.insert("issuer".to_owned(), issuer);
        }
        if same_client {
            let mut next = record;
            next.insert("app".to_owned(), Value::Object(app));
            self.store.write(&key, next)?;
            return Ok(false);
        }
        self.cancel_sign_in(url);
        let mut next = Map::new();
        next.insert("app".to_owned(), Value::Object(app));
        if let Some(discovery) = record.get("discovery") {
            next.insert("discovery".to_owned(), discovery.clone());
        }
        self.store.write(&key, next)?;
        Ok(record.get("tokens").is_some())
    }

    pub fn remove_sign_in_app(&self, url: &str) -> Result<bool, Failure> {
        let Some(key) = mcp_oauth_account_key(url) else { return Ok(false) };
        let Some(record) = self.store.read(&key).filter(|record| record.get("app").is_some()) else { return Ok(false) };
        self.cancel_sign_in(url);
        let mut next = Map::new();
        if let Some(discovery) = record.get("discovery") {
            next.insert("discovery".to_owned(), discovery.clone());
        }
        self.store.write(&key, next)?;
        Ok(true)
    }

    pub fn receive_authorization_code(&self, state: &str, code: &str) -> bool {
        if code.is_empty() {
            return false;
        }
        let Some(attempt) = self.attempts.by_state(state) else { return false };
        attempt.deliver(Grant::Code(code.to_owned()))
    }

    /// `refuseAuthorization(state)`: the page of a relayed sign-in answered with an error.
    pub fn refuse_authorization(&self, state: &str) -> bool {
        let Some(attempt) = self.attempts.by_state(state) else { return false };
        attempt.deliver(Grant::Refused)
    }

    /// The access and refresh tokens that are stored (for the redaction of the server texts).
    pub fn stored_secrets(&self, url: &str) -> Vec<String> {
        let Some(record) = mcp_oauth_account_key(url).and_then(|key| self.store.read(&key)) else { return Vec::new() };
        let tokens = record.get("tokens").cloned().unwrap_or(Value::Null);
        ["access_token", "refresh_token"].iter().filter_map(|name| tokens[*name].as_str().map(str::to_owned)).collect()
    }
}

/// `expiringSoon(record, marginMs)`.
fn expiring_soon(record: &Map<String, Value>, margin_ms: i64) -> bool {
    let seconds = record.get("tokens").and_then(|tokens| tokens["expires_in"].as_f64());
    let obtained = record.get("obtainedAt").and_then(Value::as_f64);
    let (Some(seconds), Some(obtained)) = (seconds, obtained) else { return false };
    obtained + seconds * 1000.0 - margin_ms as f64 <= now_ms() as f64
}

/// `issuersMatch(left, right)`: the same address, a trailing `/` aside.
fn issuers_match(left: &str, right: &str) -> bool {
    left.trim_end_matches('/') == right.trim_end_matches('/')
}

fn random_text(bytes: usize) -> String {
    let random: Vec<u8> = (0..bytes).map(|_| rand::random::<u8>()).collect();
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(random)
}

/// `pkceChallenge()`: the verifier and its S256 challenge.
fn pkce() -> (String, String) {
    use sha2::Digest as _;
    let verifier = random_text(48);
    let challenge = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(sha2::Sha256::digest(verifier.as_bytes()));
    (verifier, challenge)
}

/// `selectResourceURL(serverUrl, provider, resourceMetadata)`: the `resource` of the document when it covers the
/// server's address; an error when it names another address.
fn selected_resource(server_url: &str, document: &Value) -> Result<Option<String>, String> {
    let Some(resource) = document.get("resource").and_then(Value::as_str) else { return Ok(None) };
    let (Ok(requested), Ok(configured)) = (url::Url::parse(server_url), url::Url::parse(resource)) else {
        return Err(resource.to_owned());
    };
    if requested.origin() != configured.origin() {
        return Err(resource.to_owned());
    }
    let base = if configured.path().ends_with('/') { configured.path().to_owned() } else { format!("{}/", configured.path()) };
    let path = if requested.path().ends_with('/') { requested.path().to_owned() } else { format!("{}/", requested.path()) };
    if !path.starts_with(&base) {
        return Err(resource.to_owned());
    }
    Ok(Some(resource.to_owned()))
}

/// The authorization server's endpoint, or the SDK's default path.
fn endpoint_of(issuer: &str, metadata: Option<&Value>, field: &str, default: &str) -> Result<String, Failure> {
    if let Some(endpoint) = metadata.and_then(|metadata| metadata[field].as_str()) {
        return Ok(endpoint.to_owned());
    }
    url::Url::parse(issuer)
        .and_then(|issuer| issuer.join(default))
        .map(String::from)
        .map_err(|_| Failure::type_error("Invalid URL"))
}

fn token_endpoint(issuer: &str, metadata: Option<&Value>) -> Result<String, Failure> {
    endpoint_of(issuer, metadata, "token_endpoint", "/token")
}

/// The OAuth error class of an error code (`OAUTH_ERRORS` of the SDK).
fn oauth_error_class(code: &str) -> &'static str {
    match code {
        "invalid_request" => "InvalidRequestError",
        "invalid_client" => "InvalidClientError",
        "invalid_grant" => "InvalidGrantError",
        "unauthorized_client" => "UnauthorizedClientError",
        "unsupported_grant_type" => "UnsupportedGrantTypeError",
        "invalid_scope" => "InvalidScopeError",
        "access_denied" => "AccessDeniedError",
        "server_error" => "ServerError",
        "temporarily_unavailable" => "TemporarilyUnavailableError",
        "invalid_client_metadata" => "InvalidClientMetadataError",
        "invalid_redirect_uri" => "InvalidRedirectUriError",
        _ => "ServerError",
    }
}

/// Whether a failure class is one of the OAuth error classes (`instanceof OAuthError`).
fn is_oauth_class(class: &str) -> bool {
    matches!(
        class,
        "InvalidRequestError"
            | "InvalidClientError"
            | "InvalidGrantError"
            | "UnauthorizedClientError"
            | "UnsupportedGrantTypeError"
            | "InvalidScopeError"
            | "AccessDeniedError"
            | "ServerError"
            | "TemporarilyUnavailableError"
            | "InvalidClientMetadataError"
            | "InvalidRedirectUriError"
            | "TooManyRequestsError"
    )
}

/// `parseErrorResponse(response)`: the OAuth error of a refused request, with the status as its code.
async fn oauth_failure(response: &mut FetchResponse) -> Failure {
    let status = response.status;
    let body = response.json().await.unwrap_or(Value::Null);
    let code = body["error"].as_str().unwrap_or_default().to_owned();
    let class = if code.is_empty() { "ServerError" } else { oauth_error_class(&code) };
    let description = body["error_description"].as_str().unwrap_or_default();
    let message = if description.is_empty() { format!("HTTP {status}") } else { format!("HTTP {status}: {description}") };
    let message = crate::probe::bounded_error(&codebot_runtime::redaction::redact_text(&message));
    Failure { code: Some(Code::Number(f64::from(status))), ..Failure::of(class, class, message) }
}

/// `selectClientAuthMethod(clientInformation, supportedMethods)`.
fn client_auth_method(client: &Map<String, Value>, metadata: Option<&Value>) -> &'static str {
    let has_secret = client.get("client_secret").and_then(Value::as_str).is_some_and(|secret| !secret.is_empty());
    let supported: Vec<&str> = metadata
        .and_then(|metadata| metadata["token_endpoint_auth_methods_supported"].as_array())
        .map(|methods| methods.iter().filter_map(Value::as_str).collect())
        .unwrap_or_default();
    let own = client.get("token_endpoint_auth_method").and_then(Value::as_str);
    if supported.is_empty() {
        return match own {
            Some("client_secret_basic") if has_secret => "client_secret_basic",
            Some("none") => "none",
            _ if has_secret => "client_secret_post",
            _ => "none",
        };
    }
    if let Some(own) = own
        && supported.contains(&own)
    {
        for method in ["client_secret_basic", "client_secret_post", "none"] {
            if method == own && (has_secret || method == "none") {
                return method;
            }
        }
    }
    if has_secret && supported.contains(&"client_secret_basic") {
        return "client_secret_basic";
    }
    if has_secret && supported.contains(&"client_secret_post") {
        return "client_secret_post";
    }
    "none"
}

/// One request to the token endpoint (`exchangeAuthorization` / `refreshAuthorization`): the tokens, or the OAuth
/// error.
async fn token_request(
    fetch: &SharedFetch,
    endpoint: &str,
    client: &Map<String, Value>,
    metadata: Option<&Value>,
    form: Vec<(&str, String)>,
) -> Result<Map<String, Value>, Failure> {
    let request = client_request(endpoint, client, metadata, form);
    let mut response = fetch.fetch(request).await?;
    if !response.ok() {
        return Err(oauth_failure(&mut response).await);
    }
    let tokens = response.json().await?;
    let Value::Object(tokens) = tokens else {
        return Err(Failure::error(text("error.backend.mcpSignInAnswerUnreadable")));
    };
    if !tokens.get("access_token").is_some_and(Value::is_string) {
        return Err(Failure::error(text("error.backend.mcpSignInAnswerUnreadable")));
    }
    register_secret(tokens.get("access_token").and_then(Value::as_str));
    register_secret(tokens.get("refresh_token").and_then(Value::as_str));
    Ok(tokens)
}

fn client_request(
    endpoint: &str,
    client: &Map<String, Value>,
    metadata: Option<&Value>,
    mut form: Vec<(&str, String)>,
) -> FetchRequest {
    let client_id = client.get("client_id").and_then(Value::as_str).unwrap_or_default().to_owned();
    let secret = client.get("client_secret").and_then(Value::as_str).unwrap_or_default().to_owned();
    let mut request = FetchRequest { url: endpoint.to_owned(), method: "POST".to_owned(), ..FetchRequest::default() };
    request.set_header("Content-Type", "application/x-www-form-urlencoded");
    request.set_header("Accept", "application/json");
    match client_auth_method(client, metadata) {
        "client_secret_basic" => {
            let pair = format!(
                "{}:{}",
                url::form_urlencoded::byte_serialize(client_id.as_bytes()).collect::<String>(),
                url::form_urlencoded::byte_serialize(secret.as_bytes()).collect::<String>()
            );
            request.set_header("Authorization", &format!("Basic {}", base64::engine::general_purpose::STANDARD.encode(pair)));
        }
        "client_secret_post" => {
            form.push(("client_id", client_id));
            form.push(("client_secret", secret));
        }
        _ => form.push(("client_id", client_id)),
    }
    let body = url::form_urlencoded::Serializer::new(String::new()).extend_pairs(form.iter().map(|(k, v)| (*k, v.as_str()))).finish();
    request.body = Some(body.into_bytes());
    request
}

// ---------------------------------------------------------------- one sign-in (`McpSignIn`)

/// The part of a sign-in that the transport uses as its `authProvider`.
pub struct SignInCore {
    oauth: Arc<McpOAuth>,
    key: String,
    server_url: String,
    attempt: Arc<Attempt>,
    open: Opener,
    /// `openedDeepLinkRedirectUrl`.
    deep_link: Option<String>,
    grant: tokio::sync::Mutex<Option<oneshot::Receiver<Grant>>>,
}

/// The redirect addresses of one sign-in: the listener's (`own`), its `localhost` name, the `codebot://` link (only
/// after the `localhost` address got no answer) and the address that a new registration asks for (`retry`).
struct RedirectNames {
    own: String,
    localhost: Option<String>,
    deep_link: Option<String>,
    retry: Option<String>,
}

impl RedirectNames {
    /// `#otherRedirectName(address)`: `127.0.0.1` and `localhost` stand for each other.
    fn other(&self, address: Option<&str>) -> Option<String> {
        let localhost = self.localhost.as_deref()?;
        match address {
            Some(address) if address == self.own => Some(localhost.to_owned()),
            Some(address) if address == localhost => Some(self.own.clone()),
            _ => None,
        }
    }

    /// `redirectUrl` for a registered client.
    fn for_client(&self, client: &Map<String, Value>) -> String {
        let uris: Vec<String> = client
            .get("redirect_uris")
            .and_then(Value::as_array)
            .map(|uris| uris.iter().filter_map(Value::as_str).map(str::to_owned).collect())
            .unwrap_or_default();
        if let Some(deep_link) = &self.deep_link
            && uris.contains(deep_link)
        {
            return deep_link.clone();
        }
        if let Some(localhost) = &self.localhost
            && registers_address(&uris, localhost)
        {
            return localhost.clone();
        }
        if registers_address(&uris, &self.own) {
            return self.own.clone();
        }
        for address in [Some(self.own.as_str()), self.localhost.as_deref()].into_iter().flatten() {
            if let Some(callback) = callback_redirect_url(address)
                && registers_address(&uris, &callback)
            {
                return callback;
            }
        }
        self.own.clone()
    }

    /// `#withOtherRedirectNames(request)`: the addresses that a refused registration tries next.
    fn after_refusal(&self, sent: &str) -> Vec<String> {
        let Some(localhost) = &self.localhost else { return Vec::new() };
        if self.deep_link.as_deref() == Some(sent) {
            return vec![self.own.clone(), localhost.clone()];
        }
        self.other(Some(sent)).into_iter().collect()
    }

    /// `#withCallbackPath(request)`: the `/callback` path of the listener's own addresses.
    fn callback_of(&self, sent: &str) -> Option<String> {
        if sent == self.own || self.localhost.as_deref() == Some(sent) { callback_redirect_url(sent) } else { None }
    }
}

/// `localhostRedirectUrl(address)`: the `localhost` name of a `http://127.0.0.1` address.
fn localhost_redirect_url(address: &str) -> Option<String> {
    let mut url = url::Url::parse(address).ok()?;
    if url.scheme() != "http" || url.host_str() != Some("127.0.0.1") {
        return None;
    }
    url.set_host(Some("localhost")).ok()?;
    Some(url.to_string())
}

fn is_loopback_http(url: &url::Url) -> bool {
    url.scheme() == "http" && matches!(url.host_str(), Some("127.0.0.1" | "localhost"))
}

/// `callbackRedirectUrl(address)`.
fn callback_redirect_url(address: &str) -> Option<String> {
    let mut url = url::Url::parse(address).ok()?;
    if !is_loopback_http(&url) || url.path() == CALLBACK_PATH {
        return None;
    }
    url.set_path(CALLBACK_PATH);
    url.set_query(None);
    url.set_fragment(None);
    Some(url.to_string())
}

/// `registersAddress(registered, address)`: the address, or the loopback address without its port.
fn registers_address(registered: &[String], address: &str) -> bool {
    if registered.iter().any(|known| known == address) {
        return true;
    }
    let Ok(mut url) = url::Url::parse(address) else { return false };
    if !is_loopback_http(&url) || url.port().is_none() {
        return false;
    }
    let _ = url.set_port(None);
    registered.iter().any(|known| *known == url.to_string())
}

/// The redirect addresses of a registration body (`redirect_uris` with one address).
fn single_redirect(body: &Value) -> Option<String> {
    let uris = body["redirect_uris"].as_array()?;
    if uris.len() != 1 {
        return None;
    }
    uris[0].as_str().map(str::to_owned)
}

fn with_redirect(body: &Value, address: &str) -> Value {
    let mut next = body.clone();
    next["redirect_uris"] = json!([address]);
    next
}

/// `registrationErrorCode(response)` of a 400 answer.
fn registration_error_code(status: u16, body: &[u8]) -> Option<String> {
    if status != 400 {
        return None;
    }
    let parsed: Value = serde_json::from_slice(body).ok()?;
    parsed["error"].as_str().map(str::to_owned)
}

/// `McpSignIn`.
pub struct OAuthSignIn {
    core: Arc<SignInCore>,
}

impl SignInCore {
    fn flow(&self) -> std::sync::MutexGuard<'_, Flow> {
        self.attempt.flow()
    }

    fn record(&self) -> Map<String, Value> {
        self.oauth.store.read(&self.key).unwrap_or_default()
    }

    fn save(&self, part: Map<String, Value>) -> Result<(), Failure> {
        let mut record = self.record();
        for (field, value) in part {
            if value.is_null() {
                record.remove(&field);
            } else {
                record.insert(field, value);
            }
        }
        self.oauth.store.write(&self.key, record)
    }

    /// The discovery of `auth()`: the protected resource metadata, the authorization server and its metadata.
    async fn discover(&self, resource_metadata_url: Option<&str>) -> Result<(), Failure> {
        let fetch = &self.oauth.fetch;
        let resource_metadata = match resource_metadata_url {
            Some(url) => {
                let mut request = FetchRequest::get(url);
                request.set_header("MCP-Protocol-Version", crate::oauth_discovery::LATEST_PROTOCOL_VERSION);
                match fetch_within_origin(fetch, request).await {
                    Ok(mut response) if response.ok() => {
                        response.json().await.ok().filter(is_protected_resource_metadata)
                    }
                    Ok(mut response) => {
                        response.cancel_body();
                        None
                    }
                    Err(_) => None,
                }
            }
            None => discover_protected_resource(&self.server_url, fetch).await.ok(),
        };
        let named = resource_metadata
            .as_ref()
            .and_then(|metadata| metadata["authorization_servers"].as_array()?.first()?.as_str().map(str::to_owned));
        let authorization_server = match named {
            Some(server) => server,
            None => url::Url::parse(&self.server_url)
                .and_then(|url| url.join("/"))
                .map(String::from)
                .map_err(|_| Failure::type_error("Invalid URL"))?,
        };
        let server_metadata = discover_authorization_server(&authorization_server, fetch).await?;
        let selected = match resource_metadata.as_ref() {
            Some(document) => match selected_resource(&self.server_url, document) {
                Ok(selected) => selected,
                Err(other) => {
                    self.flow().other_address = other_address(&self.server_url, &other);
                    return Err(Failure::error(format!(
                        "Protected resource {other} does not match expected {} (or origin)",
                        self.server_url
                    )));
                }
            },
            None => None,
        };
        {
            let mut flow = self.flow();
            flow.authorization_server = Some(authorization_server.clone());
            flow.server_metadata = server_metadata;
            flow.resource_metadata = resource_metadata;
            flow.resource = selected;
        }
        let mut discovery = Map::new();
        discovery.insert("authorizationServerUrl".to_owned(), Value::String(authorization_server));
        if let Some(url) = resource_metadata_url {
            discovery.insert("resourceMetadataUrl".to_owned(), Value::String(url.to_owned()));
        }
        self.save(Map::from_iter([("discovery".to_owned(), Value::Object(discovery))]))
    }

    /// `clientMetadata`: CodeBot as a native app with the listener's address.
    fn client_metadata(&self, redirect: &str) -> Value {
        let flow = self.flow();
        let metadata = flow.server_metadata.as_ref();
        let methods: Vec<&str> = metadata
            .and_then(|metadata| metadata["token_endpoint_auth_methods_supported"].as_array())
            .map(|methods| methods.iter().filter_map(Value::as_str).collect())
            .unwrap_or_default();
        let mut body = json!({
            "client_name": CLIENT_NAME,
            "redirect_uris": [redirect],
            "application_type": "native",
            "grant_types": ["authorization_code", "refresh_token"],
            "response_types": ["code"],
        });
        if methods.contains(&"none") {
            body["token_endpoint_auth_method"] = json!("none");
        } else if methods.contains(&"client_secret_post") && !methods.contains(&"client_secret_basic") {
            body["token_endpoint_auth_method"] = json!("client_secret_post");
        }
        // `#authorizationServerScope()`: the server's scopes when the resource names none.
        let scope = if flow.resource_metadata.is_none() {
            metadata.and_then(|metadata| metadata["scopes_supported"].as_array()).map(|scopes| {
                scopes.iter().filter_map(Value::as_str).collect::<Vec<_>>().join(" ")
            })
        } else {
            None
        };
        let scope = scope.filter(|scope| !scope.is_empty());
        if let Some(scope) = scope.map(|scope| with_offline_access(&scope, metadata).unwrap_or(scope)) {
            body["scope"] = json!(scope);
        }
        body
    }

    /// The redirect addresses of this sign-in (`own`: the listener's address or `codebot://mcp-auth`).
    fn names(&self, own: String) -> RedirectNames {
        let localhost = localhost_redirect_url(&own);
        let unanswered = self.attempt.carried.clone();
        let deep_link = if unanswered.is_some() && unanswered == localhost { self.deep_link.clone() } else { None };
        let mut names = RedirectNames { own, localhost, deep_link, retry: None };
        names.retry = names.deep_link.clone().or_else(|| names.other(unanswered.as_deref()));
        names
    }

    /// `clientInformation()`: the saved sign-in app, a built-in client, the stored app for this listener, the client
    /// metadata document, else a new registration. The address is the redirect of the client.
    async fn client(&self, names: &RedirectNames) -> Result<(Map<String, Value>, String), Failure> {
        let issuer = self.flow().authorization_server.clone().unwrap_or_default();
        let record = self.record();
        if let Some(app) = record.get("app").and_then(Value::as_object) {
            if app.get("issuer").and_then(Value::as_str).is_some_and(|bound| !issuers_match(bound, &issuer)) {
                return Err(Failure::error(text("error.backend.mcpSignInAppIssuerChanged")));
            }
            let address = self.oauth.sign_in_app_redirect_url(&self.key);
            let Some(client) = app_information(app, &address) else {
                return Err(Failure::error(text("error.backend.mcpSignInAppClientId")));
            };
            let mut flow = self.flow();
            flow.record_secret(client.get("client_secret").and_then(Value::as_str));
            flow.from_app = true;
            return Ok((client, address));
        }
        if let Some(built_in) = built_in_client(&self.key, Some(&issuer)) {
            self.flow().built_in = true;
            return Ok((built_in_information(built_in), relay_url()));
        }
        let metadata = self.flow().server_metadata.clone();
        let registers = metadata.as_ref().is_some_and(|metadata| metadata["registration_endpoint"].is_string());
        let document_id = client_metadata_url();
        let stored = record.get("client").and_then(Value::as_object).cloned();
        if let Some(client) = stored {
            let document = client.get("client_id").and_then(Value::as_str) == Some(document_id.as_str());
            let same_issuer = client.get("issuer").and_then(Value::as_str).is_none_or(|bound| issuers_match(bound, &issuer));
            let uris: Vec<String> = client
                .get("redirect_uris")
                .and_then(Value::as_array)
                .map(|uris| uris.iter().filter_map(Value::as_str).map(str::to_owned).collect())
                .unwrap_or_default();
            // A retry after an unanswered page registers its other address first.
            let retry_needed = !document && names.retry.as_deref().is_some_and(|retry| !registers_address(&uris, retry));
            let redirect = names.for_client(&client);
            if same_issuer && !retry_needed && registers_address(&uris, &redirect) && !(document && registers) {
                self.flow().record_secret(client.get("client_secret").and_then(Value::as_str));
                return Ok((client, redirect));
            }
        }
        if metadata.is_some() && !registers && supports_document(metadata.as_ref()) {
            return Ok((self.save_document_client(&names.own)?, names.own.clone()));
        }
        let client = self.register(names).await?;
        let redirect = names.for_client(&client);
        Ok((client, redirect))
    }

    fn save_document_client(&self, redirect: &str) -> Result<Map<String, Value>, Failure> {
        let issuer = self.flow().authorization_server.clone();
        let client = document_client(redirect, issuer.as_deref());
        {
            let mut flow = self.flow();
            flow.registration_pending = false;
            flow.registration_status = None;
            flow.redirect_refused = false;
        }
        self.save(Map::from_iter([("client".to_owned(), Value::Object(client.clone()))]))?;
        Ok(client)
    }

    /// `registerClient(...)` through `watchRegistration`: a refused redirect address is tried with its other names,
    /// a refusal of the address (or a server that registers another one) with the `/callback` path. The status and
    /// the refusal stay for the probe's text.
    async fn register(&self, names: &RedirectNames) -> Result<Map<String, Value>, Failure> {
        let (endpoint, metadata) = {
            let mut flow = self.flow();
            flow.registration_pending = true;
            let metadata = flow.server_metadata.clone();
            let endpoint = match &metadata {
                Some(metadata) => metadata["registration_endpoint"].as_str().map(str::to_owned),
                None => flow
                    .authorization_server
                    .as_deref()
                    .and_then(|server| url::Url::parse(server).ok()?.join("/register").ok())
                    .map(String::from),
            };
            (endpoint, metadata)
        };
        let Some(endpoint) = endpoint else {
            return Err(Failure::error("Incompatible auth server: does not support dynamic client registration"));
        };
        let first = names.retry.clone().unwrap_or_else(|| names.own.clone());
        let body = self.client_metadata(&first);
        let send = |body: &Value| {
            let mut request = FetchRequest { url: endpoint.clone(), method: "POST".to_owned(), ..FetchRequest::default() };
            request.set_header("Content-Type", "application/json");
            request.set_header("Accept", "application/json");
            request.body = Some(body.to_string().into_bytes());
            let fetch = Arc::clone(&self.oauth.fetch);
            async move {
                let mut response = fetch.fetch(request).await?;
                let bytes = response.bytes().await.unwrap_or_default();
                Ok::<_, Failure>((response.status, response.headers.clone(), bytes, response.url.clone()))
            }
        };
        let mut sent = body.clone();
        let mut answer = send(&body).await?;
        for retry in single_redirect(&body).map(|address| names.after_refusal(&address)).unwrap_or_default() {
            let refused = registration_error_code(answer.0, &answer.2)
                .is_some_and(|code| code == "invalid_redirect_uri" || code == "invalid_client_metadata");
            if !refused {
                break;
            }
            sent = with_redirect(&body, &retry);
            answer = send(&sent).await?;
        }
        let callback = if matches!(answer.0, 401 | 403) {
            single_redirect(&body).and_then(|address| names.callback_of(&address)).map(|callback| with_redirect(&body, &callback))
        } else {
            // `replacesRedirectAddress`: the server registered another address than the one asked for.
            let asked = single_redirect(&sent);
            let registered: Option<Vec<String>> = serde_json::from_slice::<Value>(&answer.2).ok().and_then(|client| {
                client["redirect_uris"].as_array().map(|uris| uris.iter().filter_map(Value::as_str).map(str::to_owned).collect())
            });
            let replaced = (200..300).contains(&answer.0)
                && asked.as_deref().zip(registered.as_ref()).is_some_and(|(asked, uris)| !registers_address(uris, asked));
            if replaced {
                asked.and_then(|address| names.callback_of(&address)).map(|callback| with_redirect(&sent, &callback))
            } else {
                None
            }
        };
        if let Some(callback) = callback {
            let retried = send(&callback).await?;
            if (200..300).contains(&retried.0) {
                answer = retried;
            }
        }
        let (status, headers, bytes, url) = answer;
        self.flow().registration_status = Some(status);
        if matches!(status, 401 | 403) && supports_document(metadata.as_ref()) && supports_public_client(metadata.as_ref()) {
            return self.save_document_client(&names.own);
        }
        let mut response = FetchResponse::from_parts(status, headers, bytes, &url);
        if !response.ok() {
            let failure = oauth_failure(&mut response).await;
            self.flow().redirect_refused = failure.is("InvalidRedirectUriError");
            return Err(failure);
        }
        let redirect = single_redirect(&sent).unwrap_or(first);
        let information = response.json().await?;
        let Value::Object(mut client) = information else {
            return Err(Failure::error(text("error.backend.mcpSignInAnswerUnreadable")));
        };
        if !client.get("client_id").is_some_and(Value::is_string) {
            return Err(Failure::error(text("error.backend.mcpSignInAnswerUnreadable")));
        }
        if !client.get("redirect_uris").is_some_and(Value::is_array) {
            client.insert("redirect_uris".to_owned(), json!([redirect]));
        }
        // `withIssuedSecretMethod`: a secret that the server gave goes with a method that sends it.
        let has_secret = client.get("client_secret").and_then(Value::as_str).is_some_and(|secret| !secret.is_empty());
        if has_secret && client.get("token_endpoint_auth_method").and_then(Value::as_str) == Some("none") {
            let methods = metadata.as_ref().and_then(|metadata| metadata["token_endpoint_auth_methods_supported"].as_array().cloned()).unwrap_or_default();
            if let Some(method) = ["client_secret_post", "client_secret_basic"].iter().find(|name| methods.iter().any(|method| method.as_str() == Some(**name))) {
                client.insert("token_endpoint_auth_method".to_owned(), json!(method));
            }
        }
        if let Some(issuer) = self.flow().authorization_server.clone() {
            client.insert("issuer".to_owned(), Value::String(issuer));
        }
        {
            let mut flow = self.flow();
            flow.registration_pending = false;
            flow.registration_status = None;
            flow.redirect_refused = false;
            flow.record_secret(client.get("client_secret").and_then(Value::as_str));
        }
        self.save(Map::from_iter([("client".to_owned(), Value::Object(client.clone()))]))?;
        Ok(client)
    }

    /// `auth(provider, { serverUrl, resourceMetadataUrl, scope })` during a sign-in: the stored refresh token is not
    /// used, so a new authorization page opens. `Ok(false)` is `REDIRECT`.
    async fn start(&self, resource_metadata_url: Option<&str>, scope: Option<&str>) -> Result<bool, Failure> {
        self.discover(resource_metadata_url).await?;
        let Some(own) = self.oauth.redirect_url().await else {
            return Err(Failure::error(text("error.backend.mcpSignInNoBrowser")));
        };
        let names = self.names(own);
        let (client, redirect) = self.client(&names).await?;
        let (issuer, metadata, resource_scopes, resource) = {
            let flow = self.flow();
            let scopes = flow
                .resource_metadata
                .as_ref()
                .and_then(|metadata| metadata["scopes_supported"].as_array())
                .map(|scopes| scopes.iter().filter_map(Value::as_str).collect::<Vec<_>>().join(" "))
                .filter(|scopes| !scopes.is_empty());
            (flow.authorization_server.clone().unwrap_or_default(), flow.server_metadata.clone(), scopes, flow.resource.clone())
        };
        let endpoint = endpoint_of(&issuer, metadata.as_ref(), "authorization_endpoint", "/authorize")?;
        let mut page = url::Url::parse(&endpoint).map_err(|_| Failure::type_error("Invalid URL"))?;
        if !is_authorization_url_safe(&page) {
            return Err(Failure::error(text("error.backend.mcpSignInNotWebPage")));
        }
        let (verifier, challenge) = pkce();
        let client_id = client.get("client_id").and_then(Value::as_str).unwrap_or_default().to_owned();
        let client_scope = client.get("scope").and_then(Value::as_str).map(str::to_owned);
        let scope = scope.map(str::to_owned).or(resource_scopes).or(client_scope).filter(|scope| !scope.is_empty());
        let record = self.record();
        let needed = record.get("neededScope").and_then(Value::as_str).map(str::to_owned);
        let granted = record.get("tokens").and_then(|tokens| tokens["scope"].as_str()).map(str::to_owned);
        let app_scope = record
            .get("app")
            .and_then(|app| app["scope"].as_str())
            .filter(|scope| !scope.is_empty())
            .map(str::to_owned);
        let mut scope = match app_scope {
            Some(app_scope) => Some(app_scope),
            None => scope.map(|scope| with_offline_access(&scope, metadata.as_ref()).unwrap_or(scope)),
        };
        if let Some(needed) = needed
            && let Some(base) = scope.clone().or(granted)
        {
            scope = Some(scope_union(&[&base, &needed]));
        }
        {
            let mut query = page.query_pairs_mut();
            query.append_pair("response_type", "code");
            query.append_pair("client_id", &client_id);
            query.append_pair("code_challenge", &challenge);
            query.append_pair("code_challenge_method", "S256");
            query.append_pair("redirect_uri", &redirect);
            query.append_pair("state", &self.attempt.state);
            if let Some(scope) = &scope {
                query.append_pair("scope", scope);
                if scope.split_whitespace().any(|part| part == "offline_access") {
                    query.append_pair("prompt", "consent");
                }
            }
            if let Some(resource) = &resource {
                query.append_pair("resource", resource);
            }
        }
        if page.origin().ascii_serialization() == "https://accounts.google.com"
            && !crate::net::has_query_param(&page, "access_type")
        {
            page.query_pairs_mut().append_pair("access_type", "offline");
            if !crate::net::has_query_param(&page, "prompt") {
                page.query_pairs_mut().append_pair("prompt", "consent");
            }
        }
        {
            let mut flow = self.flow();
            if flow.abandoned || flow.settled {
                return Ok(false);
            }
            flow.record_secret(Some(&verifier));
            flow.verifier = Some(verifier);
            flow.client = Some(client);
            flow.redirect_uri = Some(redirect);
            flow.opened_url = Some(page.to_string());
        }
        (self.open)(page.to_string()).await.map_err(Failure::error)?;
        Ok(false)
    }

    /// The code exchange (`auth(provider, { authorizationCode })`).
    async fn exchange(&self, code: &str) -> Result<(), Failure> {
        let (issuer, metadata, client, verifier, redirect, resource) = {
            let flow = self.flow();
            (
                flow.authorization_server.clone(),
                flow.server_metadata.clone(),
                flow.client.clone(),
                flow.verifier.clone(),
                flow.redirect_uri.clone(),
                flow.resource.clone(),
            )
        };
        let (Some(issuer), Some(client), Some(verifier), Some(redirect)) = (issuer, client, verifier, redirect) else {
            return Err(Failure::error(text("error.backend.mcpSignInClientRefused")));
        };
        let endpoint = token_endpoint(&issuer, metadata.as_ref())?;
        let mut form = vec![
            ("grant_type", "authorization_code".to_owned()),
            ("code", code.to_owned()),
            ("code_verifier", verifier),
            ("redirect_uri", redirect),
        ];
        if let Some(resource) = resource {
            form.push(("resource", resource));
        }
        let mut tokens = token_request(&self.oauth.fetch, &endpoint, &client, metadata.as_ref(), form).await?;
        let (from_app, built_in) = {
            let mut flow = self.flow();
            flow.record_secret(tokens.get("access_token").and_then(Value::as_str));
            flow.record_secret(tokens.get("refresh_token").and_then(Value::as_str));
            (flow.from_app, flow.built_in)
        };
        tokens.insert("issuer".to_owned(), Value::String(issuer.clone()));
        let mut part = Map::new();
        if from_app {
            let app = self.record().get("app").and_then(Value::as_object).cloned();
            if let Some(mut app) = app
                && app.get("issuer").is_none()
                && app.get("clientId") == client.get("client_id")
            {
                app.insert("issuer".to_owned(), Value::String(issuer));
                part.insert("app".to_owned(), Value::Object(app));
            }
        } else if !built_in {
            part.insert("client".to_owned(), Value::Object(client));
        }
        part.insert("tokens".to_owned(), Value::Object(tokens));
        part.insert("obtainedAt".to_owned(), json!(now_ms()));
        part.insert("lostAt".to_owned(), Value::Null);
        part.insert("neededScope".to_owned(), Value::Null);
        self.save(part)
    }

    /// `abandon()`.
    fn abandon(&self) {
        {
            let mut flow = self.flow();
            if !flow.abandoned && !flow.settled && !flow.answered {
                let unanswered = flow.redirect_uri.clone().or_else(|| self.attempt.carried.clone());
                if let Some(unanswered) = unanswered {
                    self.oauth.unanswered.lock().unwrap_or_else(PoisonError::into_inner).insert(self.key.clone(), unanswered);
                }
            }
            flow.abandoned = true;
        }
        self.attempt.grant.lock().unwrap_or_else(PoisonError::into_inner).take();
        self.attempt.exchanged.send_if_modified(|done| {
            if done.is_some() {
                return false;
            }
            *done = Some(false);
            true
        });
        self.oauth.attempts.remove(&self.attempt);
    }

    async fn complete(&self) -> Result<(), Failure> {
        {
            let flow = self.flow();
            if flow.cancelled {
                return Err(Failure::error(text("error.backend.mcpSignInCancelled")));
            }
            if flow.abandoned {
                return Err(Failure::error(text("error.backend.mcpSignInAbandonedGeneric")));
            }
        }
        let result = self.wait_and_exchange().await;
        self.abandon();
        result
    }

    async fn wait_and_exchange(&self) -> Result<(), Failure> {
        let receiver = self.grant.lock().await.take();
        let Some(receiver) = receiver else {
            return Err(Failure::error(text("error.backend.mcpSignInAbandonedGeneric")));
        };
        let grant = match tokio::time::timeout(MCP_SIGN_IN_TIMEOUT, receiver).await {
            Err(_) => return Err(Failure::error(text("error.backend.mcpSignInTimedOut"))),
            Ok(Err(_)) => return Err(Failure::error(text("error.backend.mcpSignInAbandonedGeneric"))),
            Ok(Ok(grant)) => grant,
        };
        let code = match grant {
            Grant::Code(code) => code,
            Grant::Refused => return Err(Failure::error(text("error.backend.mcpSignInRefused"))),
            Grant::Cancelled => return Err(Failure::error(text("error.backend.mcpSignInCancelled"))),
        };
        self.flow().record_secret(Some(&code));
        let exchanged = match tokio::time::timeout(MCP_TOKEN_TIMEOUT, self.exchange(&code)).await {
            Err(_) => Err(Failure::error(text("error.backend.mcpSignInResponseTimedOut"))),
            Ok(result) => result,
        };
        if exchanged.is_err() {
            self.flow().exchange_failed = true;
        }
        let done = exchanged.is_ok();
        self.attempt.exchanged.send_if_modified(|state| {
            *state = Some(done);
            true
        });
        if done {
            self.flow().settled = true;
            for other in self.oauth.attempts.of_key(&self.key) {
                if !Arc::ptr_eq(&other, &self.attempt) {
                    other.flow().settled = true;
                    other.deliver(Grant::Cancelled);
                }
            }
        }
        exchanged
    }

    async fn begin(&self) -> Result<bool, Failure> {
        {
            let flow = self.flow();
            if flow.cancelled || flow.abandoned {
                return Ok(false);
            }
        }
        let record = self.record();
        if record.get("tokens").is_some() && record.get("neededScope").is_none() {
            return Ok(false);
        }
        let run = async {
            if names_authorization_server(&self.server_url, &self.oauth.fetch).await?.is_none() {
                return Ok(false);
            }
            Ok(!self.start(None, None).await?)
        };
        match tokio::time::timeout(MCP_TOKEN_TIMEOUT, run).await {
            Err(_) => Err(Failure::error(text("error.backend.mcpSignInResponseTimedOut"))),
            Ok(result) => result,
        }
    }
}

impl HttpAuth for SignInCore {
    /// `tokens()` during a sign-in: the stored access token (the refresh token is not used).
    fn access_token(&self) -> BoxFuture<'_, Option<String>> {
        Box::pin(async move {
            let token = self.record().get("tokens").and_then(|tokens| tokens["access_token"].as_str()).map(str::to_owned);
            self.flow().record_secret(token.as_deref());
            token
        })
    }

    fn authorize<'a>(&'a self, call: AuthCall<'a>) -> BoxFuture<'a, Result<bool, Failure>> {
        Box::pin(async move {
            if self.flow().cancelled {
                return Err(Failure::error(text("error.backend.mcpSignInCancelled")));
            }
            match tokio::time::timeout(MCP_TOKEN_TIMEOUT, self.start(call.resource_metadata_url.as_deref(), call.scope.as_deref())).await {
                Err(_) => Err(Failure::error(text("error.backend.mcpSignInResponseTimedOut"))),
                Ok(result) => result,
            }
        })
    }
}

impl McpSignIn for OAuthSignIn {
    fn provider(&self) -> Arc<dyn HttpAuth> {
        Arc::clone(&self.core) as Arc<dyn HttpAuth>
    }

    fn traffic_fetch(&self, _resource: &str) -> SharedFetch {
        Arc::clone(&self.core.oauth.fetch)
    }

    fn begin(&self) -> BoxFuture<'_, Result<bool, Failure>> {
        Box::pin(self.core.begin())
    }

    fn complete(&self) -> BoxFuture<'_, Result<(), Failure>> {
        Box::pin(self.core.complete())
    }

    fn abandon(&self) {
        self.core.abandon();
    }

    fn secrets(&self) -> Vec<String> {
        self.core.flow().secrets.clone()
    }

    fn registration_failed(&self) -> bool {
        self.core.flow().registration_pending
    }

    fn registration_unsupported(&self) -> bool {
        let flow = self.core.flow();
        flow.registration_pending
            && flow.server_metadata.as_ref().is_some_and(|metadata| metadata["registration_endpoint"].as_str().is_none())
    }

    fn sign_in_server_missing(&self) -> bool {
        let flow = self.core.flow();
        flow.registration_pending
            && flow.registration_status.is_some()
            && flow.authorization_server.is_some()
            && flow.server_metadata.is_none()
            && flow.resource_metadata.is_none()
    }

    fn other_address(&self) -> Option<String> {
        self.core.flow().other_address.clone()
    }

    fn registration_status(&self) -> Option<u16> {
        self.core.flow().registration_status
    }

    fn registration_redirect_refused(&self) -> bool {
        self.core.flow().redirect_refused
    }

    fn cancelled(&self) -> bool {
        self.core.flow().cancelled
    }

    fn exchange_failed(&self) -> bool {
        self.core.flow().exchange_failed
    }
}

/// `otherAddress`: the server's own https address on the same site, for the text that asks the user to use it.
fn other_address(requested: &str, resource: &str) -> Option<String> {
    let requested = url::Url::parse(requested).ok()?;
    let mut address = url::Url::parse(resource).ok()?;
    if address.scheme() != "https" || site(address.host_str()?) != site(requested.host_str()?) {
        return None;
    }
    let base = if address.path().ends_with('/') { address.path().to_owned() } else { format!("{}/", address.path()) };
    if format!("{}/", requested.path()).starts_with(&base) {
        address.set_path(requested.path());
    }
    address.set_query(None);
    address.set_fragment(None);
    Some(address.to_string())
}

/// The last two labels of a host name (a simple stand-in for `getDomain`).
fn site(host: &str) -> String {
    let labels: Vec<&str> = host.split('.').collect();
    labels[labels.len().saturating_sub(2)..].join(".")
}

/// `isAuthorizationUrlSafe(url)`.
fn is_authorization_url_safe(url: &url::Url) -> bool {
    url.scheme() == "https" || (url.scheme() == "http" && crate::net::is_loopback(&crate::net::hostname(url)))
}

/// `scopeWithOfflineAccess(scope, metadata)`: the scope with `offline_access` when the server offers it.
fn with_offline_access(scope: &str, metadata: Option<&Value>) -> Option<String> {
    let offered = metadata
        .and_then(|metadata| metadata["scopes_supported"].as_array())
        .is_some_and(|scopes| scopes.iter().any(|scope| scope.as_str() == Some("offline_access")));
    if !offered || scope.is_empty() || scope.split_whitespace().any(|part| part == "offline_access") {
        return None;
    }
    Some(format!("{scope} offline_access"))
}

/// `scopeUnion(...scopes)`.
fn scope_union(scopes: &[&str]) -> String {
    let mut all: Vec<&str> = Vec::new();
    for part in scopes.iter().flat_map(|scope| scope.split_whitespace()) {
        if !all.contains(&part) {
            all.push(part);
        }
    }
    all.join(" ")
}

// ---------------------------------------------------------------- the probe's view

/// `Pick<McpOAuthAuthority, "accessToken" | "signIn">` for one probe: a sign-in only with an opener.
pub struct ProbeAuth {
    pub oauth: Arc<McpOAuth>,
    pub open: Option<Opener>,
    /// The `codebot://` redirect of a sign-in with its own opener.
    pub deep_link: Option<String>,
}

impl TokenSource for ProbeAuth {
    fn access_token<'a>(&'a self, url: &'a str) -> BoxFuture<'a, Result<Option<String>, Failure>> {
        Box::pin(self.oauth.access_token(url))
    }
}

impl ProbeOAuth for ProbeAuth {
    fn sign_in(&self, url: &str) -> Option<Arc<dyn McpSignIn>> {
        let open = self.open.clone()?;
        self.oauth.sign_in(url, Some(open), self.deep_link.clone()).map(|sign_in| sign_in as Arc<dyn McpSignIn>)
    }
}

// ---------------------------------------------------------------- the listener (`startMcpOAuthRedirectServer`)

async fn start_redirect_server(
    preferred: u16,
    attempts: Arc<Attempts>,
    closed: tokio_util::sync::CancellationToken,
) -> std::io::Result<u16> {
    let listener = match tokio::net::TcpListener::bind(("127.0.0.1", preferred)).await {
        Ok(listener) => listener,
        Err(_) => tokio::net::TcpListener::bind(("127.0.0.1", 0)).await?,
    };
    let port = listener.local_addr()?.port();
    tokio::spawn(async move {
        loop {
            let accepted = tokio::select! {
                () = closed.cancelled() => return,
                accepted = listener.accept() => accepted,
            };
            let Ok((stream, _)) = accepted else { continue };
            let attempts = Arc::clone(&attempts);
            tokio::spawn(async move {
                let _ = tokio::time::timeout(EXCHANGE_WAIT + Duration::from_secs(15), serve(stream, &attempts)).await;
            });
        }
    });
    Ok(port)
}

async fn serve(mut stream: tokio::net::TcpStream, attempts: &Attempts) {
    let mut buffer = Vec::new();
    let head_end = loop {
        if let Some(index) = buffer.windows(4).position(|window| window == b"\r\n\r\n") {
            break index;
        }
        let mut chunk = [0u8; 4096];
        match stream.read(&mut chunk).await {
            Ok(0) | Err(_) => return,
            Ok(read) => buffer.extend_from_slice(&chunk[..read]),
        }
        if buffer.len() > HEADER_LIMIT {
            return;
        }
    };
    let head = String::from_utf8_lossy(&buffer[..head_end]).to_string();
    let mut lines = head.split("\r\n");
    let mut request = lines.next().unwrap_or_default().split(' ');
    let method = request.next().unwrap_or_default().to_owned();
    let target = request.next().unwrap_or_default().to_owned();
    let host = lines
        .filter_map(|line| line.split_once(':'))
        .find(|(name, _)| name.trim().eq_ignore_ascii_case("host"))
        .map(|(_, value)| value.trim().to_owned());
    let (status, key) = answer(&method, &target, host.as_deref(), attempts).await;
    let page = format!(
        "<!doctype html><html lang=\"en\"><head><meta charset=\"utf-8\"><title>CodeBot</title></head><body style=\"font-family:system-ui;padding:2rem\"><p>{}</p></body></html>",
        escape_html(&text(key))
    );
    let reason = match status {
        200 => "OK",
        400 => "Bad Request",
        403 => "Forbidden",
        404 => "Not Found",
        _ => "Method Not Allowed",
    };
    let mut out = format!(
        "HTTP/1.1 {status} {reason}\r\ncontent-type: text/html; charset=utf-8\r\ncache-control: no-store\r\nConnection: close\r\nContent-Length: {}\r\n\r\n",
        page.len()
    );
    if method != "HEAD" {
        out.push_str(&page);
    }
    let _ = stream.write_all(out.as_bytes()).await;
    let _ = stream.shutdown().await;
}

fn escape_html(text: &str) -> String {
    text.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;")
}

/// `receiveGrant(url, deliver, relayRefusal)`: the status and the text key of the page.
async fn answer(method: &str, target: &str, host: Option<&str>, attempts: &Attempts) -> (u16, &'static str) {
    let loopback = host
        .and_then(|host| url::Url::parse(&format!("http://{host}")).ok())
        .is_some_and(|url| matches!(url.host_str(), Some("127.0.0.1" | "localhost")));
    if !loopback {
        return (403, "error.mcp.redirectByName");
    }
    if !matches!(method, "GET" | "HEAD") {
        return (405, "error.mcp.redirectNotSignIn");
    }
    let Some(url) = url::Url::parse("http://127.0.0.1").ok().and_then(|base| base.join(target).ok()) else {
        return (404, "error.mcp.redirectNotSignIn");
    };
    if url.path() != REDIRECT_PATH && url.path() != CALLBACK_PATH {
        return (404, "error.mcp.redirectNotSignIn");
    }
    let state = crate::net::query_param(&url, "state").filter(|state| !state.is_empty());
    let code = crate::net::query_param(&url, "code").filter(|code| !code.is_empty());
    if crate::net::query_param(&url, "error").is_some_and(|error| !error.is_empty()) {
        if let Some(attempt) = state.as_deref().and_then(|state| attempts.by_state(state)) {
            attempt.deliver(Grant::Refused);
        }
        return (400, "error.mcp.redirectRefused");
    }
    let (Some(code), Some(state)) = (code, state) else { return (400, "error.mcp.redirectNotSignIn") };
    let Some(attempt) = attempts.by_state(&state) else { return (400, "error.mcp.redirectNoSignIn") };
    let mut exchanged = attempt.exchanged.subscribe();
    if !attempt.deliver(Grant::Code(code)) {
        return (400, "error.mcp.redirectNoSignIn");
    }
    let saved = tokio::time::timeout(EXCHANGE_WAIT, async {
        loop {
            if let Some(done) = *exchanged.borrow_and_update() {
                return done;
            }
            if exchanged.changed().await.is_err() {
                return false;
            }
        }
    })
    .await
    .unwrap_or(false);
    if saved { (200, "error.mcp.redirectSignedIn") } else { (400, "error.mcp.redirectNotSaved") }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scopes_and_resources() {
        assert_eq!(scope_union(&["a b", "b c"]), "a b c");
        let metadata = json!({ "scopes_supported": ["read", "offline_access"] });
        assert_eq!(with_offline_access("read", Some(&metadata)).as_deref(), Some("read offline_access"));
        assert_eq!(with_offline_access("read offline_access", Some(&metadata)), None);
        let document = json!({ "resource": "https://mcp.example.com/" });
        assert_eq!(
            selected_resource("https://mcp.example.com/mcp", &document),
            Ok(Some("https://mcp.example.com/".to_owned()))
        );
        assert!(selected_resource("https://other.example.com/mcp", &document).is_err());
        let (verifier, challenge) = pkce();
        assert!(verifier.len() >= 43 && challenge.len() == 43);
    }

    struct PlainCipher;

    impl RecordCipher for PlainCipher {
        fn encrypt(&self, plain: &str) -> Result<Vec<u8>, String> {
            Ok(plain.as_bytes().to_vec())
        }

        fn decrypt(&self, sealed: &[u8]) -> Result<String, String> {
            String::from_utf8(sealed.to_vec()).map_err(|error| error.to_string())
        }
    }

    #[derive(Default)]
    struct SlowTokenServer {
        asked: tokio::sync::Notify,
        answer: tokio::sync::Notify,
        revoked: Mutex<Vec<String>>,
    }

    impl crate::fetch::Fetch for SlowTokenServer {
        fn fetch(&self, request: FetchRequest) -> BoxFuture<'_, Result<FetchResponse, Failure>> {
            Box::pin(async move {
                let reply = |body: Value| {
                    let headers = vec![("content-type".to_owned(), "application/json".to_owned())];
                    Ok(FetchResponse::from_parts(200, headers, body.to_string().into_bytes(), &request.url))
                };
                match url::Url::parse(&request.url).expect("address").path() {
                    "/.well-known/oauth-authorization-server" => reply(json!({
                        "issuer": "https://sign-in.example.com",
                        "authorization_endpoint": "https://sign-in.example.com/authorize",
                        "token_endpoint": "https://sign-in.example.com/token",
                        "revocation_endpoint": "https://sign-in.example.com/revoke",
                        "response_types_supported": ["code"],
                    })),
                    "/token" => {
                        self.asked.notify_one();
                        self.answer.notified().await;
                        reply(json!({ "access_token": "access-2", "refresh_token": "refresh-2", "token_type": "Bearer" }))
                    }
                    "/revoke" => {
                        let body = request.body.clone().unwrap_or_default();
                        let token = url::form_urlencoded::parse(&body).find(|(name, _)| name == "token").map(|(_, value)| value.into_owned());
                        self.revoked.lock().unwrap_or_else(PoisonError::into_inner).extend(token);
                        reply(json!({}))
                    }
                    _ => Ok(FetchResponse::from_parts(404, vec![], vec![], &request.url)),
                }
            })
        }
    }

    #[tokio::test]
    async fn a_sign_out_during_a_token_refresh_stays_signed_out() {
        let folder = tempfile::tempdir().expect("folder");
        let server = Arc::new(SlowTokenServer::default());
        let cipher: CipherSource = Arc::new(|| Some(Arc::new(PlainCipher) as Arc<dyn RecordCipher>));
        let open: Opener = Arc::new(|_| Box::pin(async { Ok(()) }));
        let oauth = Arc::new(McpOAuth::new(folder.path().join(MCP_OAUTH_FILE), cipher, Arc::clone(&server) as SharedFetch, open));
        let address = "https://mcp.example.com/mcp";
        let key = mcp_oauth_account_key(address).expect("key");
        let record = json!({
            "client": { "client_id": "client-1", "issuer": "https://sign-in.example.com" },
            "tokens": { "access_token": "access-1", "refresh_token": "refresh-1", "issuer": "https://sign-in.example.com" },
        });
        let Value::Object(record) = record else { unreachable!() };
        oauth.store.write(&key, record).expect("saved");
        let refresh = tokio::spawn({
            let oauth = Arc::clone(&oauth);
            async move { oauth.refresh_access_token(address, "access-1").await }
        });
        server.asked.notified().await;
        oauth.sign_out(address).expect("signed out");
        server.answer.notify_one();
        assert_eq!(refresh.await.expect("ended").expect("answer"), None);
        assert!(!oauth.signed_in(address));
        assert!(oauth.store.read(&key).is_none());
        tokio::time::timeout(Duration::from_secs(5), async {
            while !server.revoked.lock().unwrap_or_else(PoisonError::into_inner).iter().any(|token| token == "refresh-2") {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("the new tokens are revoked");
    }
}
