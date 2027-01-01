//! The invitations of the app to a whole server: the window of the owner asks the manager, the manager asks the account service.
use async_trait::async_trait;
use codebot_app_services::{AppServices, AuthRequest, CentralAuth, ServiceError};
use codebot_servers::error::Outcome;
use codebot_servers::invite::InviteOptions;
use codebot_servers::manager::{ManagerConfig, RemoteServerManager};
use codebot_servers::store::TokenCipher;
use codebot_team_webrtc::bridge::{Bridge, fake::FakeHost};
use codebot_team_webrtc::messages::IcePolicy;
use serde_json::{Value, json};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

const HOST: &str = "0b6f6d6e-1c1a-4b6f-9a3e-0e8c4c1f2a3b";
const KEY: &str = "MCowBQYDK2VwAyEAGb9ECWmEzf6FQbrBZ9w7lshQhqowtrbLDFw4rXAxZuE";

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
    joined: AtomicBool,
    old: AtomicBool,
    forbidden: AtomicBool,
    own: Mutex<String>,
    calls: Mutex<Vec<String>>,
}

#[async_trait]
impl CentralAuth for Account {
    async fn has_session(&self) -> bool {
        true
    }
    async fn get_signed_in_user(&self) -> Result<Value, ServiceError> {
        Ok(json!({ "id": "ann", "email": "ann@example.test", "name": "Ann" }))
    }
    async fn resolve_api_url(&self, path: &str) -> Result<String, ServiceError> {
        Ok(format!("https://account.example.test{path}"))
    }
    async fn list_remote_hosts(&self) -> Result<Vec<Value>, ServiceError> {
        let host = json!({ "hostId": HOST, "name": "Studio", "devicePublicKey": KEY, "role": "admin", "membershipId": "m-1", "hidden": false });
        Ok(if self.joined.load(Ordering::SeqCst) { vec![host] } else { vec![] })
    }
    async fn request_authorized(&self, path: &str, init: AuthRequest, _: Option<u64>) -> Result<Value, ServiceError> {
        self.calls.lock().unwrap().push(format!("{} {path} {}", init.method, init.body.clone().unwrap_or_default()).trim().to_string());
        if path.ends_with("/accept") {
            self.joined.store(true, Ordering::SeqCst);
            return Ok(json!({ "hostId": HOST, "membershipId": "m-1", "role": "admin" }));
        }
        let own = self.own.lock().unwrap().clone();
        let server_route = format!("/v2/remote/hosts/{}/server-invitations", if own.is_empty() { HOST } else { own.as_str() });
        match (init.method.as_str(), path) {
            ("GET", "/v2/chat-invitations/config") if self.old.load(Ordering::SeqCst) => Ok(json!({ "version": 1, "email": false })),
            ("GET", "/v2/chat-invitations/config") => Ok(json!({ "version": 1, "email": false, "serverInvitations": true })),
            ("GET", route) if route == server_route => {
                if self.forbidden.load(Ordering::SeqCst) {
                    return Err(ServiceError::with_reference("no", "http/403/remote_permission_denied"));
                }
                Ok(json!({ "invitations": [{ "kind": "server", "role": "member", "inviteId": "i-1", "email": "bob@example.test", "state": "seen" }] }))
            }
            ("POST", route) if route == server_route => {
                Ok(json!({ "inviteId": "i-2", "token": "tokentokentokentokentokentokentokentokentoken", "invitation": { "kind": "server", "inviteId": "i-2", "state": "sent" } }))
            }
            _ => Err(ServiceError::with_reference("Not found.", "http/404/not_found")),
        }
    }
}

struct World {
    account: Arc<Account>,
    manager: RemoteServerManager,
    _folder: tempfile::TempDir,
}

async fn own_computer(name: Option<&str>) -> (World, String) {
    let (host, pages) = FakeHost::new(false);
    std::mem::forget(pages);
    codebot_team_webrtc::set_app_bridge(Bridge::new(host, IcePolicy::All));
    let folder = tempfile::tempdir().unwrap();
    let mut host_id = String::new();
    if let Some(name) = name {
        let mut team = codebot_team::store::TeamStore::open(folder.path().join(codebot_team::store::TEAM_STORE_FILE));
        team.initialize().unwrap();
        host_id = team.configure(name, "owner", "correct horse battery").unwrap().server_id;
    }
    let account = Arc::new(Account::default());
    *account.own.lock().unwrap() = host_id.clone();
    let services = AppServices::default();
    services.install_account(account.clone());
    let mut config = ManagerConfig::new(folder.path().join("servers.json"), Arc::new(Cipher), services);
    config.user_data = Some(folder.path().to_path_buf());
    config.invites = InviteOptions { allow_local_development_api_url: false, self_hosted_api_origin: Some("https://account.example.test".into()) };
    (World { account, manager: RemoteServerManager::new(config), _folder: folder }, host_id)
}

