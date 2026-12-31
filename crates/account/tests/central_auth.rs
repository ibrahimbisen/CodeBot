//! `CentralAuthManager` against an account service that answers in the test (no network): the states and their
//! order, the stored session file, the errors with their references, and the browser sign-in through the listener.
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use base64::Engine;
use codebot_account::cipher::SessionCipher;
use codebot_account::http::{FetchError, Request, Response, Transport};
use codebot_account::mobile_connect::HostBinding;
use codebot_account::ports::SignInBrowser;
use codebot_account::{AuthError, CentralAuth, Options, texts};
use serde_json::{Value, json};
use sha2::Digest;

type Route = Box<dyn Fn(&Request) -> Result<Response, FetchError> + Send + Sync>;

struct Service {
    route: Mutex<Route>,
    log: Mutex<Vec<Request>>,
}

impl Service {
    fn new(route: impl Fn(&Request) -> Result<Response, FetchError> + Send + Sync + 'static) -> Arc<Self> {
        Arc::new(Self { route: Mutex::new(Box::new(route)), log: Mutex::new(Vec::new()) })
    }

    fn set(&self, route: impl Fn(&Request) -> Result<Response, FetchError> + Send + Sync + 'static) {
        *self.route.lock().unwrap() = Box::new(route);
    }

    fn paths(&self) -> Vec<String> {
        self.log.lock().unwrap().iter().map(|r| format!("{} {}", r.method, path_of(r))).collect()
    }

    fn last(&self, method: &str, path: &str) -> Request {
        self.log.lock().unwrap().iter().rev().find(|r| r.method == method && path_of(r) == path).cloned().expect("request")
    }
}

fn path_of(request: &Request) -> String {
    match request.url.query() {
        Some(query) => format!("{}?{query}", request.url.path()),
        None => request.url.path().to_owned(),
    }
}

#[async_trait]
impl Transport for Service {
    async fn fetch(&self, request: Request) -> Result<Response, FetchError> {
        self.log.lock().unwrap().push(request.clone());
        (self.route.lock().unwrap())(&request)
    }
}

fn reply(status: u16, body: Value) -> Result<Response, FetchError> {
    Ok(Response {
        status,
        headers: vec![("content-type".into(), "application/json".into())],
        body: if body.is_null() { Vec::new() } else { body.to_string().into_bytes() },
    })
}

fn user(name: &str) -> Value {
    json!({ "id": "user-1", "email": "ada@example.com", "name": name, "avatarUrl": "/avatars/1.png", "analyticsEnabled": true })
}

fn resolved(name: &str) -> Value {
    json!({ "id": "user-1", "email": "ada@example.com", "name": name, "avatarUrl": "https://api.example.com/avatars/1.png", "analyticsEnabled": true })
}

#[derive(Default)]
struct TestCipher {
    no_storage: AtomicBool,
    keyring_changed: AtomicBool,
    silent: AtomicBool,
    opens_at_the_next_read: AtomicBool,
}

impl SessionCipher for TestCipher {
    fn can_persist(&self) -> bool {
        !self.no_storage.load(Ordering::SeqCst)
    }
    fn encrypt(&self, plain: &str) -> Result<Vec<u8>, AuthError> {
        Ok([b"enc:".as_slice(), plain.as_bytes()].concat())
    }
    fn decrypt(&self, sealed: &[u8]) -> Result<String, AuthError> {
        sealed
            .strip_prefix(b"enc:")
            .map(|plain| String::from_utf8_lossy(plain).into_owned())
            .ok_or_else(|| AuthError::message("Error while decrypting the ciphertext provided to safeStorage.decryptString."))
    }
    fn keyring_changed(&self) -> bool {
        self.keyring_changed.load(Ordering::SeqCst)
    }
    fn store_silent(&self) -> bool {
        self.silent.load(Ordering::SeqCst)
    }
    fn read_again(&self) {
        if self.opens_at_the_next_read.load(Ordering::SeqCst) {
            self.no_storage.store(false, Ordering::SeqCst);
        }
    }
}

struct Setup {
    _folder: tempfile::TempDir,
    file: PathBuf,
    cipher: Arc<TestCipher>,
    service: Arc<Service>,
}

impl Setup {
    fn new(service: Arc<Service>) -> Self {
        let folder = tempfile::tempdir().unwrap();
        let file = folder.path().join("codebot-central-auth-v1.bin");
        Self { _folder: folder, file, cipher: Arc::new(TestCipher::default()), service }
    }

    fn options(&self, api_url: Option<&str>) -> Options {
        let mut options = Options::new(self.file.clone(), self.cipher.clone(), self.service.clone());
        options.api_url = api_url.map(str::to_owned);
        options.startup_retry_window = Duration::from_millis(300);
        options.startup_request_timeout = Duration::from_millis(100);
        options.startup_retry_delays = vec![Duration::from_millis(10)];
        options
    }

    fn auth(&self) -> (CentralAuth, Arc<Mutex<Vec<Value>>>) {
        let auth = CentralAuth::new(self.options(Some("https://api.example.com")));
        let events = Arc::new(Mutex::new(Vec::new()));
        let log = events.clone();
        auth.subscribe(Arc::new(move |state: &Value| log.lock().unwrap().push(state.clone())));
        (auth, events)
    }

    fn store(&self, plain: &str) {
        std::fs::write(&self.file, base64::engine::general_purpose::STANDARD.encode([b"enc:".as_slice(), plain.as_bytes()].concat())).unwrap();
    }

