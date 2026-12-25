//! `messaging:*` in the core: the pure text and event functions (`codebot_messaging::dispatch`) and the stateful
//! direct-mode host (`codebot_messaging::host::MessagingHost`: tokens in the OS secret store, live Telegram, Discord and
//! Slack bot connections). The TypeScript messaging service uses them only when `CODEBOT_RUST_MESSAGING` is on (and
//! `CODEBOT_RUST_CORE`); registering costs nothing while nobody calls them: the host opens no connection, reads no
//! token and opens no database until a call asks for it.
//!
//! Events: the host's `messaging:conn` events go to the event sink of the client that called a host method last
//! (the sidecar has one client), like `os:launcher`.
//!
//! Errors keep the crate's code and its `data` (`ADAPTER_FAILED` with the platform error, `DIRECT_FAILED` with the
//! token error code, `UNKNOWN_HANDLE`): the TypeScript proxy turns them back into its own error classes.
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use codebot_bridge::protocol::RpcError;
use codebot_bridge::server::{EventSink, Registry};
use codebot_messaging::dispatch::MessagingError;
use codebot_messaging::history::{MessagingHistoryStore, ThreadedEntry};
use codebot_messaging::host::{HostEvent, MessagingHost};
use codebot_messaging::types::{ContextEntry, HistoryFilter};
use tokio::sync::mpsc;

/// `MessagingError` as a JSON-RPC error: same code, same text, `data` passed through.
pub fn rpc_error(error: MessagingError) -> RpcError {
    let mut rpc = RpcError::new(error.code, error.message);
    rpc.data = error.data;
    rpc
}

/// The pure functions (`dispatch::METHODS`). The regex work on long texts can take a few milliseconds, so the calls
/// run off the async workers.
pub fn register_messaging(registry: &mut Registry) {
    for method in codebot_messaging::dispatch::METHODS {
        registry.register(method, |call| async move {
            tokio::task::spawn_blocking(move || codebot_messaging::dispatch::call(&call.method, &call.params))
                .await
                .map_err(|e| RpcError::internal(format!("The messaging task failed: {e}")))?
                .map_err(rpc_error)
        });
    }
}

/// The app's messaging history: `codebot.db` of `CODEBOT_USER_DATA`, opened on first use ([`LazyHistory`]). Without
/// the variable there is no history, like a TS driver without a store. The direct-mode host and the WhatsApp host
/// share it.
pub fn app_history() -> Option<Arc<dyn MessagingHistoryStore>> {
    std::env::var_os("CODEBOT_USER_DATA")
        .filter(|v| !v.is_empty())
        .map(|dir| Arc::new(LazyHistory::new(PathBuf::from(dir))) as Arc<dyn MessagingHistoryStore>)
}

/// The app's direct-mode host: tokens in the OS secret store (`KeyringVault`), history in `history` (the app's is
/// [`app_history`]). Register it with [`register_messaging_host`]. The end-to-end harness can point it at a local
/// mock instead ([`TEST_ORIGIN_ENV`]).
pub fn app_messaging_host(
    history: Option<Arc<dyn MessagingHistoryStore>>,
) -> (Arc<MessagingHost>, mpsc::Receiver<HostEvent>) {
    let test_build = codebot_os::test_mode::BUILT_IN;
    let origin = test_build.then(|| std::env::var(TEST_ORIGIN_ENV).ok()).flatten();
    app_messaging_host_with(origin.as_deref(), test_build, history)
}

/// [`app_messaging_host`] with the value of [`TEST_ORIGIN_ENV`] given (read only when `debug_build`).
pub fn app_messaging_host_with(
    test_origin: Option<&str>,
    debug_build: bool,
    history: Option<Arc<dyn MessagingHistoryStore>>,
) -> (Arc<MessagingHost>, mpsc::Receiver<HostEvent>) {
    let (events_tx, events_rx) = mpsc::channel(1024);
    if let Some(origins) = test_settings(test_origin, debug_build) {
        tracing::warn!(telegram = %origins.telegram_api, "messaging: test mode, direct mode uses a local mock and keeps tokens in memory");
        let vault = Arc::new(codebot_messaging::direct::vault::MemoryVault::default());
        let options = codebot_messaging::direct::driver::DirectClientOptions::default();
        return (Arc::new(MessagingHost::with_settings(events_tx, vault, history, origins, options)), events_rx);
    }
    let vault = Arc::new(codebot_messaging::direct::vault::KeyringVault::new());
    (Arc::new(MessagingHost::new(events_tx, vault, history)), events_rx)
}

