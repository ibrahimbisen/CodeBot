//! `servers` (`IPC_ENDPOINTS.servers`), owner SRV1. Electron: `src/main/ipc/team-handlers.ts` over
//! `src/main/remote-server-manager.ts`; the Rust manager is `codebot_servers` (`crates/servers`).
//!
//! `register` makes the one manager of the app ([`app_servers`], shared with `remoteDesktop` and `hostBorrow`):
//! it reads the server list (the channels wait for it, as Electron builds the manager before its windows), installs
//! the manager in the shared services (`context.services.install_servers`), sends its events as Electron's forwarders
//! do (`servers:event` with the local host's summary, `servers:presence`, `servers:direct-message`,
//! `servers:direct-typing`), starts the event sockets and stops at the shutdown (`TEARDOWN_ORDER.remoteServers`, 60).
//! `servers:take-pending-invite` and `servers:invite` are the deep links of the shell (SHELL-FEAT).
//!
//! The other events of the manager's hub (`AppServices::server_events`) are for their groups: `agent`
//! (`[serverId, event]` or `[serverId, event, true]`, `forwardAgentEvent`), `projectEvent`, `directoryInvalidated`,
//! `receivedRuntimeSnapshot`, `machineAlert` and `liveVoice`.
//!
//! How to add a channel: `crates/tauri-shell/tools/tauri-ipc.md`, "How to add a channel".
use super::{Context, Group, MAC_SECURE_STORAGE_UNAVAILABLE};
use codebot_app_services::{APP_FOCUS, CHAT_WINDOWS};
use codebot_bridge::server::{Call, Registry};
use codebot_servers::browser::JoinedBrowser;
use codebot_servers::levels::AgentNotificationLevelStore;
use codebot_servers::manager::{ManagerConfig, RemoteServerManager};
use codebot_servers::ports::{AppTokenCipher, Fut, LocalChatSources, LocalChats};
use codebot_servers::{LOCAL_SERVER_ID, REMOTE_SERVERS_FILE, invite, rpc};
use serde_json::Value;
use std::collections::HashSet;
use std::sync::Arc;
use tokio::sync::{mpsc, watch};

pub use codebot_servers::browser::{DroppedFiles, VIEW, VIEW_CLIPBOARD, ViewFrame, ViewWindows};
pub use codebot_servers::error::Failure;
pub use codebot_servers::sign_in;

pub const GROUP: Group = Group {
    name: "servers",
    requests: &[
        "servers:list",
        "servers:list-problem",
        "servers:select",
        "servers:reorder",
        "servers:set-muted",
        "servers:set-hidden",
        "servers:set-usage-handoff",
        "servers:set-notification-level",
        "servers:join",
        "servers:preview-invite",
        "servers:login",
        "servers:retry-connection",
        "servers:remove",
        "servers:get-presence",
        "servers:get-presence-for",
        "servers:refresh-identity",
        "servers:list-members",
        "servers:list-people",
        "servers:update-member",
        "servers:remove-member",
        "servers:list-invites",
        "servers:revoke-invite",
        "servers:create-invite",
        "servers:get-owner-transfer",
        "servers:start-owner-transfer",
        "servers:cancel-owner-transfer",
        "servers:set-typing",
        "servers:list-direct-threads",
        "servers:read-direct-conversation",
        "servers:read-direct-conversation-page",
        "servers:send-direct-message",
        "servers:mark-direct-read",
        "servers:set-direct-typing",
    ],
    remote: &[
        "servers:update-member",
        "servers:remove-member",
        "servers:revoke-invite",
        "servers:create-invite",
        "servers:get-owner-transfer",
        "servers:start-owner-transfer",
        "servers:cancel-owner-transfer",
    ],
    events: &["servers:event", "servers:presence", "servers:direct-message", "servers:direct-typing"],
    register,
};

/// `TEARDOWN_ORDER.remoteServers` of `src/main/application-services.ts`.
const TEARDOWN_ORDER: f64 = 60.0;

