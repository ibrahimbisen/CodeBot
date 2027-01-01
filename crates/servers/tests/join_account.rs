use async_trait::async_trait;
use codebot_app_services::{AppServices, AuthRequest, CentralAuth, RemoteServers, ServiceError};
use codebot_servers::error::Outcome;
use codebot_servers::invite::{InviteOptions, InvitePayload, create_invite_url};
use codebot_servers::manager::{ManagerConfig, RemoteServerManager};
use codebot_servers::store::TokenCipher;
use codebot_team_webrtc::bridge::{Bridge, fake::FakeHost};
use codebot_team_webrtc::messages::IcePolicy;
use serde_json::{Value, json};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

const HOST: &str = "0b6f6d6e-1c1a-4b6f-9a3e-0e8c4c1f2a3b";
const KEY: &str = "MCowBQYDK2VwAyEAGb9ECWmEzf6FQbrBZ9w7lshQhqowtrbLDFw4rXAxZuE";
const TOKEN: &str = "abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQ";
const INVITE: &str = "invite-1";

struct Cipher;
impl TokenCipher for Cipher {
    fn encrypt(&self, value: &str) -> Outcome<Vec<u8>> {
        Ok(value.as_bytes().to_vec())
    }
    fn decrypt(&self, value: &[u8]) -> Outcome<String> {
        Ok(String::from_utf8_lossy(value).into_owned())
    }
}

#[derive(Default)]
struct Account {
    accepts: AtomicUsize,
    joined: AtomicBool,
    dead: AtomicBool,
    list_down: AtomicBool,
    switches: AtomicBool,
    user: Mutex<String>,
    answer: Mutex<Option<ServiceError>>,
    preview: Mutex<Option<Value>>,
}

impl Account {
    fn accept(&self) -> Result<Value, ServiceError> {
        self.accepts.fetch_add(1, Ordering::SeqCst);
        if let Some(error) = self.answer.lock().unwrap().clone() {
            return Err(error);
        }
        self.joined.store(true, Ordering::SeqCst);
        if self.switches.load(Ordering::SeqCst) {
            *self.user.lock().unwrap() = "other".into();
        }
        Ok(json!({ "hostId": HOST, "membershipId": "m-1", "role": "member" }))
    }
}

#[async_trait]
impl CentralAuth for Account {
    async fn has_session(&self) -> bool {
        true
    }
    async fn get_signed_in_user(&self) -> Result<Value, ServiceError> {
        Ok(json!({ "id": *self.user.lock().unwrap(), "email": "ann@example.test", "name": "Ann" }))
    }
    async fn resolve_api_url(&self, path: &str) -> Result<String, ServiceError> {
        Ok(format!("https://account.example.test{path}"))
    }
    async fn list_remote_hosts(&self) -> Result<Vec<Value>, ServiceError> {
        if self.list_down.load(Ordering::SeqCst) {
            return Err(ServiceError::new("fetch failed"));
        }
        let host = json!({ "hostId": HOST, "name": "Chat: Trip", "devicePublicKey": KEY, "role": "member", "membershipId": "m-1", "hidden": false });
        Ok(if self.joined.load(Ordering::SeqCst) { vec![host] } else { vec![] })
    }
    async fn preview_remote_invite(&self, _: &str) -> Result<Value, ServiceError> {
        let changed = self.preview.lock().unwrap().clone();
        Ok(changed.unwrap_or_else(|| json!({ "hostId": HOST, "hostName": "Chat: Trip", "devicePublicKey": KEY, "role": "member" })))
    }
    async fn accept_remote_invite(&self, token: &str) -> Result<Value, ServiceError> {
        assert_eq!(token, TOKEN);
        self.accept()
    }
    async fn request_authorized(&self, path: &str, init: AuthRequest, _: Option<u64>) -> Result<Value, ServiceError> {
        assert_eq!((path, init.method.as_str()), ("/v2/chat-invitations/invite-1/accept", "POST"));
        if self.dead.load(Ordering::SeqCst) {
            return Err(ServiceError::with_reference("gone", "http/404/invite_invalid"));
        }
        self.accept()
    }
}

struct World {
    account: Arc<Account>,
    manager: RemoteServerManager,
    _folder: tempfile::TempDir,
}

fn world() -> World {
    let (host, pages) = FakeHost::new(false);
    std::mem::forget(pages);
    codebot_team_webrtc::set_app_bridge(Bridge::new(host, IcePolicy::All));
    let folder = tempfile::tempdir().unwrap();
    let account = Arc::new(Account::default());
    *account.user.lock().unwrap() = "ann".into();
    let services = AppServices::default();
    services.install_account(account.clone());
    let mut config = ManagerConfig::new(folder.path().join("servers.json"), Arc::new(Cipher), services);
    config.invites = InviteOptions { allow_local_development_api_url: false, self_hosted_api_origin: Some("https://account.example.test".into()) };
    World { account, manager: RemoteServerManager::new(config), _folder: folder }
}

impl World {
    fn link(&self, fingerprint: &str) -> String {
        let payload = InvitePayload { api_url: "https://account.example.test/".into(), server_id: HOST.into(), fingerprint: fingerprint.into(), token: TOKEN.into() };
        create_invite_url(&payload, &InviteOptions { allow_local_development_api_url: false, self_hosted_api_origin: Some("https://account.example.test".into()) }).unwrap()
    }

    fn shown(&self) -> Option<Value> {
        self.manager.list().into_iter().find(|server| server["id"] == HOST)
    }

