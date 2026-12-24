//! A directory refresh (`requestDirectoryRefresh`, `invalidateDirectory`) synchronizes the account's host list, as the
//! `directoryInvalidated` listener of `index.ts` does (`directoryRefresh.refresh(true)` -> `syncRemoteHosts()`).
use async_trait::async_trait;
use codebot_app_services::{AppServices, CentralAuth, ServiceError};
use codebot_servers::error::Outcome;
use codebot_servers::manager::{ManagerConfig, RemoteServerManager};
use codebot_servers::store::TokenCipher;
use serde_json::{Value, json};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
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

struct Account {
    lists: Arc<AtomicUsize>,
    gate: Arc<tokio::sync::Semaphore>,
}

#[async_trait]
impl CentralAuth for Account {
    async fn list_remote_hosts(&self) -> Result<Vec<Value>, ServiceError> {
        self.lists.fetch_add(1, Ordering::SeqCst);
        let _permit = self.gate.acquire().await.unwrap();
        Ok(Vec::new())
    }
}

#[derive(Default)]
struct SignedIn {
    lists: AtomicUsize,
    down: AtomicBool,
    signed_out: AtomicBool,
}

#[async_trait]
impl CentralAuth for SignedIn {
    async fn has_session(&self) -> bool {
        !self.signed_out.load(Ordering::SeqCst)
    }

    async fn list_remote_hosts(&self) -> Result<Vec<Value>, ServiceError> {
        self.lists.fetch_add(1, Ordering::SeqCst);
        if self.down.load(Ordering::SeqCst) { Err(ServiceError::new("fetch failed")) } else { Ok(Vec::new()) }
    }
}

struct Watched {
    account: Arc<SignedIn>,
    manager: RemoteServerManager,
    _folder: tempfile::TempDir,
}

impl Watched {
    async fn start(account: SignedIn) -> Self {
        let folder = tempfile::tempdir().unwrap();
        let account = Arc::new(account);
        let services = AppServices::default();
        services.install_account(account.clone());
        let file = folder.path().join("servers.json");
        let manager = RemoteServerManager::new(ManagerConfig::new(file, Arc::new(Cipher), services));
        manager.start_event_connections().await;
        Self { account, manager, _folder: folder }
    }

    async fn reads_after(&self, minutes: u64) -> usize {
        tokio::time::sleep(Duration::from_secs(minutes * 60 + 10)).await;
        self.account.lists.load(Ordering::SeqCst)
    }
}

async fn wait_for(lists: &AtomicUsize, expected: usize) {
    for _ in 0..200 {
        if lists.load(Ordering::SeqCst) >= expected {
            tokio::time::sleep(std::time::Duration::from_millis(30)).await;
            return;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    panic!("hosts list fetched {} times, expected {expected}", lists.load(Ordering::SeqCst));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_change_during_a_running_read_reads_the_list_one_more_time() {
    let folder = tempfile::tempdir().unwrap();
    let lists = Arc::new(AtomicUsize::new(0));
    let gate = Arc::new(tokio::sync::Semaphore::new(0));
    let services = AppServices::default();
    services.install_account(Arc::new(Account { lists: lists.clone(), gate: gate.clone() }));
    let manager = RemoteServerManager::new(ManagerConfig::new(folder.path().join("servers.json"), Arc::new(Cipher), services));
    let events = Arc::new(AtomicUsize::new(0));
    let seen = events.clone();
    manager
        .hub()
        .subscribe(move |name, _| {
            if name == "directoryInvalidated" {
                seen.fetch_add(1, Ordering::SeqCst);
            }
        })
        .keep();

    manager.request_directory_refresh();
    wait_for(&lists, 1).await;
    manager.request_directory_refresh();
    manager.request_directory_refresh();
    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    assert_eq!(lists.load(Ordering::SeqCst), 1);
    assert_eq!(events.load(Ordering::SeqCst), 3);
    gate.add_permits(10);
    wait_for(&lists, 2).await;
    assert_eq!(lists.load(Ordering::SeqCst), 2);

    manager.invalidate_directory().await;
    wait_for(&lists, 3).await;
    assert_eq!(lists.load(Ordering::SeqCst), 3);
    assert_eq!(events.load(Ordering::SeqCst), 4);
}

#[tokio::test(start_paused = true)]
async fn an_app_in_use_reads_the_list_of_computers_again_every_15_minutes() {
    let app = Watched::start(SignedIn::default()).await;
    assert_eq!(app.reads_after(0).await, 1);
    assert_eq!(app.reads_after(10).await, 1);
    assert_eq!(app.reads_after(10).await, 2);
    app.manager.set_app_focused(false).await;
    assert_eq!(app.reads_after(120).await, 2);
    app.manager.set_app_focused(true).await;
    assert_eq!(app.reads_after(0).await, 3);
    app.manager.stop().await;
}

#[tokio::test(start_paused = true)]
async fn a_failed_read_of_the_list_is_made_again_after_a_minute() {
    let app = Watched::start(SignedIn { down: AtomicBool::new(true), ..SignedIn::default() }).await;
    assert_eq!(app.reads_after(0).await, 1);
    app.account.down.store(false, Ordering::SeqCst);
    assert_eq!(app.reads_after(1).await, 2);
    assert_eq!(app.reads_after(10).await, 2);
    app.manager.stop().await;
}

#[tokio::test(start_paused = true)]
async fn an_app_without_an_account_does_not_read_the_list() {
    let app = Watched::start(SignedIn { signed_out: AtomicBool::new(true), ..SignedIn::default() }).await;
    assert_eq!(app.reads_after(60).await, 0);
    app.manager.stop().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn the_settings_of_a_webrtc_computer_read_the_account_list_and_not_an_http_address() {
    let folder = tempfile::tempdir().unwrap();
    let path = folder.path().join("servers.json");
    let host = "436be359-9459-41b2-9fb2-5db276b6d239";
    std::fs::write(
        &path,
        serde_json::to_vec(&json!({
            "version": 1,
            "activeServerId": "local",
            "servers": [{
                "id": host,
                "name": "Studio",
                "apiUrl": format!("webrtc://{host}"),
                "fingerprint": "",
                "username": "owner@example.com",
                "encryptedToken": "",
                "remoteDesktopAvailable": false,
                "logoVersion": null,
                "role": "owner",
                "transport": "webrtc-v2",
            }],
        }))
        .unwrap(),
    )
    .unwrap();
    let lists = Arc::new(AtomicUsize::new(0));
    let services = AppServices::default();
    services.install_account(Arc::new(Account { lists: lists.clone(), gate: Arc::new(tokio::sync::Semaphore::new(10)) }));
    let manager = RemoteServerManager::new(ManagerConfig::new(path, Arc::new(Cipher), services));
    manager.initialize().await.unwrap();
    let summary = manager.refresh_identity(host).await.unwrap();
    assert_eq!(summary["name"], "Studio");
    assert_eq!(lists.load(Ordering::SeqCst), 1);
    // `login` takes the same path: before, it sent a request to `webrtc://<host>` and set the host to "offline".
    let state = summary["state"].clone();
    let summary = manager.login(host).await.unwrap();
    assert_eq!(summary["name"], "Studio");
    assert_eq!(summary["state"], state);
    assert_eq!(lists.load(Ordering::SeqCst), 2);
}