/// The one remote server manager of the app (`context.shared`), for `servers`, `remoteDesktop` and `hostBorrow`, and
/// whether its server list was read (`initialize`).
pub(super) struct AppServers {
    pub(super) manager: RemoteServerManager,
    ready: watch::Receiver<bool>,
}

impl AppServers {
    /// The manager after `initialize` (a failed read leaves the list empty, as Electron's start fails then).
    pub(super) async fn ready(&self) -> RemoteServerManager {
        let mut ready = self.ready.clone();
        let _ = ready.wait_for(|ready| *ready).await;
        self.manager.clone()
    }
}

/// The agents' browser of the joined server that is open, for the shell, which answers the browser channels.
pub struct OpenServerBrowser {
    servers: Arc<AppServers>,
    browser: Arc<JoinedBrowser>,
}

impl OpenServerBrowser {
    pub fn new(context: &Context, windows: Arc<dyn ViewWindows>) -> Self {
        let servers = app_servers(context);
        let browser = JoinedBrowser::new(servers.manager.clone(), windows);
        Self { servers, browser }
    }

    /// The open server, or `None` when it is this computer (`routeToServer(remoteServers.activeServerId, ...)`).
    pub async fn server(&self) -> Option<String> {
        self.servers.ready().await;
        self.server_now()
    }

    /// [`Self::server`] without a wait for the server list.
    pub fn server_now(&self) -> Option<String> {
        Some(self.servers.manager.active_server_id()).filter(|server| server != LOCAL_SERVER_ID)
    }

    pub fn browser(&self) -> &Arc<JoinedBrowser> {
        &self.browser
    }
}

/// The app's agent notification levels (`agentNotificationLevels`, `codebot-agent-notification-levels-v2.json`): one
/// store for the manager and the `agent:notification-levels:*` channels.
pub(super) struct AppNotificationLevels(pub(super) Arc<AgentNotificationLevelStore>);

/// The app's agent notification level store, read once.
pub(super) fn notification_levels(context: &Context) -> Arc<AgentNotificationLevelStore> {
    let shared = context.shared(|context| {
        let store = AgentNotificationLevelStore::in_folder(&context.user_data);
        if let Err(failure) = store.load() {
            tracing::warn!(error = %failure, "the agent notification levels could not be read");
        }
        AppNotificationLevels(store)
    });
    Arc::clone(&shared.0)
}

/// What one `servers:event` needs: the manager's list (`changed`), or the host's new status (`forwardHostStatus`).
enum Change {
    Servers(Vec<Value>),
    Host(Value),
}

struct AppLocalChats(Context);

impl LocalChats for AppLocalChats {
    fn read(&self) -> Fut<'_, Option<LocalChatSources>> {
        Box::pin(async move {
            let host = super::agent::host(&self.0);
            let chats = codebot_agent_host::reads::own_chats(&host).await.ok()?;
            let hidden = self.0.services.agents().list_hidden_agents().await.unwrap_or(Value::Null);
            let field = |name: &str| chats.get(name).cloned().unwrap_or(Value::Null);
            Some(LocalChatSources {
                agents: field("agents"),
                reads: field("reads"),
                channels: field("channels"),
                snapshot: field("snapshot"),
                hidden,
            })
        })
    }
}