    fn stored(&self) -> Option<Value> {
        let text = std::fs::read_to_string(&self.file).ok()?;
        let sealed = base64::engine::general_purpose::STANDARD.decode(text).unwrap();
        Some(serde_json::from_slice(sealed.strip_prefix(b"enc:").unwrap()).unwrap())
    }
}

async fn settle() {
    tokio::time::sleep(Duration::from_millis(60)).await;
}

#[tokio::test]
async fn an_unconfigured_app_is_signed_out_and_cannot_fetch() {
    let setup = Setup::new(Service::new(|_| reply(200, json!({}))));
    let auth = CentralAuth::new(setup.options(None));
    assert_eq!(auth.get_state(), json!({ "status": "loading" }));
    assert_eq!(auth.initialize().await, json!({ "status": "signed_out" }));
    assert_eq!(
        auth.sign_in(),
        json!({ "status": "browser_sign_in", "issue": { "code": "account_service_not_configured", "message": texts::ACCOUNT_SERVICE_NOT_CONFIGURED } })
    );
    let error = auth.request_authorized("/v1/me", codebot_account::Init::method("GET"), None).await.unwrap_err();
    assert_eq!(error.text(), texts::SIGN_IN_REQUIRED);
    assert_eq!(error.to_rpc().data.unwrap()["reference"], "http/401/unauthorized");
    assert!(setup.service.paths().is_empty());
}

#[tokio::test]
async fn without_a_session_the_start_is_signed_out_at_once() {
    let setup = Setup::new(Service::new(|_| reply(200, json!({ "ok": true }))));
    let (auth, events) = setup.auth();
    assert_eq!(auth.initialize().await, json!({ "status": "signed_out" }));
    assert_eq!(*events.lock().unwrap(), vec![json!({ "status": "loading" }), json!({ "status": "signed_out" })]);
    assert!(setup.service.paths().is_empty(), "{:?}", setup.service.paths());
}

/// A stored session that the start confirms with `/v1/me` (the start does not wait for the service without one).
fn confirming_auth(setup: &Setup) -> CentralAuth {
    setup.store(&json!({ "version": 2, "sessionToken": "token-1", "teamHostTokens": {}, "user": resolved("Ada") }).to_string());
    let mut options = setup.options(Some("https://api.example.com"));
    options.confirm_session_at_start = true;
    CentralAuth::new(options)
}

#[tokio::test]
async fn an_unavailable_service_is_an_error_with_a_reference() {
    let setup = Setup::new(Service::new(|_| {
        Ok(Response { status: 503, headers: vec![("Retry-After".into(), "7".into())], body: b"down".to_vec() })
    }));
    let auth = confirming_auth(&setup);
    let state = auth.initialize().await;
    assert_eq!(
        serde_json::to_string(&state).unwrap(),
        serde_json::to_string(&json!({ "status": "error", "issue": {
            "code": "auth_api_unavailable", "message": texts::service_status(503), "reference": "auth/http/503/auth_api_error", "retryAfterSeconds": 7,
        } }))
        .unwrap()
    );
    assert!(setup.service.paths().len() > 1, "the start tries again: {:?}", setup.service.paths());
    auth.dispose().await;

    let cases: [(FetchError, &str, Option<&str>); 3] = [
        (FetchError::Network(Some("ERR_CONNECTION_REFUSED".into())), texts::SERVICE_UNREACHABLE, Some("auth/network/ERR_CONNECTION_REFUSED")),
        (FetchError::Network(None), texts::SERVICE_UNREACHABLE, Some("auth/network")),
        (FetchError::Timeout, texts::SERVICE_TIMEOUT, Some("auth/timeout")),
    ];
    for (failure, message, reference) in cases {
        let setup = Setup::new(Service::new(move |_| Err(failure.clone())));
        let auth = confirming_auth(&setup);
        let state = auth.initialize().await;
        assert_eq!(state["issue"]["message"], message);
        assert_eq!(state["issue"]["reference"].as_str(), reference);
        auth.dispose().await;
    }
}

#[tokio::test]
async fn a_filter_page_or_an_intercepted_certificate_is_a_blocked_network() {
    let page = || Ok(Response { status: 200, headers: vec![("Content-Type".into(), "TEXT/HTML; charset=utf-8".into())], body: b"<html>".to_vec() });
    for route in [Box::new(move |_: &Request| page()) as Route, Box::new(|_: &Request| Err(FetchError::Network(Some("ERR_CERT_AUTHORITY_INVALID".into()))))] {
        let setup = Setup::new(Service::new(route));
        let auth = confirming_auth(&setup);
        let state = auth.initialize().await;
        assert_eq!(state, json!({ "status": "error", "issue": { "code": "auth_api_unavailable", "message": texts::network_blocked("api.example.com") } }));
        assert_eq!(setup.service.paths().len(), 1, "a blocked network is not tried again at once");
        auth.dispose().await;
    }
    let cloudflare = Setup::new(Service::new(|_| {
        Ok(Response { status: 200, headers: vec![("content-type".into(), "text/html".into()), ("CF-Ray".into(), "1".into())], body: b"<html>".to_vec() })
    }));
    let auth = confirming_auth(&cloudflare);
    assert_eq!(auth.initialize().await["issue"]["message"], texts::SERVICE_UNAVAILABLE);
    auth.dispose().await;
}