    async fn accept(&self) -> Result<String, String> {
        self.manager.accept_chat_invitation(INVITE, HOST, "ann").await.map_err(|failure| failure.message().to_string())
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_link_joins_as_before() {
    let w = world();
    let key = codebot_servers::client::fingerprint(KEY);
    let wrong = w.manager.join(&w.link(&"A".repeat(key.len()))).await.unwrap_err();
    assert!(!wrong.message().is_empty());
    assert_eq!(w.account.accepts.load(Ordering::SeqCst), 0, "a link with another key is not accepted");
    let connection = w.manager.join(&w.link(&key)).await;
    assert!(connection.is_err(), "a join by link reports a failed connection");
    assert_eq!(w.account.accepts.load(Ordering::SeqCst), 1);
    assert_eq!(w.shown().expect("the server is in the list")["active"], true);
}

#[tokio::test(flavor = "multi_thread")]
async fn an_accepted_chat_is_opened_also_without_a_connection() {
    let w = world();
    assert_eq!(w.accept().await.as_deref(), Ok(HOST));
    assert_eq!(w.shown().expect("the chat is in the list")["active"], true);
    assert_eq!(w.accept().await.as_deref(), Ok(HOST), "a second click gives the same answer");
}

#[tokio::test(flavor = "multi_thread")]
async fn an_accepted_chat_comes_later_when_the_list_cannot_be_read() {
    let w = world();
    w.account.list_down.store(true, Ordering::SeqCst);
    assert_eq!(w.accept().await.as_deref(), Ok(HOST));
    assert!(w.shown().is_none());
    w.account.list_down.store(false, Ordering::SeqCst);
    tokio::time::timeout(Duration::from_secs(10), async {
        while w.shown().is_none() {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("the app tries again");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_dead_invitation_an_own_chat_and_another_account_open_nothing() {
    let w = world();
    w.account.dead.store(true, Ordering::SeqCst);
    assert_eq!(w.accept().await.unwrap_err(), "This invitation was taken back.");
    let dead = w.manager.accept_chat_invitation(INVITE, HOST, "ann").await.unwrap_err();
    assert_eq!(codebot_servers::service::service_error(dead).reference.as_deref(), Some("http/404/invite_invalid"));
    w.account.dead.store(false, Ordering::SeqCst);

    *w.account.user.lock().unwrap() = "other".into();
    assert!(w.accept().await.unwrap_err().contains("another account"));
    assert_eq!(w.account.accepts.load(Ordering::SeqCst), 0, "another account accepts nothing");
    *w.account.user.lock().unwrap() = "ann".into();

    *w.account.answer.lock().unwrap() = Some(ServiceError::with_reference("no", "http/409/owner_membership_protected"));
    assert!(w.accept().await.unwrap_err().contains("your own"));
    *w.account.answer.lock().unwrap() = None;

    w.account.switches.store(true, Ordering::SeqCst);
    assert!(w.accept().await.unwrap_err().contains("another account"));
    assert!(w.shown().is_none(), "the chat of the first account is not opened for the second");
    w.account.switches.store(false, Ordering::SeqCst);
    *w.account.user.lock().unwrap() = "ann".into();

    let before = w.account.accepts.load(Ordering::SeqCst);
    w.manager.hide_servers(vec![HOST.into()]);
    assert!(w.accept().await.unwrap_err().contains("your own"));
    assert_eq!(w.account.accepts.load(Ordering::SeqCst), before, "the own chat is not accepted");
}

fn host_key() -> (ring::signature::Ed25519KeyPair, String) {
    use base64::Engine as _;
    use ring::signature::KeyPair as _;
    let pkcs8 = ring::signature::Ed25519KeyPair::generate_pkcs8(&ring::rand::SystemRandom::new()).unwrap();
    let pair = ring::signature::Ed25519KeyPair::from_pkcs8(pkcs8.as_ref()).unwrap();
    let mut der = vec![0x30, 0x2a, 0x30, 0x05, 0x06, 0x03, 0x2b, 0x65, 0x70, 0x03, 0x21, 0x00];
    der.extend_from_slice(pair.public_key().as_ref());
    let body = base64::engine::general_purpose::STANDARD.encode(der);
    (pair, format!("-----BEGIN PUBLIC KEY-----\n{body}\n-----END PUBLIC KEY-----\n"))
}

#[tokio::test(flavor = "multi_thread")]
async fn a_link_shows_its_server_after_the_host_changed_its_key() {
    use base64::Engine as _;
    use codebot_team::client::host_key_handover::{HostKeyHandover, host_key_handover_statement};
    let w = world();
    let (old, new) = (host_key(), host_key());
    let mut handover = HostKeyHandover {
        host_id: HOST.into(),
        issued_at: 1000.0,
        previous_public_key: old.1.clone(),
        public_key: new.1.clone(),
        previous_signature: String::new(),
        signature: String::new(),
    };
    let statement = host_key_handover_statement(&handover);
    let sign = |pair: &ring::signature::Ed25519KeyPair| {
        base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(pair.sign(statement.as_bytes()).as_ref())
    };
    handover.previous_signature = sign(&old.0);
    handover.signature = sign(&new.0);
    let preview = |handovers: Value| json!({ "hostId": HOST, "hostName": "Studio", "devicePublicKey": new.1, "role": "member", "keyHandovers": handovers });
    let link = w.link(&codebot_servers::client::fingerprint(&old.1));

    *w.account.preview.lock().unwrap() = Some(preview(json!([handover])));
    let shown = w.manager.preview_invite(&format!("<{link}>")).await.map_err(|failure| failure.message().to_string());
    assert_eq!(shown.map(|shown| shown["serverName"].clone()), Ok(json!("Studio")));

    *w.account.preview.lock().unwrap() = Some(preview(json!([])));
    assert!(w.manager.preview_invite(&link).await.is_err(), "a new key without a signed change is refused");
}