/// The manager of the app, made at the first call (see the module doc).
pub(super) fn app_servers(context: &Context) -> Arc<AppServers> {
    context.shared(|context| {
        let cipher = Arc::new(AppTokenCipher::new(context.cipher(MAC_SECURE_STORAGE_UNAVAILABLE)));
        let mut config =
            ManagerConfig::new(context.user_data.join(REMOTE_SERVERS_FILE), cipher, context.services.clone());
        config.user_data = Some(context.user_data.clone());
        config.app_version = context.app_version.clone();
        config.local_levels = Some(notification_levels(context));
        config.keep_sessions_between_runs = context.preferences.keeps_sessions_between_runs();
        config.local_chats = Arc::new(AppLocalChats(context.clone()));
        config.invites = invite::InviteOptions {
            allow_local_development_api_url: !context.packaged && development_remote_role(),
            self_hosted_api_origin: invite::self_hosted_api_origin(Some(&account_service_url(context))),
        };
        let manager = RemoteServerManager::new(config);
        let reuse = manager.clone();
        context.preferences.on_session_reuse(move |keep| {
            let manager = reuse.clone();
            if let Ok(runtime) = tokio::runtime::Handle::try_current() {
                runtime.spawn(async move { manager.set_session_reuse(keep).await });
            }
        });
        context.services.install_servers(Arc::new(manager.clone()));
        forward_events(context, &manager);
        let (done, ready) = watch::channel(false);
        let starting = manager.clone();
        match tokio::runtime::Handle::try_current() {
            Ok(runtime) => {
                runtime.spawn(async move {
                    let read = starting.initialize().await;
                    let _ = done.send(true);
                    if let Err(failure) = read {
                        tracing::warn!(error = %failure, "the server list could not be read");
                        return;
                    }
                    // Electron starts the sockets after the main window's renderer loaded; the core has no such hook.
                    starting.start_event_connections().await;
                });
            }
            Err(_) => {
                let _ = done.send(true);
            }
        }
        let stopping = manager.clone();
        context.on_shutdown(TEARDOWN_ORDER, "remote servers", move || async move { stopping.stop().await });
        AppServers { manager, ready }
    })
}

/// `CODEBOT_DEV_REMOTE_ROLE` is `host` or `client` (`developmentRemoteRole !== null`).
fn development_remote_role() -> bool {
    matches!(std::env::var("CODEBOT_DEV_REMOTE_ROLE").as_deref(), Ok("host" | "client"))
}

/// `centralAuthApiUrl()`: the configured account service, else the placeholder.
fn account_service_url(context: &Context) -> String {
    let environment = std::env::var("CODEBOT_AUTH_API_URL").ok();
    codebot_account::settings::SettingsStore::in_folder(&context.user_data, environment.as_deref())
        .url()
        .ok()
        .flatten()
        .unwrap_or_else(|| codebot_account::central_auth::UNCONFIGURED_API_URL.to_owned())
}