#[tokio::test]
async fn a_client_error_of_the_service_is_its_issue() {
    let setup = Setup::new(Service::new(|_| reply(403, json!({ "error": { "code": "region_blocked", "message": "Not here.", "reference": "auth/region" } }))));
    let auth = confirming_auth(&setup);
    assert_eq!(
        serde_json::to_string(&auth.initialize().await).unwrap(),
        r#"{"status":"error","issue":{"code":"region_blocked","message":"Not here.","reference":"auth/region"}}"#
    );
    assert_eq!(setup.service.paths().len(), 1);
    setup.service.set(|_| reply(429, json!({ "error": { "code": "slow_down", "message": "Wait." } })));
    assert_eq!(
        serde_json::to_string(&auth.retry().await).unwrap(),
        r#"{"status":"error","issue":{"code":"slow_down","message":"Wait.","reference":"auth/http/429/slow_down"}}"#
    );
}

#[tokio::test]
async fn a_stored_user_signs_in_at_once_and_is_confirmed_later() {
    let setup = Setup::new(Service::new(|request| match request.url.path() {
        "/v1/me" => reply(200, json!({ "id": "user-1", "email": "ada@example.com", "name": "Ada L", "avatarUrl": "/avatars/1.png", "analyticsEnabled": true })),
        _ => reply(404, Value::Null),
    }));
    let host = "123e4567-e89b-12d3-a456-426614174000";
    setup.store(
        &json!({
            "version": 2, "sessionToken": "token-1",
            "teamHostTokens": { host.to_uppercase(): "m".repeat(40), "bad": "m".repeat(40) },
            "user": resolved("Ada"),
        })
        .to_string(),
    );
    let (auth, events) = setup.auth();
    assert_eq!(auth.initialize().await, json!({ "status": "signed_in", "user": resolved("Ada") }));
    settle().await;
    assert_eq!(auth.get_state(), json!({ "status": "signed_in", "user": resolved("Ada L") }));
    assert_eq!(events.lock().unwrap().len(), 3);
    assert_eq!(setup.service.last("GET", "/v1/me").header("authorization"), Some("Bearer token-1"));
    assert_eq!(auth.host_site_credential(host), Some(json!({ "hostId": host, "machineToken": "m".repeat(40) })));
    let stored = setup.stored().unwrap();
    assert_eq!(
        serde_json::to_string(&stored).unwrap(),
        serde_json::to_string(&json!({ "version": 2, "sessionToken": "token-1", "teamHostTokens": { host: "m".repeat(40) }, "user": resolved("Ada L") }))
            .unwrap()
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(std::fs::metadata(&setup.file).unwrap().permissions().mode() & 0o777, 0o600);
    }
    auth.dispose().await;
}

#[tokio::test]
async fn a_revoked_stored_session_signs_out() {
    let setup = Setup::new(Service::new(|_| reply(401, json!({ "error": { "code": "unauthorized", "message": "No." } }))));
    setup.store(&json!({ "version": 2, "sessionToken": "token-1", "teamHostTokens": {}, "user": resolved("Ada") }).to_string());
    let (auth, _) = setup.auth();
    assert_eq!(auth.initialize().await["status"], "signed_in");
    settle().await;
    assert_eq!(auth.get_state(), json!({ "status": "signed_out" }));
    assert!(!setup.file.exists());
    auth.dispose().await;
}

#[tokio::test]
async fn an_old_bare_token_is_checked_with_the_service() {
    let setup = Setup::new(Service::new(|_| reply(200, user("Ada"))));
    setup.store("legacy-token");
    let (auth, _) = setup.auth();
    assert_eq!(auth.initialize().await, json!({ "status": "signed_in", "user": resolved("Ada") }));
    assert_eq!(setup.service.last("GET", "/v1/me").header("Authorization"), Some("Bearer legacy-token"));
    settle().await;
    assert_eq!(setup.stored().unwrap()["sessionToken"], "legacy-token");
    setup.service.set(|_| reply(401, Value::Null));
    let fresh = Setup::new(Service::new(|_| reply(401, Value::Null)));
    fresh.store("legacy-token");
    let (other, _) = fresh.auth();
    assert_eq!(other.initialize().await, json!({ "status": "signed_out" }));
    assert!(!fresh.file.exists());
    auth.dispose().await;
}

#[tokio::test]
async fn a_silent_password_store_gives_its_reason_and_keeps_the_stored_session() {
    let setup = Setup::new(Service::new(|_| reply(200, json!({}))));
    setup.store("legacy-token");
    setup.cipher.no_storage.store(true, Ordering::SeqCst);
    setup.cipher.silent.store(true, Ordering::SeqCst);
    let (auth, _) = setup.auth();
    assert_eq!(auth.initialize().await, json!({ "status": "signed_out", "reason": "secret_store_unanswered" }));
    assert!(setup.file.exists());
    auth.dispose().await;
}

#[tokio::test]
async fn a_retry_reads_the_password_store_again_and_restores_the_session() {
    let setup = Setup::new(Service::new(|request| match request.url.path() {
        "/v1/me" => reply(200, user("Ada")),
        _ => reply(404, Value::Null),
    }));
    setup.store("legacy-token");
    setup.cipher.no_storage.store(true, Ordering::SeqCst);
    setup.cipher.opens_at_the_next_read.store(true, Ordering::SeqCst);
    let (auth, _) = setup.auth();
    assert_eq!(auth.initialize().await["status"], "signed_out");
    assert_eq!(auth.retry().await["status"], "signed_in");
    assert!(setup.file.exists());
    auth.dispose().await;
}