/// Test switch of the end-to-end harness: the origin of a local mock, `http://127.0.0.1:<port>` or
/// `http://[::1]:<port>` (nothing else is accepted). With it, every direct-mode platform talks to that mock (Telegram
/// and Slack at its root, Discord's REST API at `/api/v10` and its gateway at `ws://<host>:<port>/`), and the tokens
/// stay in memory (`MemoryVault`): a test never reaches a real platform and never writes the OS secret store. Only
/// test builds read it (`codebot_os::test_mode::BUILT_IN`); a release build does not know it.
pub const TEST_ORIGIN_ENV: &str = "CODEBOT_MESSAGING_TEST_ORIGIN";

/// The direct-mode origins for a mock at `origin`, or `None` when it is not a loopback HTTP origin with a port.
pub fn test_origins(origin: &str) -> Option<codebot_messaging::direct::DirectOrigins> {
    let rest = origin.strip_prefix("http://")?;
    let (host, port) = rest.strip_suffix('/').unwrap_or(rest).rsplit_once(':')?;
    if !matches!(host, "127.0.0.1" | "[::1]") || port.is_empty() || !port.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let port: u16 = port.parse().ok().filter(|port| *port != 0)?;
    Some(codebot_messaging::direct::DirectOrigins {
        slack_api: format!("http://{host}:{port}"),
        discord_api: format!("http://{host}:{port}/api/v10"),
        discord_gateway: format!("ws://{host}:{port}/?v=10&encoding=json"),
        telegram_api: format!("http://{host}:{port}"),
    })
}

/// [`TEST_ORIGIN_ENV`] as read at start: `None` when it is not set. A value that is not a loopback origin, or any
/// value in a release build, is refused with a warning, and the app's settings stay.
fn test_settings(value: Option<&str>, debug_build: bool) -> Option<codebot_messaging::direct::DirectOrigins> {
    if !codebot_os::test_mode::BUILT_IN {
        return None;
    }
    let value = value.map(str::trim).filter(|value| !value.is_empty())?;
    if !debug_build {
        tracing::warn!("{TEST_ORIGIN_ENV} is ignored: only debug builds read it");
        return None;
    }
    let origins = test_origins(value);
    if origins.is_none() {
        tracing::warn!(
            value,
            "{TEST_ORIGIN_ENV} is ignored: it must be http://127.0.0.1:<port> or http://[::1]:<port>"
        );
    }
    origins
}

/// Registers every name of `host::METHODS` on `host` (async calls, no blocking thread: the host does its own blocking
/// work off the workers) and forwards `events` to the newest caller. Call `host.shutdown()` at exit.
pub fn register_messaging_host(
    registry: &mut Registry,
    host: Arc<MessagingHost>,
    mut events: mpsc::Receiver<HostEvent>,
) {
    let sink: Arc<Mutex<Option<EventSink>>> = Arc::default();
    let forward = Arc::clone(&sink);
    // Ends when the host (the only sender) is dropped.
    tokio::spawn(async move {
        while let Some(event) = events.recv().await {
            let target = forward.lock().unwrap_or_else(|e| e.into_inner()).clone();
            if let Some(target) = target {
                target.emit(event.name, event.payload).await;
            }
        }
    });
    for method in codebot_messaging::host::METHODS {
        let host = Arc::clone(&host);
        let sink = Arc::clone(&sink);
        registry.register(method, move |call| {
            let host = Arc::clone(&host);
            let sink = Arc::clone(&sink);
            async move {
                *sink.lock().unwrap_or_else(|e| e.into_inner()) = Some(call.events.clone());
                host.call(&call.method, call.params).await.map_err(rpc_error)
            }
        });
    }
}

/// How long a failed database open is remembered before the next try.
const RETRY_OPEN: Duration = Duration::from_secs(30);

/// `DbHistoryStore` on its own connection to `codebot.db`, opened on the first history call (not at start, so the
/// core never touches the database while direct mode is unused). An open failure is logged and the history is empty
/// (saves report "not new") until a retry after [`RETRY_OPEN`] works.
pub struct LazyHistory {
    user_data: PathBuf,
    state: Mutex<HistoryState>,
}

