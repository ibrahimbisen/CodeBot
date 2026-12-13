//! `SignInRelayClient` (src/main/sign-in-relay-client.ts), `signInRelayRemote` and the loopback callback server
//! (`loopback-callback-server.ts`, `listen-loopback.ts`): a sign-in that another server runs, with its page opened in
//! this computer's browser. The answer of the page comes back to a local listener on the page's own loopback address,
//! through a deep link, or as an address that the person pastes; this computer sends it to the server.
use crate::contract::{accept_empty, decode_sign_in_relay_status};
use crate::failure::{Failure, Result};
use crate::manager::BoxFuture;
use crate::sign_in::relay_callback_query;
use crate::texts::text;
use codebot_app_services::Decoder;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::sync::{OnceCell, oneshot};
use tokio_util::sync::CancellationToken;

/// `SIGN_IN_RELAY_ROUTES` (`team-protocol/sign-in-relay-v1.ts`).
pub const SIGN_IN_RELAY_STATUS: &str = "/v1/admin/sign-in-relay/status";
pub const SIGN_IN_RELAY_COMPLETE: &str = "/v1/admin/sign-in-relay/complete";
pub const SIGN_IN_RELAY_CANCEL: &str = "/v1/admin/sign-in-relay/cancel";
/// `INPUT_LIMITS.signInRelayAddress`.
const SIGN_IN_RELAY_ADDRESS: usize = 8_192;
const POLL: Duration = Duration::from_secs(1);
const FORM_BODY_LIMIT: usize = 16 * 1024;
const HEAD_LIMIT: usize = 64 * 1024;

/// `language.translate(key)` with `language.locale`: the locale and the text.
pub type Translate = Arc<dyn Fn(&str) -> (String, String) + Send + Sync>;

/// `openExternal(url)`.
pub type OpenExternal = Arc<dyn Fn(String) -> BoxFuture<Result<()>> + Send + Sync>;

