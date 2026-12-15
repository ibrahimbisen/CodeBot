//! The `auth:*` app channels through the bridge server, as the shell calls them: payload checks, results, error texts
//! and references, and the `auth:event` events.
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use codebot_account::cipher::SessionCipher;
use codebot_account::http::{FetchError, Request, Response, Transport};
use codebot_account::{Account, AccountConfig, AuthError, RENDERER_EVENTS, RENDERER_METHODS, texts};
use codebot_bridge::server::{Registry, ServerConfig, serve};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio_util::sync::CancellationToken;

struct Healthy;

#[async_trait]
impl Transport for Healthy {
    async fn fetch(&self, request: Request) -> Result<Response, FetchError> {
        let body = if request.url.path() == "/health/live" { b"{}".to_vec() } else { b"null".to_vec() };
        Ok(Response { status: 200, headers: vec![("content-type".into(), "application/json".into())], body })
    }
}

struct PlainCipher;

impl SessionCipher for PlainCipher {
    fn can_persist(&self) -> bool {
        true
    }
    fn encrypt(&self, plain: &str) -> Result<Vec<u8>, AuthError> {
        Ok(plain.as_bytes().to_vec())
    }
    fn decrypt(&self, sealed: &[u8]) -> Result<String, AuthError> {
        Ok(String::from_utf8_lossy(sealed).into_owned())
    }
    fn keyring_changed(&self) -> bool {
        false
    }
}

struct Shell {
    write: tokio::io::WriteHalf<tokio::io::DuplexStream>,
    lines: tokio::io::Lines<BufReader<tokio::io::ReadHalf<tokio::io::DuplexStream>>>,
    next: u64,
}

impl Shell {
    async fn call(&mut self, method: &str, params: Value) -> Value {
        self.next += 1;
        let frame = json!({ "id": self.next, "method": method, "params": params });
        self.write.write_all(format!("{frame}\n").as_bytes()).await.unwrap();
        loop {
            let line = tokio::time::timeout(Duration::from_secs(5), self.lines.next_line()).await.expect("answer").unwrap().unwrap();
            let answer: Value = serde_json::from_str(&line).unwrap();
            if answer["id"] == json!(self.next) {
                return answer;
            }
        }
    }
}

struct Setup {
    _folder: tempfile::TempDir,
    folder: std::path::PathBuf,
    account: Arc<Account>,
    shell: Shell,
    events: Arc<Mutex<Vec<(String, Value)>>>,
}

async fn setup(environment_url: Option<&str>) -> Setup {
    let folder = tempfile::tempdir().unwrap();
    let path = folder.path().to_path_buf();
    let mut config = AccountConfig::new(path.clone());
    config.environment_url = environment_url.map(str::to_owned);
    config.cipher = Some(Arc::new(PlainCipher));
    config.transport = Some(Arc::new(Healthy));
    let account = Account::new(config);
    let events = Arc::new(Mutex::new(Vec::new()));
    let log = Arc::clone(&events);
    account.set_emitter(Arc::new(move |event: &str, payload: Value| log.lock().unwrap().push((event.to_owned(), payload))));
    let mut registry = Registry::new();
    codebot_account::register(&mut registry, &account);
    assert_eq!(
        registry.methods().into_iter().filter(|method| method.starts_with("auth:")).count(),
        RENDERER_METHODS.len(),
        "every channel is registered"
    );
    let (client, server) = tokio::io::duplex(1 << 16);
    let (server_read, server_write) = tokio::io::split(server);
    tokio::spawn(serve(BufReader::new(server_read), server_write, registry, ServerConfig::default(), CancellationToken::new()));
    let (client_read, write) = tokio::io::split(client);
    let mut lines = BufReader::new(client_read).lines();
    lines.next_line().await.unwrap();
    Setup { _folder: folder, folder: path, account, shell: Shell { write, lines, next: 0 }, events }
}

fn error(answer: &Value) -> (String, Value) {
    (answer["error"]["message"].as_str().unwrap_or_default().to_owned(), answer["error"]["data"].clone())
}

/// The channels of `IPC_ENDPOINTS.auth` (`packages/contracts/src/ipc-endpoints.ts`), requests and events.
#[test]
fn the_lists_are_the_contract_group() {
    let contract = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/../../packages/contracts/src/ipc-endpoints.ts")).unwrap();
    let start = contract.find("\n  auth: {").expect("auth group");
    let group = &contract[start..start + contract[start..].find("\n  },").unwrap()];
    let names = |kind: &str| -> Vec<String> {
        group
            .split(&format!("{kind}<"))
            .skip(1)
            .filter_map(|part| {
                let rest = &part[part.find(">()(")? + 4..];
                rest.trim_start().strip_prefix('"')?.split('"').next().map(str::to_owned)
            })
            .collect()
    };
    assert_eq!(names("request"), RENDERER_METHODS);
    assert_eq!(names("event"), RENDERER_EVENTS);
}