enum HistoryState {
    Closed,
    Open(Arc<codebot_messaging::db_store::DbHistoryStore>),
    Failed(Instant),
}

impl LazyHistory {
    pub fn new(user_data: PathBuf) -> Self {
        Self { user_data, state: Mutex::new(HistoryState::Closed) }
    }

    fn store(&self) -> Option<Arc<codebot_messaging::db_store::DbHistoryStore>> {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        match &*state {
            HistoryState::Open(store) => return Some(Arc::clone(store)),
            HistoryState::Failed(at) if at.elapsed() < RETRY_OPEN => return None,
            _ => {}
        }
        match codebot_db::store::CodeBotDb::open(&self.user_data) {
            Ok(db) => {
                let store = Arc::new(codebot_messaging::db_store::DbHistoryStore::new(
                    codebot_messaging::db_store::SharedDb::new(db),
                ));
                *state = HistoryState::Open(Arc::clone(&store));
                Some(store)
            }
            Err(error) => {
                tracing::warn!(user_data = ?self.user_data, %error, "The messaging history could not open codebot.db.");
                *state = HistoryState::Failed(Instant::now());
                None
            }
        }
    }
}

impl MessagingHistoryStore for LazyHistory {
    fn save(
        &self,
        connection_id: &str,
        platform_channel_id: &str,
        thread_key: &str,
        author_id: &str,
        entry: &ContextEntry,
        saved_at: &str,
    ) -> bool {
        self.store().is_some_and(|s| s.save(connection_id, platform_channel_id, thread_key, author_id, entry, saved_at))
    }

    fn between(
        &self,
        connection_id: &str,
        platform_channel_id: &str,
        thread_key: &str,
        after_id: Option<&str>,
        before_id: &str,
    ) -> Vec<ContextEntry> {
        self.store()
            .map(|s| s.between(connection_id, platform_channel_id, thread_key, after_id, before_id))
            .unwrap_or_default()
    }

    fn latest(&self, connection_id: &str, platform_channel_id: &str, limit: usize) -> Vec<ThreadedEntry> {
        self.store().map(|s| s.latest(connection_id, platform_channel_id, limit)).unwrap_or_default()
    }

    fn recent(
        &self,
        connection_id: &str,
        platform_channel_id: &str,
        thread_key: Option<&str>,
        limit: usize,
        filter: &HistoryFilter,
    ) -> Vec<ContextEntry> {
        self.store()
            .map(|s| s.recent(connection_id, platform_channel_id, thread_key, limit, filter))
            .unwrap_or_default()
    }

    fn save_file_path(
        &self,
        connection_id: &str,
        platform_channel_id: &str,
        message_id: &str,
        file_id: &str,
        path: &str,
        size: u64,
    ) -> bool {
        self.store()
            .is_some_and(|s| s.save_file_path(connection_id, platform_channel_id, message_id, file_id, path, size))
    }

    fn saved_file(
        &self,
        connection_id: &str,
        platform_channel_id: &str,
        message_id: &str,
        file_id: &str,
    ) -> Option<String> {
        self.store()?.saved_file(connection_id, platform_channel_id, message_id, file_id)
    }

    fn prune(&self, saved_before: &str) -> Vec<String> {
        self.store().map(|s| s.prune(saved_before)).unwrap_or_default()
    }

    fn forget_message(
        &self,
        connection_id: &str,
        platform_channel_id: &str,
        message_id: &str,
        author_id: &str,
    ) -> Vec<String> {
        self.store()
            .map(|s| s.forget_message(connection_id, platform_channel_id, message_id, author_id))
            .unwrap_or_default()
    }

    fn edit_message(
        &self,
        connection_id: &str,
        platform_channel_id: &str,
        message_id: &str,
        author_id: &str,
        text: &str,
    ) {
        if let Some(store) = self.store() {
            store.edit_message(connection_id, platform_channel_id, message_id, author_id, text);
        }
    }

    fn trim_files(&self, connection_id: &str, max_bytes: u64) -> Vec<String> {
        self.store().map(|s| s.trim_files(connection_id, max_bytes)).unwrap_or_default()
    }