#[tokio::test]
async fn an_unreadable_file_is_forgotten_and_a_new_key_is_reported() {
    let setup = Setup::new(Service::new(|_| reply(200, json!({}))));
    std::fs::write(&setup.file, "bm90LXNlYWxlZA==").unwrap();
    setup.cipher.keyring_changed.store(true, Ordering::SeqCst);
    let (auth, _) = setup.auth();
    assert_eq!(auth.initialize().await, json!({ "status": "signed_out", "reason": "keyring_changed" }));
    setup.store("{ not json");
    let (again, _) = setup.auth();
    assert_eq!(again.initialize().await, json!({ "status": "signed_out" }));
}

struct Follow(Arc<Mutex<Vec<String>>>);

#[async_trait]
impl SignInBrowser for Follow {
    async fn open(&self, page: &str) -> Result<(), String> {
        self.0.lock().unwrap().push(page.to_owned());
        let url = url::Url::parse(page).unwrap();
        let return_to = url::Url::parse(url.query_pairs().find(|(k, _)| k == "redirect").unwrap().1.as_ref()).unwrap();
        let state = url.query_pairs().find(|(k, _)| k == "state").unwrap().1.into_owned();
        let port = return_to.port().unwrap();
        tokio::spawn(async move {
            use tokio::io::{AsyncReadExt, AsyncWriteExt};
            let mut stream = tokio::net::TcpStream::connect(("127.0.0.1", port)).await.unwrap();
            let target = format!("{}?code=the-code&state={state}", return_to.path());
            stream.write_all(format!("GET {target} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\n\r\n").as_bytes()).await.unwrap();
            let mut out = String::new();
            stream.read_to_string(&mut out).await.unwrap();
        });
        Ok(())
    }
}