async fn world() -> World {
    let (host, pages) = FakeHost::new(false);
    std::mem::forget(pages);
    codebot_team_webrtc::set_app_bridge(Bridge::new(host, IcePolicy::All));
    let folder = tempfile::tempdir().unwrap();
    let account = Arc::new(Account::default());
    let services = AppServices::default();
    services.install_account(account.clone());
    let mut config = ManagerConfig::new(folder.path().join("servers.json"), Arc::new(Cipher), services);
    config.invites = InviteOptions { allow_local_development_api_url: false, self_hosted_api_origin: Some("https://account.example.test".into()) };
    let manager = RemoteServerManager::new(config);
    manager.accept_chat_invitation("invite-1", HOST, "ann").await.expect("the server is in the list");
    World { account, manager, _folder: folder }
}

#[tokio::test(flavor = "multi_thread")]
async fn the_owner_reads_the_list_and_sends_an_invitation_with_a_role_and_a_link() {
    let w = world().await;
    let list = w.manager.server_invitations(HOST, &json!({ "serverId": HOST, "action": "list" })).await.unwrap();
    assert_eq!((list["supported"].clone(), list["invitations"][0]["state"].clone()), (json!(true), json!("seen")));
    let sent = w.manager.server_invitations(HOST, &json!({ "action": "invite", "role": "admin", "userId": "bob" })).await.unwrap();
    assert_eq!(sent["sent"]["inviteId"], "i-2");
    let link = sent["inviteUrl"].as_str().unwrap();
    assert!(link.starts_with("https://account.example.test/join#server=") && link.contains("invite=") && !link.contains("bob"), "{link}");
    let calls = w.account.calls.lock().unwrap().clone();
    assert!(calls.contains(&format!(r#"POST /v2/remote/hosts/{HOST}/server-invitations {{"role":"admin","userId":"bob"}}"#)), "{calls:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_role_that_is_not_member_or_admin_is_not_sent() {
    let w = world().await;
    for role in [json!("owner"), json!(""), Value::Null] {
        let refused = w.manager.server_invitations(HOST, &json!({ "action": "invite", "role": role, "email": "bob@example.test" })).await;
        assert!(refused.is_err());
    }
    assert!(!w.account.calls.lock().unwrap().iter().any(|call| call.starts_with("POST") && call.contains("server-invitations")), "nothing was sent");
}

#[tokio::test(flavor = "multi_thread")]
async fn an_old_service_or_a_person_who_may_not_invite_shows_only_the_link_way() {
    let w = world().await;
    w.account.old.store(true, Ordering::SeqCst);
    let old = w.manager.server_invitations(HOST, &json!({ "action": "list" })).await.unwrap();
    assert_eq!(old, json!({ "supported": false, "invitations": [] }));
    let sent = w.manager.server_invitations(HOST, &json!({ "action": "invite", "role": "member", "email": "bob@example.test" })).await.unwrap();
    assert_eq!(sent["supported"], false, "nothing is sent to an old service");
    assert!(!w.account.calls.lock().unwrap().iter().any(|call| call.starts_with("POST") && call.contains("server-invitations")));
    w.account.old.store(false, Ordering::SeqCst);
    w.account.forbidden.store(true, Ordering::SeqCst);
    let member = w.manager.server_invitations(HOST, &json!({ "action": "list" })).await.unwrap();
    assert_eq!(member["supported"], false);
}

#[tokio::test(flavor = "multi_thread")]
async fn the_owner_invites_from_the_computer_that_runs_the_server() {
    let (w, host_id) = own_computer(Some("Studio")).await;
    let list = w.manager.server_invitations("local", &json!({ "serverId": "local", "action": "list" })).await.unwrap();
    assert_eq!((list["supported"].clone(), list["invitations"][0]["state"].clone()), (json!(true), json!("seen")));
    let sent = w.manager.server_invitations("local", &json!({ "action": "invite", "role": "member", "userId": "bob" })).await.unwrap();
    assert_eq!(sent["sent"]["inviteId"], "i-2");
    let link = sent["inviteUrl"].as_str().unwrap();
    assert!(link.starts_with("https://account.example.test/join#server=") && link.contains(&host_id) && link.contains("invite="), "{link}");
    let calls = w.account.calls.lock().unwrap().clone();
    assert!(calls.contains(&format!(r#"POST /v2/remote/hosts/{host_id}/server-invitations {{"role":"member","userId":"bob"}}"#)), "{calls:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_computer_without_an_own_server_shows_only_the_link_way() {
    let (w, _) = own_computer(None).await;
    let list = w.manager.server_invitations("local", &json!({ "serverId": "local", "action": "list" })).await.unwrap();
    assert_eq!(list, json!({ "supported": false, "invitations": [] }));
    assert!(w.account.calls.lock().unwrap().is_empty(), "nothing is asked");
}