#[tokio::test]
async fn the_start_sends_the_state_and_get_state_reads_it() {
    let mut setup = setup(Some("https://api.example.com")).await;
    assert_eq!(setup.shell.call("auth:get-state", Value::Null).await["result"], json!({ "status": "loading" }));
    setup.account.start();
    for _ in 0..100 {
        if setup.events.lock().unwrap().len() >= 2 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(
        *setup.events.lock().unwrap(),
        vec![("auth:event".to_owned(), json!({ "status": "loading" })), ("auth:event".to_owned(), json!({ "status": "signed_out" }))]
    );
    assert_eq!(setup.shell.call("auth:get-state", Value::Null).await["result"], json!({ "status": "signed_out" }));
    assert_eq!(setup.shell.call("auth:retry", Value::Null).await["result"], json!({ "status": "signed_out" }));
    setup.account.owner_transfers_changed();
    assert_eq!(setup.events.lock().unwrap().last().unwrap(), &("auth:owner-transfers-changed".to_owned(), Value::Null));
    setup.account.stop().await;
}

#[tokio::test]
async fn signed_out_calls_fail_as_in_electron() {
    let mut setup = setup(Some("https://api.example.com")).await;
    let signed_out = setup.shell.call("auth:list-owner-transfers", Value::Null).await;
    assert_eq!(error(&signed_out), (texts::SIGN_IN_REQUIRED.to_owned(), json!({ "reference": "http/401/unauthorized", "status": 401, "code": "unauthorized" })));
    assert_eq!(setup.shell.call("auth:get-mobile-connect-link", Value::Null).await["result"], Value::Null);
    let sessions = setup.shell.call("auth:list-account-sessions", Value::Null).await;
    assert_eq!(error(&sessions).0, texts::SIGN_IN_REQUIRED);
    let missing = setup.shell.call("auth:revoke-account-session", json!({})).await;
    assert_eq!(error(&missing).0, "sessionId is required.");
    let name = setup.shell.call("auth:update-name", json!("ab")).await;
    assert_eq!(error(&name).0, "name must contain 3 to 20 safe characters.");
    let color = setup.shell.call("auth:update-chat-color", json!("#ABCDEF")).await;
    assert_eq!(error(&color).0, "chatColor must be null or a lower-case #rrggbb color.");
    let company = setup.shell.call("auth:company-sign-in:get", json!("local")).await;
    assert_eq!(error(&company).0, texts::COMPANY_SIGN_IN_NO_SERVER);
    let mobile = setup.shell.call("auth:create-mobile-connect", Value::Null).await;
    assert_eq!(error(&mobile).0, texts::APP_NOT_READY);
    assert_eq!(setup.shell.call("auth:cancel-sign-in", Value::Null).await["result"], json!({ "status": "loading" }), "not started");
    assert_eq!(setup.shell.call("auth:company-sign-in:cancel-test", Value::Null).await["result"], Value::Null);
    let transfer = setup.shell.call("auth:accept-owner-transfer", json!("")).await;
    assert_eq!(error(&transfer).0, "transferId is required.");
}

#[tokio::test]
async fn the_service_address_is_stored_and_changes_the_account() {
    let mut setup = setup(None).await;
    let settings = setup.shell.call("auth:get-service-settings", Value::Null).await;
    assert_eq!(settings["result"], json!({ "url": codebot_account::settings::DEFAULT_URL, "fixedByEnvironment": false }));
    assert!(setup.account.central_auth().is_configured());
    let invalid = setup.shell.call("auth:set-service-url", json!("http://api.example.com")).await;
    assert_eq!(error(&invalid).0, texts::ACCOUNT_SERVICE_URL_INVALID);
    let saved = setup.shell.call("auth:set-service-url", json!("https://api.example.com/")).await;
    assert_eq!(saved["result"], json!({ "url": "https://api.example.com", "fixedByEnvironment": false }));
    let stored = std::fs::read_to_string(setup.folder.join("codebot-account-service-v1.json")).unwrap();
    assert_eq!(stored, r#"{"url":"https://api.example.com"}"#);
    assert!(setup.account.central_auth().is_configured());
    assert_eq!(setup.account.central_auth().resolve_api_url("/x").unwrap(), "https://api.example.com/x");
    let cleared = setup.shell.call("auth:set-service-url", Value::Null).await;
    assert_eq!(cleared["result"], json!({ "url": codebot_account::settings::DEFAULT_URL, "fixedByEnvironment": false }));
    assert_eq!(
        setup.account.central_auth().resolve_api_url("/x").unwrap(),
        format!("{}/x", codebot_account::settings::DEFAULT_URL)
    );
    let fixed = self::setup(Some("https://env.example.com")).await;
    assert_eq!(fixed.account.settings().read().unwrap(), json!({ "url": "https://env.example.com", "fixedByEnvironment": true }));
}
