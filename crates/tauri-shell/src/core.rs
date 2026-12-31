//! In-process codebot-core: the same JSON-RPC server (`codebot_bridge::server::serve`) that the `codebot-core`
//! sidecar runs, started inside the shell on a private tokio runtime and joined to the shell by an in-memory pipe.
//!
//! Why in-process and not a child process (69bec9a41:docs/rust-migration/runtime-pattern.md): the shell and the services are
//! one Rust program, so a pipe to a second process only adds a spawn and a copy. The wire is still the bridge
//! protocol (newline JSON frames, `$/cancel`, bounded queues, `shutdown`), so swapping to the sidecar later means
//! replacing the duplex stream with the child's stdio. Nothing in `ipc.rs` changes.
//!
//! Runtime rules followed: the services and the server are owned by this struct; `shutdown` closes the pipe,
//! stops the server, then closes the workspace; a watchdog thread ends the process when shutdown hangs.
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use codebot_bridge::protocol::RpcError;
use codebot_bridge::server::{ServerConfig, serve};
use codebot_core::{Background, Services, ServicesConfig};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader, DuplexStream};
use tokio::runtime::Runtime;
use tokio::sync::oneshot;
use tokio_util::sync::CancellationToken;

type Pending = Arc<Mutex<HashMap<u64, oneshot::Sender<Result<Value, RpcError>>>>>;

const MAX_CALL_BYTES: usize = 512 * 1024 * 1024;

/// Called for every server event `(channel, payload)`; the shell turns it into the `codebot://ipc` Tauri event.
pub type EventHandler = Arc<dyn Fn(String, Value) + Send + Sync>;

/// The handler for the renderer: only the core events of `codebot_core::domain_endpoints::RENDERER_EVENTS` (app
/// events such as `explorer:changed`) reach `emit`. Internal events (`$/ready`, `os:launcher`, `messaging:conn`,
/// `runtime:host.call`, `team:egress.frame`, ...) never leave the shell.
pub fn renderer_events(emit: impl Fn(String, Value) + Send + Sync + 'static) -> EventHandler {
    Arc::new(move |channel, value| {
        if codebot_core::domain_endpoints::renderer_may_receive(&channel) {
            emit(channel, value);
        }
    })
}

pub struct Core {
    runtime: Runtime,
    background: Background,
    writer: tokio::sync::Mutex<tokio::io::WriteHalf<DuplexStream>>,
    pending: Pending,
    next_id: AtomicU64,
    stop: CancellationToken,
    methods: Vec<String>,
    /// The channel groups' context (see [`Core::context`]).
    context: Option<codebot_core::channels::Context>,
}

/// Folders for the in-process core. Order: the real agents of the app data in `CODEBOT_USER_DATA` (a copy or a test
/// profile, read only; see `codebot_core::app_config`); else every scope shares the folders in
/// `CODEBOT_TAURI_FOLDERS` (path list, test setting); else the current directory.
pub fn services_config() -> ServicesConfig {
    if codebot_core::app_config::user_data_from_env().is_some() {
        return ServicesConfig::from_env();
    }
    ServicesConfig::with_shared_folders(configured_folders())
}