    fn forget(&self, connection_id: &str) -> Vec<String> {
        self.store().map(|s| s.forget(connection_id)).unwrap_or_default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    #[test]
    fn the_test_origin_must_be_loopback_http_with_a_port() {
        let origins = test_origins("http://127.0.0.1:4321/").unwrap();
        assert_eq!(origins.telegram_api, "http://127.0.0.1:4321");
        assert_eq!(origins.slack_api, "http://127.0.0.1:4321");
        assert_eq!(origins.discord_api, "http://127.0.0.1:4321/api/v10");
        assert_eq!(origins.discord_gateway, "ws://127.0.0.1:4321/?v=10&encoding=json");
        assert_eq!(test_origins("http://[::1]:80").unwrap().telegram_api, "http://[::1]:80");
        for refused in [
            "https://127.0.0.1:4321",
            "http://localhost:4321",
            "http://127.0.0.2:4321",
            "http://127.0.0.1",
            "http://127.0.0.1:",
            "http://127.0.0.1:0",
            "http://127.0.0.1:+80",
            "http://127.0.0.1:70000",
            "http://127.0.0.1:4321/path",
            "http://user@127.0.0.1:4321",
            "http://api.telegram.org:443",
            "http://[::1]",
        ] {
            assert!(test_origins(refused).is_none(), "{refused}");
        }
        assert!(test_settings(None, true).is_none());
        assert!(test_settings(Some("  "), true).is_none());
        assert!(test_settings(Some("http://127.0.0.1:4321"), false).is_none(), "a release build ignores it");
        assert!(test_settings(Some("http://example.com:80"), true).is_none());
        assert!(test_settings(Some(" http://127.0.0.1:4321 "), true).is_some());
    }

    /// A Telegram Bot API stand-in: answers `getMe`, `getWebhookInfo` and `getUpdates` and records each path.
    async fn telegram_mock() -> (String, Arc<Mutex<Vec<String>>>) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let origin = format!("http://{}", listener.local_addr().unwrap());
        let paths: Arc<Mutex<Vec<String>>> = Arc::default();
        let seen = Arc::clone(&paths);
        tokio::spawn(async move {
            while let Ok((mut stream, _)) = listener.accept().await {
                let seen = Arc::clone(&seen);
                tokio::spawn(async move {
                    let mut request = Vec::new();
                    let mut buffer = [0u8; 4096];
                    // The head, then as many body bytes as Content-Length names.
                    loop {
                        let Ok(read) = stream.read(&mut buffer).await else { return };
                        if read == 0 {
                            return;
                        }
                        request.extend_from_slice(&buffer[..read]);
                        let text = String::from_utf8_lossy(&request);
                        if let Some(end) = text.find("\r\n\r\n") {
                            let length = text[..end]
                                .lines()
                                .find_map(|line| {
                                    line.to_ascii_lowercase()
                                        .strip_prefix("content-length:")
                                        .map(|v| v.trim().parse().unwrap_or(0))
                                })
                                .unwrap_or(0usize);
                            if request.len() >= end + 4 + length {
                                break;
                            }
                        }
                    }
                    let text = String::from_utf8_lossy(&request);
                    let path = text.split_whitespace().nth(1).unwrap_or_default().to_owned();
                    let result = match path.rsplit('/').next().unwrap_or_default() {
                        "getMe" => json!({ "id": 42, "is_bot": true, "first_name": "Mock", "username": "mock_bot" }),
                        "getWebhookInfo" => json!({ "url": "", "pending_update_count": 0 }),
                        _ => json!([]),
                    };
                    seen.lock().unwrap().push(path);
                    let body = json!({ "ok": true, "result": result }).to_string();
                    let reply = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    );
                    let _ = stream.write_all(reply.as_bytes()).await;
                });
            }
        });
        (origin, paths)
    }

    /// With the test switch, a probe reaches the local mock, not api.telegram.org.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn the_test_switch_points_direct_mode_at_the_mock() {
        let (origin, paths) = telegram_mock().await;
        let (host, _events) = app_messaging_host_with(Some(&origin), true, None);
        let token = "123456789:AAE2eFakeTokenForTheCoreTestOnly0000";
        let probe: Value = host
            .call("messaging:direct.probe", json!({ "platform": "telegram", "botToken": token }))
            .await
            .unwrap_or_else(|error| panic!("the probe failed: {}", error.message));
        assert_eq!(probe["botName"], "mock_bot", "{probe}");
        assert_eq!(probe["botUserId"], "42", "{probe}");
        let paths = paths.lock().unwrap().clone();
        assert!(paths.contains(&format!("/bot{token}/getMe")), "{paths:?}");
        host.shutdown().await;
    }
}
