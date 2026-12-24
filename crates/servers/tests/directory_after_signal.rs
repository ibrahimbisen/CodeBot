//! Signal tells a change of the account's servers only to the sockets that are open at that moment. The list is read
//! again when a socket opened, because a change before that was told to nobody.
use async_trait::async_trait;
use codebot_app_services::{AppServices, CentralAuth, ServiceError};
use codebot_servers::error::Outcome;
use codebot_servers::manager::{ManagerConfig, RemoteServerManager};
use codebot_servers::store::TokenCipher;
use codebot_team_webrtc::bridge::{Bridge, fake::FakeHost};
use codebot_team_webrtc::messages::IcePolicy;
use serde_json::{Value, json};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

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
    lists: AtomicUsize,
}

#[async_trait]
impl CentralAuth for Account {
    async fn has_session(&self) -> bool {
        true
    }

    async fn get_signed_in_user(&self) -> Result<Value, ServiceError> {
        Ok(json!({ "email": "owner@example.com" }))
    }

    async fn list_remote_hosts(&self) -> Result<Vec<Value>, ServiceError> {
        self.lists.fetch_add(1, Ordering::SeqCst);
        Ok(Vec::new())
    }
}

#[tokio::test(start_paused = true)]
async fn the_list_is_read_again_when_a_socket_of_the_account_opened() {
    let (host, mut pages) = FakeHost::new(false);
    let bridge = Bridge::new(host, IcePolicy::All);
    codebot_team_webrtc::set_app_bridge(bridge.clone());
    let folder = tempfile::tempdir().unwrap();
    let account = Arc::new(Account::default());
    let services = AppServices::default();
    services.install_account(account.clone());
    let manager = RemoteServerManager::new(ManagerConfig::new(folder.path().join("servers.json"), Arc::new(Cipher), services));
    let reads_after = async |seconds: u64| {
        tokio::time::sleep(Duration::from_secs(seconds)).await;
        account.lists.load(Ordering::SeqCst)
    };
    manager.start_event_connections().await;
    assert_eq!(reads_after(10).await, 1, "the read of the start");

    let start = tokio::spawn(async move { bridge.start().await });
    let page = pages.recv().await.expect("the page");
    page.ready();
    start.await.unwrap().unwrap();
    assert_eq!(reads_after(5).await, 1, "a page without an open socket hears nothing");

    page.post(json!({ "type": "signal-ready", "peerId": "own-computer" }), None);
    assert_eq!(reads_after(1).await, 2, "the first open socket reads the list at once");
    page.post(json!({ "type": "host-waiting", "peerId": "studio" }), None);
    page.post(json!({ "type": "signal-ready", "peerId": "own-computer" }), None);
    assert_eq!(reads_after(30).await, 2, "the next ones share one read");
    assert_eq!(reads_after(40).await, 3, "and that read comes after them");
    assert_eq!(reads_after(300).await, 3);
    page.post(json!({ "type": "signal-ready", "peerId": "own-computer" }), None);
    assert_eq!(reads_after(1).await, 4, "a socket that opens again later reads at once");
    manager.stop().await;
}