pub fn configured_folders() -> Vec<String> {
    match std::env::var_os("CODEBOT_TAURI_FOLDERS") {
        Some(list) => {
            std::env::split_paths(&list).map(|p| p.to_string_lossy().into_owned()).filter(|p| !p.is_empty()).collect()
        }
        None => vec![std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")).to_string_lossy().into_owned()],
    }
}

const DATABASE_CLOSE_LIMIT: Duration = Duration::from_millis(1_500);

impl Core {
    pub fn start(config: ServicesConfig, on_event: EventHandler) -> Arc<Self> {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(std::thread::available_parallelism().map_or(4, |count| count.get()).clamp(4, 8))
            .enable_all()
            .thread_name("codebot-core")
            .build()
            .expect("tokio runtime");
        let (client, server) = tokio::io::duplex(1 << 20);
        let stop = CancellationToken::new();
        let pending: Pending = Arc::default();
        // The app events of the channel groups outside of a call go to the renderer the same way.
        let config = if config.app_events.is_none() { config.with_app_events(on_event.clone()) } else { config };
        let (background, registry, methods, context) = {
            let _guard = runtime.enter();
            let services = Services::register_with(config);
            // The renderer may call only the registered methods that are app channels themselves (the explorer);
            // every internal method stays for the shell's own routes (`routes.rs`).
            let methods = services
                .registry
                .methods()
                .into_iter()
                .filter(|m| codebot_core::domain_endpoints::renderer_may_call(m))
                .collect();
            (services.background, services.registry, methods, services.context)
        };
        let (server_read, server_write) = tokio::io::split(server);
        let token = stop.clone();
        let limits = ServerConfig { max_frame_bytes: MAX_CALL_BYTES, ..ServerConfig::default() };
        runtime.spawn(async move {
            let reason = serve(BufReader::new(server_read), server_write, registry, limits, token).await;
            tracing::info!(?reason, "in-process core stopped");
        });
        let (client_read, client_write) = tokio::io::split(client);
        let reader_pending = pending.clone();
        runtime.spawn(async move {
            let mut lines = BufReader::new(client_read).lines();
            while let Ok(Some(line)) = lines.next_line().await {
                let Ok(frame) = serde_json::from_str::<Value>(&line) else { continue };
                if let Some(event) = frame.get("event").and_then(Value::as_str) {
                    on_event(event.to_owned(), frame.get("payload").cloned().unwrap_or(Value::Null));
                } else if let Some(id) = frame.get("id").and_then(Value::as_u64) {
                    let outcome =
                        match frame.get("error") {
                            Some(error) => Err(serde_json::from_value(error.clone())
                                .unwrap_or_else(|e| RpcError::internal(e.to_string()))),
                            None => Ok(frame.get("result").cloned().unwrap_or(Value::Null)),
                        };
                    if let Some(tx) = reader_pending.lock().unwrap().remove(&id) {
                        let _ = tx.send(outcome);
                    }
                }
            }
        });
        Arc::new(Self {
            runtime,
            background,
            context,
            writer: tokio::sync::Mutex::new(client_write),
            pending,
            next_id: AtomicU64::new(1),
            stop,
            methods,
        })
    }

    /// The context of the core's channel groups (`None` without an app data folder): the shell's own features read
    /// the groups' shared state through it (`codebot_core::channels::Context::shared`), for example the preview pages
    /// of `codebot-visual://` or the workflow notices. Call it on any thread; nothing here blocks.
    #[allow(dead_code, reason = "for SHELL-FEAT's visual scheme and workflow notices, which are not written yet")]
    pub fn context(&self) -> Option<&codebot_core::channels::Context> {
        self.context.as_ref()
    }

    /// The core's tokio runtime, for the work of the local server child (HEADLESS: `codebot_local_server`), which
    /// serves on it.
    pub fn runtime_handle(&self) -> tokio::runtime::Handle {
        self.runtime.handle().clone()
    }

    /// Core methods the renderer may name directly; `ipc_invoke` uses this as its allow-list. The shell itself may
    /// `request` any registered method.
    pub fn has_method(&self, method: &str) -> bool {
        self.methods.iter().any(|m| m == method)
    }

    /// Sends one request and waits for the answer. Cancelling the returned future sends `$/cancel`.
    pub async fn request(self: &Arc<Self>, method: &str, params: Value) -> Result<Value, RpcError> {
        let core = self.clone();
        let method = method.to_owned();
        // Run on the core runtime so the Tauri async runtime never blocks on it.
        self.runtime
            .spawn(async move { core.request_inner(&method, params).await })
            .await
            .map_err(|e| RpcError::internal(e.to_string()))?
    }

    async fn request_inner(&self, method: &str, params: Value) -> Result<Value, RpcError> {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = oneshot::channel();
        self.pending.lock().unwrap().insert(id, tx);
        let mut frame = serde_json::to_vec(&json!({ "id": id, "method": method, "params": params }))
            .map_err(|e| RpcError::internal(e.to_string()))?;
        frame.push(b'\n');
        {
            let mut writer = self.writer.lock().await;
            if writer.write_all(&frame).await.is_err() || writer.flush().await.is_err() {
                self.pending.lock().unwrap().remove(&id);
                return Err(RpcError::internal("the in-process core is closed"));
            }
        }
        rx.await.unwrap_or_else(|_| Err(RpcError::internal("the in-process core stopped before answering")))
    }

    /// Gives the Velm host the app's folders (`crate::velm::configure`). Call it before the renderer can call `velm:*`:
    /// the host refuses new folders while velmd runs.
    pub fn configure_velm(&self, update: codebot_velm_host::Configure) -> Result<(), String> {
        let velm = Arc::clone(&self.background.velm);
        self.runtime.block_on(async move { velm.configure(update).await }).map_err(|problem| problem.to_string())
    }

    /// The app's preference files of the data folder (`codebot_core::app_prefs`), when the core has the folder.
    pub fn app_preferences(&self) -> Option<Arc<codebot_core::app_prefs::AppPreferences>> {
        self.background.app.clone()
    }

    /// The shared services of the app (agent service, account, host, remote servers; `codebot_app_services`).
    pub fn app_services(&self) -> codebot_app_services::AppServices {
        self.background.services.clone()
    }

    /// Sends an event of the app windows to the groups of the core. The main thread has no tokio runtime, and the
    /// listeners start tasks.
    pub fn publish_shell_event(&self, name: &str, args: &Value) {
        let _guard = self.runtime.enter();
        self.app_services().shell_events().publish(name, args);
    }

    /// The Velm host's state now: whether the flag is on, whether this system is supported, whether velmd runs.
    pub fn velm_snapshot(&self) -> codebot_velm_host::Snapshot {
        self.background.velm.snapshot()
    }

    /// True while velmd runs or starts (then an exit stops it in order first, see `crate::velm::ExitGate`).
    pub fn velm_active(&self) -> bool {
        use codebot_velm_host::State;
        matches!(self.background.velm.snapshot().state, State::Starting | State::Ready | State::Restarting)
    }

    /// `velm:stop` before exit: with `flush`, the Velm page pushes its edits first (it answers through `velm:flush-done`,
    /// so its window must still be there). Waits at most `crate::velm::STOP_LIMIT`; never fails (velmd also stops by
    /// itself when the core ends).
    pub async fn stop_velm(self: &Arc<Self>, flush: bool) {
        let stop = self.request("velm:stop", json!({ "flush": flush }));
        match tokio::time::timeout(crate::velm::STOP_LIMIT, stop).await {
            Ok(Ok(_)) => tracing::info!(flush, "velm: stopped before exit"),
            Ok(Err(error)) => tracing::warn!(%error.message, "velm: the stop before exit failed"),
            Err(_) => tracing::warn!("velm: velmd did not stop in time before exit; it stops by itself"),
        }
    }

    /// Stops the server, then the background services of the core (`codebot_core::Background::shutdown`: routine
    /// timer, messaging connections, egress links, workspace watchers and child processes, velmd). Ends the process if
    /// this hangs.
    pub fn shutdown(&self) {
        codebot_bridge::runtime::arm_watchdog(Duration::from_secs(8), 0);
        self.stop.cancel();
        let cleanup = self.background.clone().shutdown();
        self.runtime.block_on(async move {
            let _ = tokio::time::timeout(Duration::from_secs(4), cleanup).await;
        });
        if !self.background.close_database(DATABASE_CLOSE_LIMIT) {
            tracing::warn!("the app database did not close in time; the next start checks it");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn core_for(dir: &std::path::Path) -> Arc<Core> {
        Core::start(ServicesConfig::with_shared_folders(vec![dir.to_string_lossy().into_owned()]), Arc::new(|_, _| {}))
    }

    #[test]
    fn lists_real_files_through_the_in_process_bridge() {
        let dir = std::env::temp_dir().join(format!("codebot-tauri-core-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("src")).unwrap();
        std::fs::write(dir.join("readme.md"), "# hi\n").unwrap();
        let core = core_for(&dir);
        let root = dir.to_string_lossy().into_owned();
        let handle = core.runtime.handle().clone();
        let roots = handle
            .block_on(core.request("explorer:roots", json!({ "serverId": "local", "payload": { "agentId": "a" } })))
            .unwrap();
        assert_eq!(roots["roots"].as_array().unwrap().len(), 1);
        let listing = handle
            .block_on(core.request(
                "explorer:list",
                json!({ "serverId": "local", "payload": { "scope": { "agentId": "a" }, "path": root } }),
            ))
            .unwrap();
        let names: Vec<&str> =
            listing["entries"].as_array().unwrap().iter().map(|e| e["name"].as_str().unwrap()).collect();
        assert_eq!(names, ["src", "readme.md"]);
        // Main-process helper groups are not callable from the renderer.
        for internal in [
            "catalog:skills.slugify",
            "os:idle.seconds",
            "os:machine.metrics",
            "services:agents.parseSave",
            "workflows:cron.next",
            "messaging:text.chunks",
            "workspace:local-server.start",
            "workspace:port.open",
            "whatsapp:init",
            "whatsapp:store.open",
            "whatsapp:session.send",
        ] {
            assert!(!core.has_method(internal), "{internal} must be hidden");
        }
        let missing = handle.block_on(core.request("explorer:nope", json!({}))).unwrap_err();
        assert_eq!(missing.code, codebot_bridge::protocol::code::METHOD_NOT_FOUND);
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn a_call_with_the_longest_recording_reaches_the_core() {
        let dir = tempfile::tempdir().unwrap();
        let core = core_for(dir.path());
        let audio = "A".repeat(26 * 1024 * 1024);
        let answer = core.runtime.handle().clone().block_on(core.request("explorer:nope", json!({ "audio": audio })));
        assert_eq!(answer.unwrap_err().code, codebot_bridge::protocol::code::METHOD_NOT_FOUND);
    }

    #[test]
    fn internal_core_events_never_reach_the_renderer() {
        let seen: Arc<Mutex<Vec<String>>> = Arc::default();
        let record = seen.clone();
        let core = Core::start(
            ServicesConfig::with_shared_folders(vec![]),
            renderer_events(move |channel, _| record.lock().unwrap().push(channel)),
        );
        let handle = core.runtime.handle().clone();
        // An egress link of the computer side refuses a site on this computer: the refusal is a `team:egress.frame`
        // event of the core (internal), as is the server's `$/ready`.
        handle.block_on(core.request("team:egress.attach", json!({ "channelId": "h1", "role": "host" }))).unwrap();
        let open = codebot_team_open_frame();
        let answer = handle
            .block_on(core.request("team:egress.receive", json!({ "channelId": "h1", "seq": 0, "text": open })))
            .unwrap();
        assert_eq!(answer, json!({ "closed": false }));
        let status = handle.block_on(core.request("team:egress.status", json!({}))).unwrap();
        assert_eq!(status["channels"][0]["channelId"], "h1");
        // The refusal frame is sent by the link's own task: give it time to arrive.
        handle.block_on(async { tokio::time::sleep(Duration::from_millis(300)).await });
        assert!(seen.lock().unwrap().is_empty(), "internal events reached the renderer: {:?}", seen.lock().unwrap());

        // The filter itself: app events pass, everything else stays.
        let passed: Arc<Mutex<Vec<String>>> = Arc::default();
        let record = passed.clone();
        let handler = renderer_events(move |channel, _| record.lock().unwrap().push(channel));
        for channel in [
            "explorer:changed",
            "$/ready",
            "os:launcher",
            "messaging:conn",
            "whatsapp:host",
            "whatsapp:conn",
            "team:egress.frame",
            "runtime:host.call",
        ] {
            handler(channel.to_owned(), json!({}));
        }
        assert_eq!(*passed.lock().unwrap(), ["explorer:changed"]);
        // No `core.shutdown()` here: it arms the exit watchdog of the process.
    }

    #[test]
    fn the_channel_groups_reach_the_core_and_the_shell_handles_none_of_them() {
        // As the test mode of the app: the groups' ciphers never open the system key store.
        codebot_core::channels::use_test_keys(None);
        let data = tempfile::tempdir().unwrap();
        let core = Core::start(
            ServicesConfig::with_shared_folders(vec![]).with_user_data(data.path().to_path_buf()),
            Arc::new(|_, _| {}),
        );
        for group in codebot_core::channels::GROUPS {
            for channel in group.requests {
                // `dispatch` asks these before the core: none of them may answer a group's channel.
                let shell = crate::features::handles(channel)
                    || crate::overlays::handles(channel)
                    || crate::native::handles(channel)
                    || crate::routes::handles(channel)
                    || *channel == crate::app_info::CHANNEL;
                assert!(!shell, "{channel} of {} is answered by the shell first", group.name);
                assert!(core.has_method(channel), "{channel} of {} does not reach the core", group.name);
            }
            for channel in group.remote {
                let scope = crate::contract::endpoint(channel).and_then(|endpoint| endpoint.scope);
                assert!(scope.is_some(), "{channel} of `remote` is not a scoped channel");
            }
        }
        // The services are shared: the groups listen on the core's own hubs (the host group follows the account, as
        // Electron's `index.ts` does), so what an owner installs on the core's handle, every group sees.
        assert!(core.app_services().account_events().listener_count() > 0);
    }

    #[test]
    fn velm_has_its_renderer_methods_and_the_folders_of_the_shell() {
        let seen: Arc<Mutex<Vec<String>>> = Arc::default();
        let record = seen.clone();
        let core = Core::start(
            ServicesConfig::with_shared_folders(vec![]),
            renderer_events(move |channel, _| record.lock().unwrap().push(channel)),
        );
        // The renderer may call the eight renderer methods, never folders or process control.
        for method in codebot_velm_host::RENDERER_METHODS {
            assert!(core.has_method(method), "{method} must be callable from the renderer");
        }
        for method in codebot_velm_host::MAIN_METHODS {
            assert!(!core.has_method(method), "{method} must stay with the shell");
        }
        // The agents' board tools run in the core (its tool router); the renderer cannot call them.
        for method in ["velm:tools.list", "velm:tools.call"] {
            assert!(!core.has_method(method), "{method} must stay with the core");
        }
        // The shell's folders reach the host (the status shows the data folder; no token is in it).
        let data = tempfile::tempdir().unwrap();
        let update = crate::velm::configure(data.path().to_path_buf(), Some(data.path().join("resources")), true);
        core.configure_velm(update).unwrap();
        let handle = core.runtime.handle().clone();
        let status = handle.block_on(core.request("velm:status", json!(null))).unwrap();
        assert_eq!(status["dataDir"], json!(data.path().join("velm")));
        assert!(status.get("token").is_none());
        // A relative folder is refused, and nothing changes.
        let refused = core.configure_velm(crate::velm::configure(std::path::PathBuf::from("relative"), None, false));
        assert!(refused.unwrap_err().contains("absolute"));
        if std::env::var_os("CODEBOT_VELM").is_none() {
            // Off by default: nothing runs, so an exit is not held, and the stop before exit returns at once.
            assert_eq!(status["state"], "disabled");
            assert!(!core.velm_active());
            // No Velm, no saves of its files (`velm_save_file`).
            let refused = crate::velm_save::require_velm(&core.velm_snapshot()).unwrap_err();
            assert!(refused.starts_with("Velm is off."), "{refused}");
            let started = std::time::Instant::now();
            handle.block_on(core.stop_velm(true));
            assert!(started.elapsed() < Duration::from_secs(2), "{:?}", started.elapsed());
        }
        // The Velm events are app events: they reach the renderer handler.
        let handler = renderer_events({
            let record = seen.clone();
            move |channel, _| record.lock().unwrap().push(channel)
        });
        for channel in ["velm:changed", "velm:open-requested", "velm:flush-requested"] {
            handler(channel.to_owned(), json!({}));
        }
        let passed = seen.lock().unwrap().clone();
        for channel in ["velm:changed", "velm:open-requested", "velm:flush-requested"] {
            assert!(passed.iter().any(|c| c == channel), "{channel} did not pass: {passed:?}");
        }
        // No `core.shutdown()` here: it arms the exit watchdog of the process.
    }

    /// The `open` control frame of `browser-egress-v1` for stream 1 to 127.0.0.1:9 (the shell does not depend on the
    /// team crate; the text is fixed by the protocol).
    fn codebot_team_open_frame() -> String {
        json!({ "type": "open", "streamId": 1, "host": "127.0.0.1", "port": 9 }).to_string()
    }
}