#[tokio::test]
async fn the_browser_sign_in_stores_the_session() {
    let service = Service::new(|request| match request.url.path() {
        "/health/live" => reply(200, json!({})),
        "/v1/auth/oidc/start" => {
            let body: Value = serde_json::from_slice(request.body.as_deref().unwrap()).unwrap();
            let mut page = url::Url::parse("https://login.example.com/authorize").unwrap();
            page.query_pairs_mut().append_pair("redirect", body["redirectUri"].as_str().unwrap()).append_pair("state", body["state"].as_str().unwrap());
            reply(200, json!({ "authorizationUrl": page.as_str() }))
        }
        "/v1/auth/oidc/exchange" => reply(200, json!({ "sessionToken": "token-2", "user": user("Ada") })),
        _ => reply(404, Value::Null),
    });
    let setup = Setup::new(service);
    let (auth, events) = setup.auth();
    auth.initialize().await;
    let opened = Arc::new(Mutex::new(Vec::new()));
    auth.set_browser(Some(Arc::new(Follow(opened.clone()))));
    assert_eq!(auth.sign_in(), json!({ "status": "browser_sign_in" }));
    for _ in 0..100 {
        if auth.get_state()["status"] == "signed_in" {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(auth.get_state(), json!({ "status": "signed_in", "user": resolved("Ada") }));
    let start: Value = serde_json::from_slice(setup.service.last("POST", "/v1/auth/oidc/start").body.as_deref().unwrap()).unwrap();
    let exchange: Value = serde_json::from_slice(setup.service.last("POST", "/v1/auth/oidc/exchange").body.as_deref().unwrap()).unwrap();
    assert_eq!(start.as_object().unwrap().keys().collect::<Vec<_>>(), ["redirectUri", "codeChallenge", "state"]);
    assert!(start["redirectUri"].as_str().unwrap().starts_with("http://127.0.0.1:"));
    assert!(start["redirectUri"].as_str().unwrap().ends_with("/company-sign-in"));
    assert_eq!(exchange["code"], "the-code");
    let challenge = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(sha2::Sha256::digest(exchange["codeVerifier"].as_str().unwrap()));
    assert_eq!(start["codeChallenge"], challenge);
    settle().await;
    assert_eq!(setup.stored().unwrap(), json!({ "version": 2, "sessionToken": "token-2", "teamHostTokens": {}, "user": resolved("Ada") }));
    let statuses: Vec<Value> = events.lock().unwrap().iter().map(|state| state["status"].clone()).collect();
    assert_eq!(statuses, ["loading", "signed_out", "browser_sign_in", "signed_in"]);
    auth.dispose().await;
}

#[tokio::test]
async fn a_failed_or_cancelled_sign_in() {
    let setup = Setup::new(Service::new(|request| match request.url.path() {
        "/v1/auth/oidc/start" => reply(400, json!({ "error": { "code": "oidc_disabled", "message": "Sign-in is off." } })),
        _ => reply(200, json!({})),
    }));
    let (auth, _) = setup.auth();
    auth.initialize().await;
    auth.set_browser(Some(Arc::new(Follow(Arc::default()))));
    auth.sign_in();
    settle().await;
    assert_eq!(
        serde_json::to_string(&auth.get_state()).unwrap(),
        r#"{"status":"browser_sign_in","issue":{"code":"oidc_disabled","message":"Sign-in is off.","reference":"auth/http/400/oidc_disabled"}}"#
    );
    assert_eq!(auth.cancel_sign_in(), json!({ "status": "signed_out" }));
    auth.set_browser(None);
    assert_eq!(auth.sign_in()["issue"], json!({ "code": "sign_in_unavailable", "message": texts::SIGN_IN_UNAVAILABLE }));
}

async fn signed_in(setup: &Setup) -> (CentralAuth, Arc<Mutex<Vec<Value>>>) {
    setup.store(&json!({ "version": 2, "sessionToken": "token-1", "teamHostTokens": {}, "user": resolved("Ada") }).to_string());
    let (auth, events) = setup.auth();
    assert_eq!(auth.initialize().await["status"], "signed_in");
    settle().await;
    (auth, events)
}

#[tokio::test]
async fn the_profile_changes() {
    let setup = Setup::new(Service::new(|request| match (request.method, request.url.path()) {
        ("GET", "/v1/me") => reply(200, user("Ada")),
        ("PATCH", "/v1/me/profile") => reply(200, user("Ada Lovelace")),
        ("PUT", "/v1/me/avatar") => reply(200, json!({ "id": "user-1", "email": "e", "name": "x", "avatarUrl": "https://cdn.example/a.png" })),
        ("DELETE", "/v1/me/avatar") => reply(200, json!({ "id": "user-1", "email": "e", "name": "x", "avatarUrl": null })),
        ("PUT", "/v1/me/chat-color") => reply(404, Value::Null),
        _ => reply(500, Value::Null),
    }));
    let (auth, _) = signed_in(&setup).await;
    assert_eq!(auth.update_name("Ada Lovelace").await.unwrap(), json!({ "status": "signed_in", "user": resolved("Ada Lovelace") }));
    assert_eq!(setup.service.last("PATCH", "/v1/me/profile").body.unwrap(), br#"{"name":"Ada Lovelace"}"#);
    let png = vec![0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a];
    assert_eq!(auth.update_avatar(Some(("image/png".into(), png.clone()))).await.unwrap()["user"]["avatarUrl"], "https://cdn.example/a.png");
    let put = setup.service.last("PUT", "/v1/me/avatar");
    assert_eq!((put.header("content-type"), put.body.as_deref()), (Some("image/png"), Some(png.as_slice())));
    assert_eq!(auth.update_avatar(None).await.unwrap()["user"]["avatarUrl"], Value::Null);
    let error = auth.update_chat_color(Some("#00aaff")).await.unwrap_err();
    assert_eq!(error.text(), texts::CHAT_COLOR_UNAVAILABLE);
    assert_eq!(error.to_rpc().data.unwrap()["reference"], "http/404/chat_color_unavailable");
    assert_eq!(setup.service.last("PUT", "/v1/me/chat-color").body.unwrap(), br##"{"chatColor":"#00aaff"}"##);
    auth.dispose().await;
}

#[tokio::test]
async fn a_revoked_session_ends_after_a_check() {
    let setup = Setup::new(Service::new(|request| match request.url.path() {
        "/v1/me" => reply(200, user("Ada")),
        _ => reply(401, json!({ "error": { "code": "unauthorized", "message": "Gone." } })),
    }));
    let (auth, _) = signed_in(&setup).await;
    let error = auth.incoming_owner_transfers().await.unwrap_err();
    assert_eq!(error.text(), "Gone.");
    assert_eq!(auth.get_state()["status"], "signed_in", "the session still works for /v1/me");
    setup.service.set(|_| reply(401, json!({ "error": { "code": "unauthorized", "message": "Gone." } })));
    auth.incoming_owner_transfers().await.unwrap_err();
    assert_eq!(auth.get_state(), json!({ "status": "signed_out" }));
    assert!(!setup.file.exists());
    auth.dispose().await;
}

#[tokio::test]
async fn logout_forgets_the_session_even_when_the_service_fails() {
    let setup = Setup::new(Service::new(|request| match request.url.path() {
        "/v1/me" => reply(200, user("Ada")),
        _ => Err(FetchError::Network(Some("ERR_CONNECTION_RESET".into()))),
    }));
    let (auth, _) = signed_in(&setup).await;
    assert_eq!(auth.logout().await.unwrap(), json!({ "status": "signed_out" }));
    assert_eq!(setup.service.last("POST", "/v1/auth/logout").header("authorization"), Some("Bearer token-1"));
    assert!(!setup.file.exists());
    auth.dispose().await;
}

#[tokio::test]
async fn mobile_connect_tickets_and_links() {
    let setup = Setup::new(Service::new(|request| match (request.method, request.url.path()) {
        ("GET", "/v1/me") => reply(200, user("Ada")),
        ("POST", "/v1/mobile-auth/ticket") => Ok(Response {
            status: 200,
            headers: vec![("Date".into(), httpdate::fmt_http_date(std::time::SystemTime::now() + Duration::from_secs(3_600)))],
            body: json!({ "ticket": "t".repeat(40), "expiresAt": codebot_account::js::now_ms() + 3_660_000.0 }).to_string().into_bytes(),
        }),
        ("POST", "/v1/mobile-auth/link") => reply(200, json!({ "link": "l".repeat(40), "createdAt": 1700000000000u64 })),
        ("DELETE", _) => Ok(Response { status: 204, headers: vec![], body: vec![] }),
        ("GET", "/v1/mobile-auth/devices") => reply(200, json!({ "devices": [] })),
        _ => reply(500, Value::Null),
    }));
    let (auth, _) = signed_in(&setup).await;
    let host = HostBinding { host_id: "host-1".into(), fingerprint: "f".repeat(43) };
    let ticket = auth.create_mobile_connect(&host).await.unwrap();
    let expires = ticket["expiresAt"].as_f64().unwrap() - codebot_account::js::now_ms();
    assert!((50_000.0..62_000.0).contains(&expires), "the service clock is an hour ahead: {expires}");
    assert!(ticket["qrData"].as_str().unwrap().starts_with("codebot://mobile-connect?api=https%3A%2F%2Fapi.example.com&ticket=tttt"));
    assert_eq!(setup.service.last("POST", "/v1/mobile-auth/ticket").body.unwrap(), format!(r#"{{"host":{{"hostId":"host-1","fingerprint":"{}"}}}}"#, "f".repeat(43)).into_bytes());
    let link = auth.create_mobile_connect_link(&host).await.unwrap();
    assert_eq!(link["createdAt"], 1700000000000u64);
    assert_eq!(auth.get_mobile_connect_link(Some(&host)).unwrap(), link);
    assert_eq!(setup.stored().unwrap()["mobileConnectLink"], json!({ "host": host.to_value(), "token": "l".repeat(40), "createdAt": 1700000000000u64 }));
    auth.revoke_mobile_connect_link(None).await.unwrap();
    assert!(setup.service.paths().contains(&"DELETE /v1/mobile-auth/link?host=host-1".to_owned()));
    assert_eq!(auth.get_mobile_connect_link(Some(&host)).unwrap(), Value::Null);
    assert!(setup.stored().unwrap().get("mobileConnectLink").is_none());
    assert_eq!(auth.list_mobile_connected_devices(None).await.unwrap(), json!([]));
    assert_eq!(auth.list_mobile_connected_devices(Some(&host)).await.unwrap(), json!([]));
    auth.dispose().await;
}

#[tokio::test]
async fn a_body_that_is_not_json_is_a_syntax_error() {
    let setup = Setup::new(Service::new(|request| match request.url.path() {
        "/v1/me" => reply(200, user("Ada")),
        _ => Ok(Response { status: 200, headers: vec![("content-type".into(), "text/plain".into())], body: b"<b>hi</b>".to_vec() }),
    }));
    let (auth, _) = signed_in(&setup).await;
    let error = auth.incoming_owner_transfers().await.unwrap_err();
    assert_eq!(error.text(), "Unexpected token '<', \"<b>hi</b>\" is not valid JSON");
    assert_eq!(error.to_rpc().data.unwrap(), json!({ "errorName": "SyntaxError" }));
    auth.dispose().await;
}

#[tokio::test]
async fn a_new_service_address_signs_out() {
    let setup = Setup::new(Service::new(|_| reply(200, user("Ada"))));
    let (auth, _) = signed_in(&setup).await;
    assert_eq!(auth.set_api_url(Some("https://api.example.com")).await.unwrap()["status"], "signed_in");
    assert_eq!(auth.set_api_url(Some("https://other.example.com")).await.unwrap(), json!({ "status": "signed_out" }));
    assert!(!setup.file.exists());
    assert_eq!(auth.resolve_api_url("/v1/me").unwrap(), "https://other.example.com/v1/me");
    assert_eq!(auth.set_api_url(None).await.unwrap(), json!({ "status": "signed_out" }));
    assert!(!auth.is_configured());
    auth.dispose().await;
}

#[tokio::test]
async fn the_profile_is_read_again_while_the_main_window_has_the_focus() {
    let setup = Setup::new(Service::new(|request| match request.url.path() {
        "/v1/me" => reply(200, user("Ada")),
        _ => reply(200, json!({})),
    }));
    let (auth, _) = signed_in(&setup).await;
    let reads = || setup.service.paths().iter().filter(|path| *path == "GET /v1/me").count();
    let start = reads();
    assert_eq!(codebot_account::profile_refresh::REMOTE_ACCOUNT_CHECK_INTERVAL, Duration::from_secs(15 * 60));
    let interval = Duration::from_millis(400);
    let refresh = codebot_account::profile_refresh::ProfileRefresh::with_interval(auth.clone(), interval);
    refresh.main_window_focus(true);
    assert!(refresh.timer_running());
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(reads(), start, "no read before one interval");
    for _ in 0..60 {
        if reads() > start {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(reads() > start, "a read after one interval");
    refresh.main_window_focus(false);
    assert!(!refresh.timer_running());
    settle().await;
    let blurred = reads();
    tokio::time::sleep(interval * 3).await;
    assert_eq!(reads(), blurred, "no read while the window is blurred");
    refresh.main_window_focus(true);
    refresh.stop();
    assert!(!refresh.timer_running());
    refresh.main_window_focus(true);
    assert!(!refresh.timer_running(), "a stopped refresh never starts again");
    refresh.refresh().await;
    assert_eq!(reads(), blurred);
}

#[tokio::test]
async fn the_shared_service_keeps_the_host_credential_of_the_local_server() {
    let setup = Setup::new(Service::new(|_| reply(200, json!({}))));
    let (auth, events) = setup.auth();
    let shared: Arc<dyn codebot_app_services::CentralAuth> = Arc::new(auth);
    let token = "t".repeat(40);
    shared.use_host_credential("Host-1", Some(token.clone())).await;
    let kept = codebot_app_services::HostSiteCredential { host_id: "host-1".to_owned(), machine_token: token };
    assert_eq!(shared.host_site_credential("host-1").await, Some(kept));
    shared.use_host_credential("HOST-1", None).await;
    assert_eq!(shared.host_site_credential("host-1").await, None);
    assert!(setup.service.paths().is_empty(), "nothing is sent");
    assert!(!setup.file.exists(), "nothing is stored");
    assert!(events.lock().unwrap().is_empty(), "the state does not change");
}

/// `listAccountSessions`, `revokeAccountSession`, `revokeMobileConnectedDevice` and the owner transfers: the paths,
/// methods and bearer token of `central-auth-manager.ts`, and the decoded answers.
#[tokio::test]
async fn account_sessions_devices_and_owner_transfers() {
    let session = json!({
        "sessionId": "0b7c6f1e-2f3a-4c5d-8e9f-0a1b2c3d4e5f", "name": "Mac", "kind": "desktop", "current": true,
        "connectedAt": 1700000000000u64, "lastActiveAt": 1700000001000u64, "extra": 1,
    });
    let transfer = json!({
        "transferId": "tr-1", "hostId": "host-1", "hostName": "Studio", "fromEmail": "a@example.com", "fromName": null,
        "toEmail": "b@example.com", "createdAt": 1700000000000u64, "expiresAt": 1700000600000u64,
    });
    let answers = (session.clone(), transfer.clone());
    let setup = Setup::new(Service::new(move |request| match (request.method, path_of(request).as_str()) {
        ("GET", "/v1/me") => reply(200, user("Ada")),
        ("GET", "/v1/mobile-auth/devices?includeDesktop=true") => reply(200, json!({ "sessions": [answers.0.clone()] })),
        ("DELETE", "/v1/mobile-auth/devices/a%2Fb?includeDesktop=true" | "/v1/mobile-auth/devices/a%2Fb") => {
            Ok(Response { status: 204, headers: vec![], body: vec![] })
        }
        ("GET", "/v2/remote/owner-transfers/") => reply(200, json!({ "transfers": [answers.1.clone()] })),
        ("POST", "/v2/remote/owner-transfers/tr-1/accept") => reply(200, json!({ "hostId": "host-1", "hostName": "Studio" })),
        ("POST", "/v2/remote/owner-transfers/tr-1/decline") => Ok(Response { status: 204, headers: vec![], body: vec![] }),
        ("POST", "/v2/remote/owner-transfers/tr-2/decline") => reply(200, json!({ "ok": true })),
        ("DELETE", "/v2/remote/hosts/host-1/") => Ok(Response { status: 204, headers: vec![], body: vec![] }),
        ("DELETE", "/v2/remote/hosts/host-2/") => reply(404, json!({ "error": { "code": "host_not_found", "message": "No host." } })),
        _ => reply(500, Value::Null),
    }));
    let (auth, _) = signed_in(&setup).await;
    let mut expected = session;
    expected.as_object_mut().unwrap().remove("extra");
    assert_eq!(auth.list_account_sessions().await.unwrap(), json!([expected]), "zod drops unknown keys");
    auth.revoke_account_session("a/b").await.unwrap();
    auth.revoke_mobile_connected_device("a/b").await.unwrap();
    let paths = setup.service.paths();
    assert!(paths.contains(&"DELETE /v1/mobile-auth/devices/a%2Fb?includeDesktop=true".to_owned()), "{paths:?}");
    assert!(paths.contains(&"DELETE /v1/mobile-auth/devices/a%2Fb".to_owned()), "{paths:?}");
    let revoke = setup.service.last("DELETE", "/v1/mobile-auth/devices/a%2Fb");
    assert_eq!(revoke.header("authorization"), Some("Bearer token-1"));
    assert_eq!(auth.incoming_owner_transfers().await.unwrap(), json!([transfer]));
    assert_eq!(auth.accept_owner_transfer("tr-1").await.unwrap(), json!({ "hostId": "host-1", "hostName": "Studio" }));
    auth.decline_owner_transfer("tr-1").await.unwrap();
    assert_eq!(setup.service.last("POST", "/v2/remote/owner-transfers/tr-1/decline").header("authorization"), Some("Bearer token-1"));
    // `decodeVoid`: an answer with data is an error.
    assert_eq!(auth.decline_owner_transfer("tr-2").await.unwrap_err().text(), "The account service returned data.");
    // Through the shared service (`LocalServerAccount.remove`): the reference keeps the status for `isHostNotOnAccount`.
    let shared: Arc<dyn codebot_app_services::CentralAuth> = Arc::new(auth.clone());
    shared.remove_owned_remote_host("host-1").await.unwrap();
    let error = shared.remove_owned_remote_host("host-2").await.unwrap_err();
    assert_eq!((error.message.as_str(), error.reference.as_deref()), ("No host.", Some("http/404/host_not_found")));
    assert_eq!(auth.get_state()["status"], "signed_in");
    auth.dispose().await;
}

/// `redeemTeamAuthTicket(ticket, serverId)` through the shared service (the Team API's account routes): no session is
/// sent, an empty ticket and a 401 are `null`, the avatar is resolved on the API address, other errors stay errors.
#[tokio::test]
async fn team_auth_tickets_are_redeemed_without_the_session() {
    let setup = Setup::new(Service::new(|request| match (request.method, request.url.path()) {
        ("GET", "/v1/me") => reply(200, user("Ada")),
        ("POST", "/v1/team-auth/redeem") => match request.body.as_deref() {
            Some(br#"{"ticket":"good","serverId":"srv-1"}"#) => reply(200, user("Ada")),
            Some(br#"{"ticket":"gone","serverId":"srv-1"}"#) => reply(401, json!({ "error": { "code": "unauthorized", "message": "No." } })),
            _ => reply(409, json!({ "error": { "code": "ticket_used", "message": "Used." } })),
        },
        _ => reply(500, Value::Null),
    }));
    let (auth, _) = signed_in(&setup).await;
    let shared: Arc<dyn codebot_app_services::CentralAuth> = Arc::new(auth.clone());
    assert_eq!(shared.redeem_team_auth_ticket("", "srv-1").await.unwrap(), None);
    assert!(!setup.service.paths().iter().any(|path| path.contains("team-auth")), "an empty ticket is not sent");
    assert_eq!(shared.redeem_team_auth_ticket("good", "srv-1").await.unwrap(), Some(resolved("Ada")));
    let redeem = setup.service.last("POST", "/v1/team-auth/redeem");
    assert_eq!((redeem.header("authorization"), redeem.header("content-type")), (None, Some("application/json")));
    assert_eq!(shared.redeem_team_auth_ticket("gone", "srv-1").await.unwrap(), None);
    let error = shared.redeem_team_auth_ticket("used", "srv-1").await.unwrap_err();
    assert_eq!((error.message.as_str(), error.reference.as_deref()), ("Used.", Some("http/409/ticket_used")));
    assert_eq!(auth.get_state()["status"], "signed_in", "a 401 of a ticket does not end the session");
    auth.dispose().await;
}

#[test]
fn a_person_without_access_to_a_server_reads_what_to_do() {
    let refusal = json!({ "error": { "code": "remote_permission_denied", "message": "The account cannot perform this remote operation." } });
    let error = codebot_account::central_auth::api_error_from_response(&reply(403, refusal).unwrap());
    assert_eq!((error.code.as_str(), error.message.as_str()), ("remote_permission_denied", texts::REMOTE_ACCESS_DENIED));
    assert!(error.message.contains("ask the owner for a new invitation"));
    let other = json!({ "error": { "code": "invite_invalid", "message": "The invitation is invalid or expired." } });
    let error = codebot_account::central_auth::api_error_from_response(&reply(404, other).unwrap());
    assert_eq!(error.message, "The invitation is invalid or expired.");
}

#[tokio::test]
async fn a_host_with_a_wrong_clock_takes_a_fresh_ticket_and_refuses_an_old_one() {
    use base64::engine::general_purpose::URL_SAFE_NO_PAD;
    use ring::signature::{ECDSA_P256_SHA256_FIXED_SIGNING, EcdsaKeyPair, KeyPair};

    let random = ring::rand::SystemRandom::new();
    let document = EcdsaKeyPair::generate_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, &random).unwrap();
    let pair = EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, document.as_ref(), &random).unwrap();
    let point = pair.public_key().as_ref().to_vec();
    let (x, y) = (URL_SAFE_NO_PAD.encode(&point[1..33]), URL_SAFE_NO_PAD.encode(&point[33..]));
    let ticket = |seconds_left_here: i64| {
        let claims = json!({
            "aud": "codebot-remote", "exp": (codebot_account::js::now_ms() / 1_000.0) as i64 + seconds_left_here,
            "sessionId": "s", "hostId": "h", "userId": "u", "membershipId": "m", "role": "owner", "authEpoch": 1,
            "sessionExpiresAt": 5_000, "clientPublicKey": "k",
        });
        let header = json!({ "alg": "ES256", "kid": "one" });
        let input = format!("{}.{}", URL_SAFE_NO_PAD.encode(header.to_string()), URL_SAFE_NO_PAD.encode(claims.to_string()));
        let signature = pair.sign(&random, input.as_bytes()).unwrap();
        format!("{input}.{}", URL_SAFE_NO_PAD.encode(signature.as_ref()))
    };
    let clock_ahead = Arc::new(std::sync::atomic::AtomicU64::new(0));
    let ahead = clock_ahead.clone();
    let setup = Setup::new(Service::new(move |request| match request.url.path() {
        "/v1/me" => reply(200, user("Ada")),
        "/.well-known/jwks.json" => {
            let now = std::time::SystemTime::now() - Duration::from_secs(ahead.load(Ordering::SeqCst));
            let keys = json!({ "keys": [{ "kty": "EC", "crv": "P-256", "kid": "one", "x": x, "y": y }] });
            Ok(Response { status: 200, headers: vec![("Date".into(), httpdate::fmt_http_date(now))], body: keys.to_string().into_bytes() })
        }
        _ => reply(500, Value::Null),
    }));
    let (auth, _) = signed_in(&setup).await;
    let expired = "\"exp\" claim timestamp check failed";

    assert_eq!(auth.verify_remote_session_ticket(&ticket(180)).await.unwrap()["hostId"], "h");
    assert_eq!(auth.verify_remote_session_ticket(&ticket(-5)).await.unwrap_err().text(), expired);

    clock_ahead.store(600, Ordering::SeqCst);
    let fresh = auth.verify_remote_session_ticket(&ticket(180 - 600)).await;
    assert_eq!(fresh.expect("the service made this ticket a moment ago")["hostId"], "h");
    assert_eq!(auth.verify_remote_session_ticket(&ticket(-5 - 600)).await.unwrap_err().text(), expired);

    clock_ahead.store(0, Ordering::SeqCst);
    assert_eq!(auth.verify_remote_session_ticket(&ticket(-5)).await.unwrap_err().text(), expired);
    auth.dispose().await;
}
