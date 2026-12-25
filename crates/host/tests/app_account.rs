//! The Team API account routes through `HostApp`: `redeemCentralTicket` is the shared account service's
//! `redeem_team_auth_ticket` (AUTH), as `application-services.ts` wires `centralAuth.redeemTeamAuthTicket`.
use std::sync::Arc;

use async_trait::async_trait;
use codebot_app_services::{AppServices, CentralAuth, ServiceError};
use codebot_host::app::{HostApp, open_team_store};
use codebot_team::auth::TeamRole;
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

/// The account service: `good` is a user, `gone` is a 401 (`null`), anything else fails.
struct Account;

#[async_trait]
impl CentralAuth for Account {
    async fn redeem_team_auth_ticket(&self, ticket: &str, _server_id: &str) -> Result<Option<Value>, ServiceError> {
        match ticket {
            "good" => Ok(Some(json!({
                "id": "acct-1", "email": "Ada@Example.test", "name": "Ada", "avatarUrl": null,
            }))),
            "gone" => Ok(None),
            _ => Err(ServiceError::with_reference("Used.", "http/409/ticket_used")),
        }
    }
}

async fn post(port: u16, target: &str, body: &Value) -> (u16, Value) {
    let body = body.to_string();
    let mut stream = TcpStream::connect(("127.0.0.1", port)).await.expect("connect");
    let request = format!(
        "POST {target} HTTP/1.1\r\nHost: 127.0.0.1\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    stream.write_all(request.as_bytes()).await.expect("write");
    let mut answer = Vec::new();
    stream.read_to_end(&mut answer).await.expect("read");
    let text = String::from_utf8_lossy(&answer).to_string();
    let status = text.split(' ').nth(1).and_then(|code| code.parse().ok()).unwrap_or(0);
    let json = text.split("\r\n\r\n").nth(1).and_then(|body| serde_json::from_str(body.trim()).ok()).unwrap_or(Value::Null);
    (status, json)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn account_routes_redeem_through_the_shared_account() {
    let folder = tempfile::tempdir().expect("a folder");
    let invite = {
        let store = open_team_store(folder.path());
        let mut store = store.lock();
        store.configure("Studio", "owner", "correct horse battery").expect("configure");
        store.create_invite(TeamRole::Member, None, false).expect("an invitation").token
    };
    let services = AppServices::not_ready();
    services.install_account(Arc::new(Account));
    let app = HostApp::new(folder.path(), services, None);
    let status = app.service.start_loopback_only().await.expect("the loopback host starts");
    let url = status["apiUrl"].as_str().expect("an API address").to_string();
    let port: u16 = url.rsplit(':').next().and_then(|port| port.parse().ok()).expect("a port");

    let (code, joined) = post(port, "/v1/join/account", &json!({ "inviteToken": invite, "accountTicket": "good" })).await;
    assert_eq!(code, 201, "{joined}");
    assert_eq!(joined["member"]["username"], "ada@example.test");
    assert!(joined["sessionToken"].as_str().is_some_and(|token| !token.is_empty()));

    let (code, signed_in) = post(port, "/v1/auth/account", &json!({ "accountTicket": "good" })).await;
    assert_eq!(code, 200, "{signed_in}");
    assert_eq!(signed_in["member"]["id"], joined["member"]["id"]);

    let (code, refused) = post(port, "/v1/auth/account", &json!({ "accountTicket": "gone" })).await;
    assert_eq!(code, 401, "{refused}");
    let (code, failed) = post(port, "/v1/auth/account", &json!({ "accountTicket": "used" })).await;
    assert_eq!((code, &failed["error"]), (500, &json!("Request failed.")));
}

/// The servers of the app: counts `syncRemoteHosts()`.
struct Servers(Arc<std::sync::atomic::AtomicUsize>);

#[async_trait]
impl codebot_app_services::RemoteServers for Servers {
    async fn sync_remote_hosts(&self) -> Result<(), ServiceError> {
        self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        Ok(())
    }
}

/// `index.ts` `forwardCentralAuth`: a signed-in state (sign-in, profile edit) synchronizes the joined servers
/// (`GET /v2/remote/hosts/`); a signed-out state does not.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_signed_in_state_synchronizes_the_remote_hosts() {
    let folder = tempfile::tempdir().expect("a folder");
    let services = AppServices::not_ready();
    let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    services.install_servers(Arc::new(Servers(Arc::clone(&calls))));
    let app = HostApp::new(folder.path(), services.clone(), None);
    app.bind();
    let user = json!({ "id": "acct-1", "email": "ada@example.test", "name": "Ada" });
    let seen = |expected: usize| {
        let calls = Arc::clone(&calls);
        async move {
            for _ in 0..100 {
                if calls.load(std::sync::atomic::Ordering::SeqCst) == expected {
                    return;
                }
                tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            }
            panic!("sync_remote_hosts ran {} times, expected {expected}", calls.load(std::sync::atomic::Ordering::SeqCst));
        }
    };
    services.account_events().publish("changed", &json!([{ "status": "signed_in", "user": user }]));
    seen(1).await;
    services.account_events().publish("changed", &json!([{ "status": "signed_in", "user": user }]));
    seen(2).await;
    services.account_events().publish("changed", &json!([{ "status": "signed_out" }]));
    tokio::time::sleep(std::time::Duration::from_millis(300)).await;
    assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 2);
}

