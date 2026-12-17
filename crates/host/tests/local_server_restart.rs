use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use codebot_app_services::{AppServices, CentralAuth, ServiceError};
use codebot_host::app::{HostApp, HostAppOptions, open_team_store};
use codebot_team::store::TEAM_STORE_FILE;
use serde_json::{Value, json};

const SECRET: &str = "correct horse battery";

struct Account(Value);

#[async_trait]
impl CentralAuth for Account {
    async fn get_state(&self) -> Result<Value, ServiceError> {
        Ok(self.0.clone())
    }
}

fn signed_out() -> Value {
    json!({ "status": "signed_out" })
}

fn signed_in() -> Value {
    json!({ "status": "signed_in", "user": { "id": "acct-1", "email": "ada@example.test", "name": "Ada" } })
}

fn hosts_in_file(folder: &Path) -> Vec<Value> {
    let text = std::fs::read_to_string(folder.join(TEAM_STORE_FILE)).expect("the team file");
    let file: Value = serde_json::from_str(&text).expect("the team file is JSON");
    file["hosts"].as_array().expect("the hosts").clone()
}

struct Run {
    app: Arc<HostApp>,
    services: AppServices,
    identity: Value,
    owner: String,
}

async fn settle() {
    tokio::time::sleep(Duration::from_millis(200)).await;
}

async fn start_server(folder: &Path, account: &Value) -> Run {
    let services = AppServices::not_ready();
    services.install_account(Arc::new(Account(account.clone())));
    let options = HostAppOptions { local_server_child: true, ..HostAppOptions::default() };
    let app = HostApp::with_options(folder, services.clone(), None, options);
    app.bind();
    settle().await;
    let host = services.host();
    if !host.team_configured().await {
        host.configure_team("Design studio", "owner", SECRET).await.expect("the team is made");
    }
    host.start_loopback_only().await.expect("the server starts");
    let identity = host.team_identity().await.expect("an identity");
    let owner = host.team_owner_member_id().await.expect("an owner");
    Run { app, services, identity, owner }
}

async fn keeps_its_team(account: Value) {
    let folder = tempfile::tempdir().expect("a folder");
    let first = start_server(folder.path(), &account).await;
    let member = json!({
        "membershipId": "m-1", "email": "member@example.test", "name": "Member", "avatarUrl": null, "role": "member",
        "status": "active", "createdAt": 1,
    });
    first.services.host().apply_account_directory(vec![member]).await.expect("the directory applies");
    first.app.shutdown().await;

    for _ in 0..3 {
        let again = start_server(folder.path(), &account).await;
        assert_eq!(again.identity, first.identity);
        assert_eq!(again.owner, first.owner);
        assert!(again.services.host().team_members().await.iter().any(|member| member["id"] == "m-1"));
        assert!(again.app.service.store().lock().login("owner", SECRET).is_ok());
        again.app.shutdown().await;
        assert_eq!(hosts_in_file(folder.path()).len(), 1);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_local_server_keeps_its_team_over_restarts_with_no_account() {
    keeps_its_team(signed_out()).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_local_server_keeps_its_team_over_restarts_with_an_account() {
    keeps_its_team(signed_in()).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_local_server_stays_online_when_the_account_changes() {
    let folder = tempfile::tempdir().expect("a folder");
    let run = start_server(folder.path(), &signed_out()).await;
    for state in [signed_in(), signed_out()] {
        run.services.account_events().publish("changed", &json!([state]));
        settle().await;
        assert_eq!(run.services.host().team_identity().await.as_ref(), Some(&run.identity));
        assert!(run.services.host().api_online().await);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_local_server_with_extra_identities_gets_its_first_one_back() {
    let folder = tempfile::tempdir().expect("a folder");
    let first = start_server(folder.path(), &signed_out()).await;
    first.app.shutdown().await;
    for _ in 0..2 {
        let store = open_team_store(folder.path());
        let mut store = store.lock();
        store.deactivate().expect("no active team");
        store.configure("Design studio", "owner", SECRET).expect("an extra team");
    }
    let broken = hosts_in_file(folder.path());
    assert_eq!(broken.len(), 3);

    let again = start_server(folder.path(), &signed_out()).await;
    assert_eq!(again.identity, first.identity);
    assert_eq!(again.owner, first.owner);
    again.app.shutdown().await;
    let ids = |hosts: &[Value]| hosts.iter().map(|host| host["serverId"].clone()).collect::<Vec<_>>();
    assert_eq!(ids(&hosts_in_file(folder.path())), ids(&broken));
}