/// The forwarders of `renderer-forwarders.ts` for the manager and the local host, and the window hooks of Electron's
/// `index.ts` that the shell gives (`mainWindowFocus` for `setAppFocused`).
fn forward_events(context: &Context, manager: &RemoteServerManager) {
    // `servers:event` keeps the order of the changes; the host's status is in its event, the list is read at the send.
    let (changes, mut queue) = mpsc::unbounded_channel::<Change>();
    let sender = context.clone();
    let reader = manager.clone();
    if let Ok(runtime) = tokio::runtime::Handle::try_current() {
        runtime.spawn(async move {
            while let Some(change) = queue.recv().await {
                let servers = match change {
                    Change::Servers(servers) => rpc::with_local_host_summary(servers, &rpc::host_status(&reader).await),
                    Change::Host(status) => rpc::with_local_host_summary(reader.list(), &status),
                };
                sender.emit(rpc::EVENT, Value::Array(servers));
            }
        });
    }
    let server_changes = changes.clone();
    let windows = context.clone();
    manager
        .hub()
        .subscribe(move |name, args| {
            let server_id = args.get(0).and_then(Value::as_str).unwrap_or_default();
            let value = args.get(1).cloned().unwrap_or(Value::Null);
            match name {
                "changed" => {
                    let servers = args.get(0).and_then(Value::as_array).cloned().unwrap_or_default();
                    let _ = server_changes.send(Change::Servers(servers));
                }
                "presence" => windows.emit(rpc::PRESENCE_EVENT, rpc::presence_payload(server_id, value)),
                "directMessage" => {
                    windows.emit_to_main_window(rpc::DIRECT_MESSAGE_EVENT, rpc::direct_payload(server_id, value));
                }
                "directTyping" => {
                    windows.emit_to_main_window(rpc::DIRECT_TYPING_EVENT, rpc::direct_payload(server_id, value));
                }
                "agent" if server_id != codebot_servers::LOCAL_SERVER_ID && !server_id.is_empty() => {
                    let mut scoped = serde_json::json!({ "serverId": server_id, "event": value });
                    if args.get(2).and_then(Value::as_bool) == Some(true) {
                        scoped["bufferedLive"] = Value::Bool(true);
                    }
                    windows.emit(crate::agent_groups::AGENT_EVENT, scoped);
                }
                _ => {}
            }
        })
        .keep();
    let local = manager.clone();
    context
        .services
        .agent_events()
        .subscribe(move |name, args| {
            if name == "event"
                && let Some(event) = args.get(0)
            {
                local.local_attention_event(event);
            }
        })
        .keep();
    let windows = context.clone();
    context
        .services
        .host_events()
        .subscribe(move |name, args| {
            let value = args.get(0).cloned().unwrap_or(Value::Null);
            let local = codebot_servers::LOCAL_SERVER_ID;
            match name {
                "changed" => {
                    let _ = changes.send(Change::Host(value));
                }
                "presence" => windows.emit(rpc::PRESENCE_EVENT, rpc::presence_payload(local, value)),
                "directMessage" => {
                    windows.emit_to_main_window(rpc::DIRECT_MESSAGE_EVENT, rpc::direct_payload(local, value));
                }
                "directTyping" => {
                    windows.emit_to_main_window(rpc::DIRECT_TYPING_EVENT, rpc::direct_payload(local, value));
                }
                _ => {}
            }
        })
        .keep();
    let (focus, mut focused) = watch::channel(true);
    let follower = manager.clone();
    if let Ok(runtime) = tokio::runtime::Handle::try_current() {
        runtime.spawn(async move {
            while focused.changed().await.is_ok() {
                let now = *focused.borrow_and_update();
                follower.set_app_focused(now).await;
            }
        });
    }
    let chat_windows = manager.clone();
    context
        .services
        .shell_events()
        .subscribe(move |name, args| match name {
            APP_FOCUS => {
                focus.send_replace(args.get(0).and_then(Value::as_bool).unwrap_or(false));
            }
            CHAT_WINDOWS => chat_windows.set_chat_window_servers(servers_of_chat_windows(args)),
            _ => {}
        })
        .keep();
}

/// `new Set(targets.map((target) => target.serverId))` of the `chatWindows` event.
fn servers_of_chat_windows(args: &Value) -> HashSet<String> {
    let targets = args.get(0).and_then(Value::as_array);
    targets.into_iter().flatten().filter_map(|target| target.get("serverId")?.as_str().map(str::to_string)).collect()
}