/// The servers of the app: notes which steps of an account change ran.
struct Links(Arc<std::sync::Mutex<Vec<&'static str>>>);

#[async_trait]
impl codebot_app_services::RemoteServers for Links {
    async fn disconnect_remote_sessions(&self) {
        self.0.lock().unwrap().push("disconnected");
    }

    async fn forget_saved_pictures(&self) {
        self.0.lock().unwrap().push("pictures removed");
    }
}

/// `disconnectRemoteSessionsOnAccountChange`: the connections to the joined servers end with the account that they
/// belong to; a new name of the same account and an account service that does not answer keep them.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_connections_of_an_account_end_with_its_sign_in() {
    let folder = tempfile::tempdir().expect("a folder");
    let services = AppServices::not_ready();
    let steps: Arc<std::sync::Mutex<Vec<&'static str>>> = Arc::default();
    services.install_servers(Arc::new(Links(Arc::clone(&steps))));
    let app = HostApp::new(folder.path(), services.clone(), None);
    app.bind();
    let user = |id: &str, name: &str| json!({ "status": "signed_in", "user": { "id": id, "email": "ada@example.test", "name": name } });
    let after = |state: Value| {
        let (services, steps) = (services.clone(), Arc::clone(&steps));
        async move {
            services.account_events().publish("changed", &json!([state]));
            tokio::time::sleep(std::time::Duration::from_millis(300)).await;
            std::mem::take(&mut *steps.lock().unwrap())
        }
    };
    after(user("acct-1", "Ada")).await;
    assert!(after(user("acct-1", "Ada Lovelace")).await.is_empty());
    assert!(after(json!({ "status": "error", "issue": { "code": "auth_api_unavailable", "message": "" } })).await.is_empty());
    assert_eq!(after(json!({ "status": "signed_out" })).await, ["disconnected", "pictures removed"]);
    assert_eq!(after(json!({ "status": "signed_out" })).await, ["pictures removed"]);
    assert!(after(user("acct-1", "Ada")).await.is_empty());
    assert_eq!(after(user("acct-2", "Eve")).await, ["disconnected"]);
}

struct SignedIn(&'static str, &'static str);

#[async_trait]
impl CentralAuth for SignedIn {
    async fn get_signed_in_user(&self) -> Result<Value, ServiceError> {
        Ok(json!({ "id": self.0, "email": self.1, "name": "Ada" }))
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn only_the_account_that_owns_the_server_reaches_the_other_servers() {
    for (account, email, linked) in [("acct-1", "ada@example.test", true), ("acct-2", "eve@example.test", false)] {
        let folder = tempfile::tempdir().expect("a folder");
        {
            let store = open_team_store(folder.path());
            let owner = codebot_team::store::CentralUser {
                id: "acct-1".into(),
                email: "ada@example.test".into(),
                name: Some("Ada".into()),
                avatar_url: None,
                chat_color: None,
            };
            store.lock().configure_with_account("Studio", &owner, None).expect("configure");
        }
        let services = AppServices::not_ready();
        services.install_account(Arc::new(SignedIn(account, email)));
        let app = HostApp::new(folder.path(), services, None);
        assert_eq!(app.service.peer_account_host_id().await.is_some(), linked, "{account}");
    }
}