/// A POST to the server's team API with the caller's decoder (`RelayPost`).
pub type RelayPost = Arc<dyn Fn(&'static str, Decoder, Value) -> BoxFuture<Result<Value>> + Send + Sync>;

/// `SignInRelayRemote`: the flow of the server (`start` gives `{ flowId }`).
pub struct RelayRemote {
    pub start: BoxFuture<Result<Value>>,
    pub post: RelayPost,
}

impl RelayRemote {
    /// `signInRelayRemote(post, start)`.
    pub fn new(post: RelayPost, start: BoxFuture<Result<Value>>) -> Self {
        Self { start, post }
    }
}

/// The calls of a started flow (`status`, `complete` and `cancel` of `SignInRelayRemote`).
struct Flow(RelayPost);

impl Flow {
    async fn status(&self, flow: &str) -> Result<Value> {
        (self.0)(SIGN_IN_RELAY_STATUS, decode_sign_in_relay_status, json!({ "flowId": flow })).await
    }

    async fn complete(&self, flow: &str, query: &str) -> Result<Value> {
        (self.0)(SIGN_IN_RELAY_COMPLETE, decode_sign_in_relay_status, json!({ "flowId": flow, "query": query })).await
    }

    async fn cancel(&self, flow: &str) -> Result<Value> {
        (self.0)(SIGN_IN_RELAY_CANCEL, accept_empty, json!({ "flowId": flow })).await
    }
}

/// `ChosenSignInPage`: the page that an agent showed, and who hears when the relay waits on it.
pub struct ChosenSignInPage {
    pub page: String,
    pub on_waiting: Box<dyn Fn(Value) + Send + Sync>,
}

/// What the relay needs from the app (`SignInRelayClientDependencies`).
#[derive(Clone)]
pub struct RelayDependencies {
    /// `openExternal(url)`.
    pub open_external: OpenExternal,
    /// `language.locale` and `language.translate(key)` for the pages of the listener.
    pub translate: Translate,
    /// `ownListener()`: the app's own loopback listener (port and paths), if any.
    pub own_listener: Arc<dyn Fn() -> Option<(u16, Vec<String>)> + Send + Sync>,
    /// `deepLinkRedirectUrl()`.
    pub deep_link_redirect_url: Arc<dyn Fn() -> Option<String> + Send + Sync>,
}

impl RelayDependencies {
    /// The dependencies with the English texts, no own listener and no deep link.
    pub fn new(open_external: Arc<dyn Fn(String) -> BoxFuture<Result<()>> + Send + Sync>) -> Self {
        Self {
            open_external,
            translate: Arc::new(|key| ("en".to_owned(), text(key))),
            own_listener: Arc::new(|| None),
            deep_link_redirect_url: Arc::new(|| None),
        }
    }
}

struct Waiting {
    id: u64,
    page: Value,
    url: String,
    state: Option<String>,
    query: Mutex<Option<oneshot::Sender<String>>>,
    done: std::sync::atomic::AtomicBool,
}

impl Waiting {
    fn receive(&self, query: String) {
        if let Some(sender) = self.query.lock().unwrap_or_else(PoisonError::into_inner).take() {
            self.done.store(true, Ordering::SeqCst);
            let _ = sender.send(query);
        }
    }

    fn accepted(&self) -> bool {
        self.done.load(Ordering::SeqCst)
    }
}

struct SharedListener {
    id: String,
    users: AtomicUsize,
    server: OnceCell<Option<LoopbackServer>>,
}

struct Inner {
    dependencies: std::sync::RwLock<RelayDependencies>,
    waiting: Mutex<Vec<(String, Vec<Arc<Waiting>>)>>,
    listeners: Mutex<HashMap<String, Arc<SharedListener>>>,
    next: AtomicU64,
}

/// `SignInRelayClient`.
#[derive(Clone)]
pub struct SignInRelayClient(Arc<Inner>);

fn safe_page(address: &str) -> Option<url::Url> {
    url::Url::parse(address).ok().filter(|url| url.scheme() == "https")
}

fn param(url: &url::Url, name: &str) -> Option<String> {
    url.query_pairs().find(|(key, _)| key == name).map(|(_, value)| value.into_owned())
}

/// `relayPageUrl(page)`.
fn relay_page_url(page: &url::Url) -> Value {
    let address = page.to_string();
    if address.encode_utf16().count() <= SIGN_IN_RELAY_ADDRESS { Value::from(address) } else { Value::Null }
}

/// `page.host`: the host with a port that is not the scheme's default.
fn page_host(page: &url::Url) -> String {
    let host = page.host_str().unwrap_or_default();
    match page.port() {
        Some(port) => format!("{host}:{port}"),
        None => host.to_owned(),
    }
}

/// `loopbackCallback(pageUrl)`: `(port, path, state)`.
fn loopback_callback(page: &url::Url) -> Option<(u16, String, Option<String>)> {
    let redirect = param(page, "redirect_uri").filter(|redirect| !redirect.is_empty())?;
    let target = url::Url::parse(&redirect).ok()?;
    if target.scheme() != "http" || !matches!(target.host_str(), Some("127.0.0.1" | "localhost")) {
        return None;
    }
    let port = target.port()?;
    Some((port, target.path().to_owned(), param(page, "state")))
}

impl SignInRelayClient {
    pub fn new(dependencies: RelayDependencies) -> Self {
        Self(Arc::new(Inner {
            dependencies: std::sync::RwLock::new(dependencies),
            waiting: Mutex::default(),
            listeners: Mutex::default(),
            next: AtomicU64::new(1),
        }))
    }

    fn dependencies(&self) -> RelayDependencies {
        self.0.dependencies.read().unwrap_or_else(PoisonError::into_inner).clone()
    }

    /// Sets what the app gives later (its own listener, the deep link address, the texts in the app's language).
    pub fn configure(&self, change: impl FnOnce(&mut RelayDependencies)) {
        change(&mut self.0.dependencies.write().unwrap_or_else(PoisonError::into_inner));
    }

    fn waiting(&self) -> std::sync::MutexGuard<'_, Vec<(String, Vec<Arc<Waiting>>)>> {
        self.0.waiting.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn newest(&self, key: &str) -> Option<Arc<Waiting>> {
        self.waiting().iter().find(|(known, _)| known == key).and_then(|(_, list)| list.last().cloned())
    }

    /// `page(key)`: the page that waits for its answer.
    pub fn page(&self, key: &str) -> Value {
        self.newest(key).filter(|waiting| !waiting.accepted()).map_or(Value::Null, |waiting| waiting.page.clone())
    }

    /// `deliver(state, query)`: the answer of a page that reached the app (listener or deep link).
    pub fn deliver(&self, state: &str, query: &str) -> bool {
        let all: Vec<Arc<Waiting>> = self.waiting().iter().flat_map(|(_, list)| list.iter().cloned()).collect();
        for waiting in all {
            if waiting.state.as_deref() != Some(state) {
                continue;
            }
            waiting.receive(query.to_owned());
            return true;
        }
        false
    }

    /// `receivesDeepLink()`.
    pub fn receives_deep_link(&self) -> bool {
        (self.dependencies().deep_link_redirect_url)().is_some()
    }

    /// `open(key)`: opens the waiting page again.
    pub async fn open(&self, key: &str) -> Result<()> {
        let Some(waiting) = self.newest(key) else { return Err(Failure::text("error.mcp.relayEnded")) };
        (self.dependencies().open_external)(waiting.url.clone()).await
    }

    /// `paste(key, address)`.
    pub fn paste(&self, key: &str, address: &str) -> Result<()> {
        let list: Vec<Arc<Waiting>> =
            self.waiting().iter().find(|(known, _)| known == key).map(|(_, list)| list.clone()).unwrap_or_default();
        if list.is_empty() {
            return Err(Failure::text("error.mcp.relayEnded"));
        }
        for candidate in list.iter().rev() {
            let Some(query) = candidate.state.as_deref().and_then(|state| relay_callback_query(address, Some(state))) else {
                continue;
            };
            if !candidate.accepted() {
                candidate.receive(query);
            }
            return Ok(());
        }
        Err(Failure::text("error.mcp.relayAddressInvalid"))
    }

    fn wait(&self, key: &str, waiting: Arc<Waiting>) {
        let mut all = self.waiting();
        match all.iter_mut().find(|(known, _)| known == key) {
            Some((_, list)) => list.push(waiting),
            None => all.push((key.to_owned(), vec![waiting])),
        }
    }

    fn forget(&self, key: &str, id: u64) {
        let mut all = self.waiting();
        if let Some(index) = all.iter().position(|(known, _)| known == key) {
            all[index].1.retain(|waiting| waiting.id != id);
            if all[index].1.is_empty() {
                all.remove(index);
            }
        }
    }

    /// `run(key, remote, chosen)`: the result of the sign-in (`McpTestResult`). `stop` ends it early (the TS fiber
    /// interrupt): the server's flow is cancelled.
    pub async fn run(&self, key: &str, remote: RelayRemote, chosen: Option<ChosenSignInPage>, stop: CancellationToken) -> Result<Value> {
        let RelayRemote { start, post } = remote;
        let remote = Flow(post);
        let flow = tokio::select! {
            flow = start => flow?,
            () = stop.cancelled() => return Err(Failure::aborted()),
        };
        let flow = flow["flowId"].as_str().unwrap_or_default().to_owned();
        let own = Arc::new(Mutex::new(None::<u64>));
        let listener = Arc::new(Mutex::new(None::<Arc<SharedListener>>));
        let body = self.run_flow(key, &remote, &flow, chosen.as_ref(), &own, &listener);
        let outcome = tokio::select! {
            outcome = body => outcome,
            () = stop.cancelled() => Err(Failure::aborted()),
        };
        let shared = listener.lock().unwrap_or_else(PoisonError::into_inner).take();
        self.release_listener(shared).await;
        if outcome.is_err() {
            let _ = remote.cancel(&flow).await;
        }
        if let Some(id) = *own.lock().unwrap_or_else(PoisonError::into_inner) {
            self.forget(key, id);
        }
        outcome
    }

    async fn run_flow(
        &self,
        key: &str,
        remote: &Flow,
        flow: &str,
        chosen: Option<&ChosenSignInPage>,
        own: &Mutex<Option<u64>>,
        held: &Mutex<Option<Arc<SharedListener>>>,
    ) -> Result<Value> {
        let first = await_page(remote, flow).await?;
        if !first["result"].is_null() {
            return Ok(first["result"].clone());
        }
        let authorize = first["authorizeUrl"].as_str().unwrap_or_default();
        let Some(page) = safe_page(authorize) else {
            return Ok(json!({ "toolCount": 0, "error": text("error.backend.mcpSignInNotWebPage") }));
        };
        if let Some(chosen) = chosen
            && Some(page.to_string()) != safe_page(&chosen.page).map(|chosen| chosen.to_string())
        {
            return Ok(json!({ "toolCount": 0, "error": text("error.team.signInRelayLinkUnknown") }));
        }
        let callback = loopback_callback(&page);
        let state = param(&page, "state").filter(|state| !state.is_empty());
        let id = self.0.next.fetch_add(1, Ordering::Relaxed);
        if state.is_none() && callback.is_none() {
            let waiting = Waiting {
                id,
                page: json!({ "authorizeHost": page_host(&page), "url": relay_page_url(&page), "listening": false, "pasteable": false }),
                url: page.to_string(),
                state: None,
                query: Mutex::new(None),
                done: false.into(),
            };
            *own.lock().unwrap_or_else(PoisonError::into_inner) = Some(id);
            self.wait(key, Arc::new(waiting));
            self.open_page(key, chosen).await;
            return await_result(remote, flow).await;
        }
        let Some(state) = state else {
            return Ok(json!({ "toolCount": 0, "error": text("error.mcp.relayNoState") }));
        };
        let (sender, receiver) = oneshot::channel::<String>();
        let shared = self.acquire_listener(callback.as_ref()).await;
        let listening = shared.is_some();
        *held.lock().unwrap_or_else(PoisonError::into_inner) = shared;
        let dependencies = self.dependencies();
        let own_listener = (dependencies.own_listener)();
        let deep_link = callback.is_none() && param(&page, "redirect_uri") == (dependencies.deep_link_redirect_url)();
        let routed = deep_link
            || callback.as_ref().is_some_and(|(port, path, _)| {
                listening || own_listener.as_ref().is_some_and(|(own, paths)| own == port && paths.contains(path))
            });
        let waiting = Waiting {
            id,
            page: json!({ "authorizeHost": page_host(&page), "url": relay_page_url(&page), "listening": routed, "pasteable": true }),
            url: page.to_string(),
            state: Some(state),
            query: Mutex::new(Some(sender)),
            done: false.into(),
        };
        *own.lock().unwrap_or_else(PoisonError::into_inner) = Some(id);
        self.wait(key, Arc::new(waiting));
        self.open_page(key, chosen).await;
        let query = tokio::select! {
            query = receiver => match query {
                Ok(query) => query,
                Err(_) => return await_result(remote, flow).await,
            },
            result = await_result(remote, flow) => return result,
        };
        let completed = remote.complete(flow, &query).await?;
        if !completed["result"].is_null() {
            return Ok(completed["result"].clone());
        }
        await_result(remote, flow).await
    }

    /// `#openPage(key, chosen)`.
    async fn open_page(&self, key: &str, chosen: Option<&ChosenSignInPage>) {
        let Some(waiting) = self.newest(key) else { return };
        let opened = match (self.dependencies().open_external)(waiting.url.clone()).await {
            Ok(()) => true,
            Err(failure) => {
                tracing::warn!(target: "sign-in-relay-client", "CodeBot could not open a relayed sign-in page: {}", crate::secrets::redact(&failure.message));
                false
            }
        };
        if let Some(chosen) = chosen {
            let mut page = waiting.page.clone();
            page["listening"] = Value::Bool(page["listening"] == true && opened);
            (chosen.on_waiting)(page);
        }
    }

    /// `#acquireListener(callback)`.
    async fn acquire_listener(&self, callback: Option<&(u16, String, Option<String>)>) -> Option<Arc<SharedListener>> {
        let own = (self.dependencies().own_listener)();
        let (port, path, _) = callback?;
        if own.as_ref().is_some_and(|(own, paths)| own == port && paths.contains(path)) {
            return None;
        }
        let id = format!("{port}{path}");
        let shared = {
            let mut listeners = self.0.listeners.lock().unwrap_or_else(PoisonError::into_inner);
            Arc::clone(listeners.entry(id.clone()).or_insert_with(|| {
                Arc::new(SharedListener { id: id.clone(), users: AtomicUsize::new(0), server: OnceCell::new() })
            }))
        };
        shared.users.fetch_add(1, Ordering::SeqCst);
        let client = self.clone();
        let (port, path) = (*port, path.clone());
        let started = shared
            .server
            .get_or_init(|| async move {
                let deliver = client.clone();
                let translate = Arc::clone(&client.dependencies().translate);
                let receive: Receive = Arc::new(move |url: &url::Url| {
                    let state = param(url, "state");
                    let query = url.query().unwrap_or_default().to_owned();
                    if state.is_some_and(|state| deliver.deliver(&state, &query)) {
                        (200, "error.mcp.redirectRelayed")
                    } else {
                        (400, "error.mcp.redirectNoSignIn")
                    }
                });
                match LoopbackServer::start(port, vec![path], receive, translate).await {
                    Ok(server) => Some(server),
                    Err(error) => {
                        tracing::warn!(target: "sign-in-relay-client", "CodeBot could not listen for a relayed sign-in, so only a pasted address works: {error}");
                        None
                    }
                }
            })
            .await
            .is_some();
        if started {
            return Some(shared);
        }
        self.release_listener(Some(shared)).await;
        None
    }

    /// `#releaseListener(shared)`.
    async fn release_listener(&self, shared: Option<Arc<SharedListener>>) {
        let Some(shared) = shared else { return };
        if shared.users.fetch_sub(1, Ordering::SeqCst) > 1 {
            return;
        }
        {
            let mut listeners = self.0.listeners.lock().unwrap_or_else(PoisonError::into_inner);
            if listeners.get(&shared.id).is_some_and(|known| Arc::ptr_eq(known, &shared)) {
                listeners.remove(&shared.id);
            }
        }
        if let Some(Some(server)) = shared.server.get() {
            server.close();
        }
    }
}

/// `awaitPage(remote, flowId)`.
async fn await_page(remote: &Flow, flow: &str) -> Result<Value> {
    loop {
        let status = remote.status(flow).await?;
        if !status["result"].is_null() || status["authorizeUrl"].as_str().is_some_and(|url| !url.is_empty()) {
            return Ok(status);
        }
        tokio::time::sleep(POLL).await;
    }
}

/// `awaitResult(remote, flowId)`.
async fn await_result(remote: &Flow, flow: &str) -> Result<Value> {
    loop {
        let status = remote.status(flow).await?;
        if !status["result"].is_null() {
            return Ok(status["result"].clone());
        }
        tokio::time::sleep(POLL).await;
    }
}

/// `CallbackAnswer`: the status and the text key of the page.
type Receive = Arc<dyn Fn(&url::Url) -> (u16, &'static str) + Send + Sync>;

/// `startLoopbackCallbackServer` on an exact port of `127.0.0.1`.
pub struct LoopbackServer {
    pub port: u16,
    stop: CancellationToken,
}

fn is_loopback_host(host: Option<&str>) -> bool {
    let Some(host) = host.filter(|host| !host.is_empty()) else { return false };
    url::Url::parse(&format!("http://{host}")).ok().is_some_and(|url| matches!(url.host_str(), Some("127.0.0.1" | "localhost")))
}

fn reason(status: u16) -> &'static str {
    match status {
        200 => "OK",
        400 => "Bad Request",
        403 => "Forbidden",
        404 => "Not Found",
        405 => "Method Not Allowed",
        _ => "Internal Server Error",
    }
}

/// `callbackPage(locale, message)`.
fn callback_page(locale: &str, message: &str) -> String {
    format!(
        "<!doctype html><html lang=\"{locale}\"><head><meta charset=\"utf-8\"><title>CodeBot</title></head><body style=\"font-family:system-ui;padding:2rem\"><p>{message}</p></body></html>"
    )
}

impl LoopbackServer {
    async fn start(
        port: u16,
        paths: Vec<String>,
        receive: Receive,
        translate: Translate,
    ) -> std::io::Result<Self> {
        let listener = TcpListener::bind(("127.0.0.1", port)).await?;
        let port = listener.local_addr()?.port();
        let stop = CancellationToken::new();
        let accepting = stop.clone();
        let paths = Arc::new(paths);
        tokio::spawn(async move {
            loop {
                let socket = tokio::select! {
                    accepted = listener.accept() => match accepted {
                        Ok((socket, _)) => socket,
                        Err(_) => continue,
                    },
                    () = accepting.cancelled() => return,
                };
                let (paths, receive, translate, closing) = (Arc::clone(&paths), Arc::clone(&receive), Arc::clone(&translate), accepting.clone());
                tokio::spawn(async move {
                    tokio::select! {
                        () = answer(socket, &paths, &receive, &translate) => {}
                        () = closing.cancelled() => {}
                    }
                });
            }
        });
        Ok(Self { port, stop })
    }

    /// `close()`: no new connection, and the open ones end.
    pub fn close(&self) {
        self.stop.cancel();
    }
}

async fn answer(
    mut socket: tokio::net::TcpStream,
    paths: &[String],
    receive: &Receive,
    translate: &Translate,
) {
    let mut buffer = Vec::new();
    let mut chunk = [0u8; 4096];
    let head_end = loop {
        if let Some(end) = buffer.windows(4).position(|window| window == b"\r\n\r\n") {
            break end + 4;
        }
        if buffer.len() > HEAD_LIMIT {
            return;
        }
        match socket.read(&mut chunk).await {
            Ok(0) | Err(_) => return,
            Ok(read) => buffer.extend_from_slice(&chunk[..read]),
        }
    };
    let head = String::from_utf8_lossy(&buffer[..head_end]).into_owned();
    let mut lines = head.split("\r\n");
    let first = lines.next().unwrap_or_default();
    let mut parts = first.split(' ');
    let method = parts.next().unwrap_or_default().to_owned();
    let target = parts.next().unwrap_or("/").to_owned();
    let headers: Vec<(String, String)> = lines
        .take_while(|line| !line.is_empty())
        .filter_map(|line| line.split_once(':').map(|(name, value)| (name.trim().to_ascii_lowercase(), value.trim().to_owned())))
        .collect();
    let header = |name: &str| headers.iter().find(|(known, _)| known == name).map(|(_, value)| value.as_str());
    let checked = check_request(&method, &target, header("host"), paths);
    let (status, key) = match checked {
        Err(answer) => answer,
        Ok(mut url) if method == "POST" => {
            let form_type = header("content-type")
                .and_then(|value| value.split(';').next())
                .map(|value| value.trim().to_ascii_lowercase());
            let length = header("content-length").and_then(|value| value.parse::<usize>().ok()).unwrap_or(0);
            let mut body = buffer[head_end..].to_vec();
            let form = if form_type.as_deref() == Some("application/x-www-form-urlencoded") && length <= FORM_BODY_LIMIT {
                while body.len() < length {
                    match socket.read(&mut chunk).await {
                        Ok(0) | Err(_) => break,
                        Ok(read) => body.extend_from_slice(&chunk[..read]),
                    }
                }
                (body.len() >= length).then(|| String::from_utf8_lossy(&body[..length]).into_owned())
            } else {
                None
            };
            match form {
                None => {
                    tracing::warn!(target: "loopback-callback-server", "A sign-in callback was posted with a body that CodeBot cannot read.");
                    (400, "error.mcp.redirectNotSignIn")
                }
                Some(form) => {
                    let pairs: Vec<(String, String)> = url::form_urlencoded::parse(form.as_bytes()).into_owned().collect();
                    for (name, value) in pairs {
                        let mut kept: Vec<(String, String)> =
                            url.query_pairs().into_owned().filter(|(known, _)| *known != name).collect();
                        let position = url.query_pairs().position(|(known, _)| known == name).unwrap_or(kept.len());
                        kept.insert(position.min(kept.len()), (name, value));
                        url.query_pairs_mut().clear().extend_pairs(kept);
                    }
                    receive(&url)
                }
            }
        }
        Ok(url) => receive(&url),
    };
    let (locale, message) = translate(key);
    let page = callback_page(&locale, &message);
    let mut response = format!(
        "HTTP/1.1 {status} {}\r\ncontent-type: text/html; charset=utf-8\r\ncache-control: no-store\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
        reason(status),
        page.len()
    );
    if method != "HEAD" {
        response.push_str(&page);
    }
    let _ = socket.write_all(response.as_bytes()).await;
    let _ = socket.shutdown().await;
}

/// `checkCallbackRequest(method, target, host, paths)`.
fn check_request(method: &str, target: &str, host: Option<&str>, paths: &[String]) -> std::result::Result<url::Url, (u16, &'static str)> {
    if !is_loopback_host(host) {
        return Err((403, "error.mcp.redirectByName"));
    }
    if !matches!(method, "GET" | "HEAD" | "POST") {
        return Err((405, "error.mcp.redirectNotSignIn"));
    }
    let base = url::Url::parse("http://127.0.0.1").expect("base address");
    let Ok(url) = base.join(target) else { return Err((404, "error.mcp.redirectNotSignIn")) };
    if !paths.iter().any(|path| path == url.path()) {
        return Err((404, "error.mcp.redirectNotSignIn"));
    }
    Ok(url)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicBool;

    fn client(opened: Arc<Mutex<Vec<String>>>) -> SignInRelayClient {
        SignInRelayClient::new(RelayDependencies::new(Arc::new(move |url| {
            opened.lock().unwrap().push(url);
            Box::pin(async { Ok(()) })
        })))
    }

    fn remote(statuses: Arc<Mutex<Vec<Value>>>, posted: Arc<Mutex<Vec<(String, Value)>>>) -> RelayRemote {
        let post: RelayPost = Arc::new(move |path, decode, body| {
            posted.lock().unwrap().push((path.to_owned(), body));
            let next = if path == SIGN_IN_RELAY_CANCEL {
                Value::Null
            } else {
                let mut statuses = statuses.lock().unwrap();
                if statuses.len() > 1 { statuses.remove(0) } else { statuses[0].clone() }
            };
            Box::pin(async move { decode(&next).map_err(Failure::message) })
        });
        RelayRemote::new(post, Box::pin(async { Ok(json!({ "flowId": "f1" })) }))
    }

    #[tokio::test]
    async fn a_pasted_address_finishes_the_server_sign_in() {
        let opened = Arc::new(Mutex::new(Vec::new()));
        let relay = client(Arc::clone(&opened));
        let page = "https://auth.test/authorize?state=s1&redirect_uri=http%3A%2F%2Flocalhost%3A1%2Fcb";
        let statuses = Arc::new(Mutex::new(vec![
            json!({ "authorizeUrl": page, "callback": null, "result": null }),
            json!({ "authorizeUrl": page, "callback": null, "result": null }),
            json!({ "authorizeUrl": null, "callback": null, "result": { "toolCount": 0, "error": null } }),
        ]));
        let posted = Arc::new(Mutex::new(Vec::new()));
        let run = {
            let relay = relay.clone();
            let remote = remote(statuses, Arc::clone(&posted));
            tokio::spawn(async move { relay.run("k", remote, None, CancellationToken::new()).await })
        };
        while relay.page("k").is_null() {
            tokio::task::yield_now().await;
        }
        assert_eq!(relay.page("k")["pasteable"], true);
        assert_eq!(relay.paste("k", "http://localhost:1/cb?code=x&state=other").unwrap_err().message, text("error.mcp.relayAddressInvalid"));
        relay.paste("k", "http://localhost:1/cb?code=x&state=s1").unwrap();
        assert_eq!(run.await.unwrap().unwrap(), json!({ "toolCount": 0, "error": null }));
        assert_eq!(opened.lock().unwrap().as_slice(), [page.to_owned()]);
        let posted = posted.lock().unwrap();
        assert!(posted.iter().any(|(path, body)| path == SIGN_IN_RELAY_COMPLETE && body["query"] == "code=x&state=s1"));
        assert_eq!(relay.paste("k", "x").unwrap_err().message, text("error.mcp.relayEnded"));
    }

    #[tokio::test]
    async fn a_stopped_relay_cancels_the_flow() {
        let relay = client(Arc::default());
        let page = "https://auth.test/authorize?state=s1&redirect_uri=https%3A%2F%2Fapp.test%2Fcb";
        let statuses = Arc::new(Mutex::new(vec![json!({ "authorizeUrl": page, "callback": null, "result": null })]));
        let posted = Arc::new(Mutex::new(Vec::new()));
        let stop = CancellationToken::new();
        let run = {
            let (relay, remote, stop) = (relay.clone(), remote(statuses, Arc::clone(&posted)), stop.clone());
            tokio::spawn(async move { relay.run("k", remote, None, stop).await })
        };
        while relay.page("k").is_null() {
            tokio::task::yield_now().await;
        }
        stop.cancel();
        assert!(run.await.unwrap().unwrap_err().aborted);
        assert!(posted.lock().unwrap().iter().any(|(path, _)| path == SIGN_IN_RELAY_CANCEL));
        assert!(relay.page("k").is_null());
    }

    #[tokio::test]
    async fn the_listener_answers_on_loopback_names_only() {
        let delivered = Arc::new(AtomicBool::new(false));
        let seen = Arc::clone(&delivered);
        let receive: Receive = Arc::new(move |url| {
            seen.store(url.query() == Some("code=1&state=s"), Ordering::SeqCst);
            (200, "error.mcp.redirectRelayed")
        });
        let server = LoopbackServer::start(0, vec!["/cb".into()], receive, Arc::new(|key| ("en".into(), text(key)))).await.unwrap();
        let ask = |request: String| async move {
            let mut socket = tokio::net::TcpStream::connect(("127.0.0.1", server.port)).await.unwrap();
            socket.write_all(request.as_bytes()).await.unwrap();
            let mut answer = String::new();
            socket.read_to_string(&mut answer).await.unwrap();
            answer
        };
        let answer = ask("GET /cb?code=1&state=s HTTP/1.1\r\nHost: localhost:9\r\n\r\n".into()).await;
        assert!(answer.starts_with("HTTP/1.1 200"), "{answer}");
        assert!(answer.contains(&text("error.mcp.redirectRelayed")));
        assert!(delivered.load(Ordering::SeqCst));
        assert!(ask("GET /cb HTTP/1.1\r\nHost: example.test\r\n\r\n".into()).await.starts_with("HTTP/1.1 403"));
        assert!(ask("GET /other HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n".into()).await.starts_with("HTTP/1.1 404"));
        assert!(ask("PUT /cb HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n".into()).await.starts_with("HTTP/1.1 405"));
        let posted = ask("POST /cb HTTP/1.1\r\nHost: 127.0.0.1\r\ncontent-type: application/x-www-form-urlencoded\r\ncontent-length: 14\r\n\r\ncode=1&state=s".into()).await;
        assert!(posted.starts_with("HTTP/1.1 200"), "{posted}");
        server.close();
    }
}