fn register(registry: &mut Registry, context: &Context) {
    let servers = app_servers(context);
    for channel in GROUP.requests {
        let servers = Arc::clone(&servers);
        registry.register(channel, move |call: Call| {
            let servers = Arc::clone(&servers);
            async move {
                let manager = servers.ready().await;
                rpc::handle(&manager, &call.method, &call.params).await
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_group_lists_are_the_crate_lists() {
        assert_eq!(GROUP.requests, rpc::REQUESTS);
        assert_eq!(GROUP.remote, rpc::REMOTE);
    }

    /// The window events come on the main thread of the app, which has no async runtime.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn the_focus_of_the_window_reaches_the_servers_from_a_thread_without_a_runtime() {
        crate::channels::use_test_keys(None);
        let data = tempfile::tempdir().unwrap();
        let config = crate::ServicesConfig::with_shared_folders(vec![]).with_user_data(data.path().to_path_buf());
        let context = crate::Services::register_with(config).context.expect("the context of the groups");
        let manager = app_servers(&context).manager.clone();
        let events = Arc::clone(context.services.shell_events());
        for turn in 0..20 {
            let focused = turn % 2 == 1;
            let window = Arc::clone(&events);
            let publish = move || {
                window.publish(APP_FOCUS, &serde_json::json!([!focused]));
                window.publish(APP_FOCUS, &serde_json::json!([focused]));
            };
            std::thread::spawn(publish).join().unwrap();
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            assert_eq!(manager.app_focused(), focused, "turn {turn}");
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_server_with_an_open_chat_window_sends_its_conversations() {
        crate::channels::use_test_keys(None);
        let data = tempfile::tempdir().unwrap();
        let config = crate::ServicesConfig::with_shared_folders(vec![]).with_user_data(data.path().to_path_buf());
        let context = crate::Services::register_with(config).context.expect("the context of the groups");
        let manager = app_servers(&context).manager.clone();
        let window = |server_id: &str| serde_json::json!({ "serverId": server_id, "agentId": "a1" });
        assert!(!manager.wants_conversations("studio"));
        context.services.shell_events().publish(CHAT_WINDOWS, &serde_json::json!([[window("studio"), window("office")]]));
        assert!(manager.wants_conversations("studio") && manager.wants_conversations("office"));
        context.services.shell_events().publish(CHAT_WINDOWS, &serde_json::json!([[window("office")]]));
        assert!(!manager.wants_conversations("studio") && manager.wants_conversations("office"));
    }

    /// The renderer waits for `servers:list` before it leaves "Connecting…" (`servers-context.tsx`), and reads the
    /// local presence and direct threads at the start: each answers through the registered core, with the local entry
    /// first and the presence of a host that has no team (Electron: `{ serverId: null, members: [], updatedAt }`).
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn list_and_presence_answer_through_the_core() {
        use codebot_bridge::server::{ServerConfig, serve};
        use serde_json::json;
        use std::time::Duration;
        use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

        crate::channels::use_test_keys(None);
        let data = tempfile::tempdir().unwrap();
        let config = crate::ServicesConfig::with_shared_folders(vec![]).with_user_data(data.path().to_path_buf());
        let services = crate::Services::register_with(config);
        let background = services.background.clone();
        let (client, server_side) = tokio::io::duplex(1 << 16);
        let (read, write) = tokio::io::split(server_side);
        let cancel = tokio_util::sync::CancellationToken::new();
        tokio::spawn(serve(BufReader::new(read), write, services.registry, ServerConfig::default(), cancel));
        let (client_read, mut client_write) = tokio::io::split(client);
        let mut lines = BufReader::new(client_read).lines();
        let mut answers = Vec::new();
        let calls = [
            (1, "servers:list", json!([])),
            (2, "servers:get-presence", json!([])),
            (3, "servers:get-presence", json!([])),
            (4, "servers:list-direct-threads", json!([])),
            (5, "servers:list", json!([])),
        ];
        for (id, method, params) in calls {
            let request = json!({ "id": id, "method": method, "params": params });
            client_write.write_all(format!("{request}\n").as_bytes()).await.unwrap();
            let answer = loop {
                let line = tokio::time::timeout(Duration::from_secs(10), lines.next_line())
                    .await
                    .unwrap_or_else(|_| panic!("{method} answers within 10 s"))
                    .unwrap()
                    .unwrap();
                let message: Value = serde_json::from_str(&line).unwrap();
                if message["id"] == id {
                    break message;
                }
            };
            answers.push(answer);
        }
        tokio::time::timeout(Duration::from_secs(10), background.shutdown()).await.expect("the background stops");
        for index in [0, 4] {
            let list = answers[index]["result"].as_array().unwrap_or_else(|| panic!("{}", answers[index]));
            assert_eq!(list.len(), 1, "{}", answers[index]);
            assert_eq!(list[0]["id"], json!("local"), "{}", answers[index]);
            assert_eq!(list[0]["kind"], json!("local"), "{}", answers[index]);
            assert_eq!(list[0]["active"], json!(true), "{}", answers[index]);
        }
        for index in [1, 2] {
            let presence = &answers[index]["result"];
            assert_eq!(presence["serverId"], Value::Null, "{}", answers[index]);
            assert_eq!(presence["members"], json!([]), "{}", answers[index]);
            assert!(presence["updatedAt"].is_string(), "{}", answers[index]);
        }
        // The direct threads are the host's (SRV2): any answer, not a hang.
        assert!(answers[3].get("result").is_some() || answers[3].get("error").is_some(), "{}", answers[3]);
    }
}
