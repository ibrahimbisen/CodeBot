//! `runtime:*` (agent runtime rules, state owned here), `workflows:*` (schedule, node, webhook and project helpers),
//! `services:*`, `team:*` and `messaging:*`. Plain functions of JSON (plus the team service); nothing runs until a
//! caller names the method, and the TypeScript side only calls them when its own flag is on (`CODEBOT_RUST_RUNTIME`,
//! `CODEBOT_RUST_WORKFLOWS`, `CODEBOT_RUST_SERVICES`, `CODEBOT_RUST_TEAM`, `CODEBOT_RUST_MESSAGING`).
//!
//! Which of these the renderer may reach through the Tauri shell is decided by [`renderer_may_call`]: an explicit
//! allow-list of app IPC channels, never a prefix rule, because some app channels share a prefix with internal helpers
//! (`workflows:list` is an app channel, `workflows:cron.next` an internal helper; the same for `messaging:`).
use codebot_bridge::protocol::RpcError;
use codebot_bridge::server::{EventSink, Registry};
use codebot_runtime::service::RuntimeService;
use codebot_services::bw_host;
use serde_json::Value;
use std::sync::{Arc, Mutex, PoisonError};
use tokio::sync::{mpsc, oneshot};

/// Name prefixes of core methods that belong to the main process. No core method with one of these prefixes is in
/// [`RENDERER_METHODS`] (a test checks it). `os:` is whole (secrets, notifications, idle, launcher, resource);
/// `workspace:` starts processes and opens ports (local servers), so it is main-process only as well; `whatsapp:`
/// opens the device stores with their keys and sends messages.
pub const MAIN_ONLY_PREFIXES: &[&str] = &[
    "db:",
    "runtime:",
    "os:",
    "catalog:",
    "workflows:",
    "services:",
    "team:",
    "messaging:",
    "workspace:",
    "whatsapp:",
];

/// Core methods that are ALSO app IPC channels of the renderer (`packages/contracts/src/ipc-endpoints.ts`), with the
/// same request and result shape as the Electron handler. Only these pass the Tauri shell's `ipc_invoke` straight to
/// the core; every other core method is internal. The shell answers further app channels itself (its route table),
/// built on internal methods. `explorer:changed` is an event, not a method.
///
/// The `velm:` names are `codebot_velm_host::RENDERER_METHODS` (a test compares them); never the main-process ones
/// (`velm:configure`, `velm:start`, `velm:stop`: folders and process control).
pub const RENDERER_METHODS: &[&str] = &[
    "explorer:roots",
    "explorer:list",
    "explorer:stat",
    "explorer:read",
    "explorer:write",
    "explorer:create",
    "explorer:rename",
    "explorer:trash",
    "explorer:reveal",
    "explorer:watch",
    "explorer:unwatch",
    "explorer:git-status",
    "explorer:git-log",
    "explorer:git-commit-files",
    "explorer:git-diff",
    "explorer:checkpoints",
    "explorer:checkpoint-restore",
    "explorer:git-action-plan",
    "explorer:git-action-run",
    "velm:status",
    "velm:connect-info",
    "velm:restart",
    "velm:list-boards",
    "velm:open-board",
    "velm:new-board",
    "velm:take-pending-open",
    "velm:flush-done",
    // `crate::app_prefs::METHODS` (a test compares them).
    "app:get-setup-state",
    "app:report-renderer-timing",
    "app:get-busy-message-mode",
    "app:get-agent-defaults",
    "app:get-agent-memory-limit",
    "app:get-remote-session-reuse",
    "app:set-remote-session-reuse",
    "app:get-language-preference",
    "app:set-language-preference",
    "app:get-logo-color-preference",
    "app:set-logo-color-preference",
    "app:get-interface-size-preference",
    "app:set-interface-size-preference",
    "app:get-external-link-preference",
    "app:set-external-link-preference",
    "app:get-appearance-preference",
    "app:set-appearance-preference",
    // The agent data channels (`crate::agent_groups`) are in the channel groups `agentMemories`, `channelMemories`
    // and `sharedTables` (REV-BD, RP-013: their handlers route other servers).
];

/// Core events that are ALSO app IPC events of the renderer (`event<...>()("<channel>")` in
/// `packages/contracts/src/ipc-endpoints.ts`), with the same payload as the Electron event. The Tauri shell passes
/// only these to the renderer; every other core event is internal (`$/ready`, `os:launcher`, `messaging:conn`,
/// `whatsapp:host`, `whatsapp:conn`, `runtime:host.call`, `runtime:turns.changed`, `workflows:scheduler.*`,
/// `team:egress.*`): some carry chat text, tokens of the user's bots or the bytes of a member's connection. The
/// `velm:` events are those of `codebot_velm_host` (status, open request, flush request; never the token).
pub const RENDERER_EVENTS: &[&str] = &[
    "explorer:changed",
    "velm:changed",
    "velm:open-requested",
    "velm:flush-requested",
    // `crate::app_prefs::EVENTS`: the new value after a change.
    "app:language-preference",
    "app:logo-color-preference",
    "app:interface-size-preference",
    "app:appearance-preference",
    // `IPC_ENDPOINTS.agent.scopedEvent` (`ScopedAgentEvent`): the agent data channels (`crate::agent_groups`) send it
    // after a change, and so does the agent host of the Tauri app for its own events.
    "agent:event",
];

/// True when the Tauri shell may pass the core event `event` to the renderer: only the names of [`RENDERER_EVENTS`] and
/// the `events` of the channel groups (`crate::channels::GROUPS`).
pub fn renderer_may_receive(event: &str) -> bool {
    RENDERER_EVENTS.contains(&event) || crate::channels::renderer_may_receive(event)
}

/// `runtime:*`. The engines read their data ports from `db` (the app database of [`crate::db_endpoints::register_db`])
/// once the app sends `runtime:data.init`.
pub fn register_runtime(registry: &mut Registry, db: Arc<codebot_db::endpoints::MainDb>) {
    codebot_runtime::rpc::register_with_db(registry, Arc::new(RuntimeService::new()), db);
}

pub fn register_workflows(registry: &mut Registry) {
    for method in codebot_workflows::dispatch::METHODS {
        if touches_disk(method) {
            registry.register(method, |call| async move {
                tokio::task::spawn_blocking(move || codebot_workflows::dispatch::call(&call.method, &call.params))
                    .await
                    .map_err(|e| RpcError::internal(format!("The workflows task failed: {e}")))?
                    .map_err(|e| RpcError::new(e.code, e.message))
            });
        } else {
            registry.register(method, |call| async move {
                // Cron and webhook work is short and CPU only, so it runs inline.
                codebot_workflows::dispatch::call(&call.method, &call.params)
                    .map_err(|e| RpcError::new(e.code, e.message))
            });
        }
    }
}

/// The project rules check folders on disk (stat, realpath), so they run off the async workers.
fn touches_disk(method: &str) -> bool {
    method.starts_with("workflows:projectService.")
}

/// `services:*` (skill state, custom agents, Bitwarden CLI arguments, local model servers, connector stores). Pure
/// functions of JSON plus the files named in the params; used by the main process when `CODEBOT_RUST_SERVICES` is on.
pub fn register_services(registry: &mut Registry) {
    for method in codebot_services::dispatch::METHODS {
        registry.register(method, |call| async move {
            // These read and write small files, so they run off the async workers.
            tokio::task::spawn_blocking(move || codebot_services::dispatch::call(&call.method, &call.params))
                .await
                .map_err(|e| RpcError::internal(format!("The services task failed: {e}")))?
                .map_err(|e| RpcError::new(e.code, e.message))
        });
    }
}

/// `services:bw.host.*` (`codebot_services::bw_host::METHODS`): the Bitwarden host of `BitwardenConnectorService`
/// (session, CLI runs, idle timer, record file), used when `CODEBOT_RUST_SERVICES` is on. The hosts send events at any
/// time, also from threads of their own (the API key connect, the idle timer): `services:bw.changed`, `services:bw.log`
/// and `services:bw.keyFileMade` (`bw_host::EVENT_PREFIX`). They go to the event sink of the newest call (the sidecar
/// has one client) and are main-process only (not in [`RENDERER_EVENTS`]).
///
/// One call can block for minutes (each CLI run up to 30 s, an unlock is several runs, a first unlock can download the
/// CLI), and a `disconnect` must run while another call blocks (it stops that call's CLI run), so each call runs on a
/// blocking thread of its own. The events that a call sends reach the client before its reply.
pub fn register_bitwarden(registry: &mut Registry) {
    let sink: Arc<Mutex<Option<EventSink>>> = Arc::default();
    let (queue, mut items) = mpsc::unbounded_channel::<BwItem>();
    let forward = Arc::clone(&sink);
    // Lives as long as the runtime: the hosts and the handlers keep senders of the queue.
    tokio::spawn(async move {
        while let Some(item) = items.recv().await {
            match item {
                BwItem::Event(name, payload) => {
                    let target = forward.lock().unwrap_or_else(PoisonError::into_inner).clone();
                    if let Some(target) = target {
                        target.emit(name, payload).await;
                    }
                }
                BwItem::Flush(done) => {
                    let _ = done.send(());
                }
            }
        }
    });
    // Called from any thread, often while the host holds a lock: it only puts the event in the queue.
    let events = queue.clone();
    let emitter: bw_host::Emitter = Arc::new(move |name: &str, payload: Value| {
        let _ = events.send(BwItem::Event(name.to_owned(), payload));
    });
    for method in bw_host::METHODS {
        let (sink, queue, emitter) = (Arc::clone(&sink), queue.clone(), Arc::clone(&emitter));
        registry.register(method, move |call| {
            let (sink, queue, emitter) = (Arc::clone(&sink), queue.clone(), Arc::clone(&emitter));
            async move {
                *sink.lock().unwrap_or_else(PoisonError::into_inner) = Some(call.events.clone());
                let (method, params) = (call.method, call.params);
                let outcome = tokio::task::spawn_blocking(move || bw_host::call(&method, &params, &emitter)).await;
                // Every event of this call is in the queue before this mark, so it reaches the client first.
                let (done, forwarded) = oneshot::channel();
                if queue.send(BwItem::Flush(done)).is_ok() {
                    let _ = forwarded.await;
                }
                outcome
                    .map_err(|e| RpcError::internal(format!("The Bitwarden task failed: {e}")))?
                    .map_err(|e| RpcError::new(e.code, e.message))
            }
        });
    }
}

/// An item of the Bitwarden event queue: an event, or a mark that answers when every item before it is sent.
enum BwItem {
    Event(String, Value),
    Flush(oneshot::Sender<()>),
}

/// `team:*` (protocol codec, capability registry, auth helpers). Pure functions of JSON; the TypeScript side calls
/// them only when `CODEBOT_RUST_TEAM` is on (through the shared core connection). The names come from the team
/// crate's own `dispatch::METHODS`, which its router-match test keeps in step with `dispatch::call`.
pub fn register_team(registry: &mut Registry) {
    for method in codebot_team::dispatch::METHODS {
        registry.register(method, |call| async move {
            codebot_team::dispatch::call(&call.method, &call.params)
                .map_err(|e| RpcError::new(i64::from(e.code), e.message))
        });
    }
    register_team_service(registry, Arc::new(codebot_team::service::TeamService::new()));
}

/// The stateful team methods (`team:host.*`, `team:store.*`): one `TeamService` per registry holds the open team file.
/// `team:host.open` replaces `TeamStore.initialize()` of the TypeScript server when `CODEBOT_RUST_TEAM` is on. A call
/// can run scrypt (about 100 ms) and writes the team file, so it runs off the async workers.
pub fn register_team_service(registry: &mut Registry, service: Arc<codebot_team::service::TeamService>) {
    for method in codebot_team::service::METHODS {
        let service = Arc::clone(&service);
        registry.register(method, move |call| {
            let service = Arc::clone(&service);
            async move {
                tokio::task::spawn_blocking(move || service.call(&call.method, &call.params))
                    .await
                    .map_err(|e| RpcError::internal(format!("The team task failed: {e}")))?
                    .map_err(|e| RpcError::new(i64::from(e.code), e.message))
            }
        });
    }
}

/// The request channels of `packages/contracts/src/ipc-endpoints.ts` (`request`, `scopedRequest`, `scopedQuery` and
/// `untypedRequest` endpoints; events are left out). A plain text reader for tests and checks: it looks for
/// `()("<channel>")` and `untypedRequest("<channel>")`, where the call may break over lines.
pub fn contract_request_channels(contract: &str) -> std::collections::BTreeSet<String> {
    fn quoted_after(text: &str) -> Option<&str> {
        let rest = text.trim_start().strip_prefix('"')?;
        rest.find('"').map(|end| &rest[..end])
    }
    let mut channels = std::collections::BTreeSet::new();
    for (at, marker) in contract.match_indices("()(") {
        let Some(channel) = quoted_after(&contract[at + marker.len()..]) else { continue };
        // The endpoint's own text starts after the previous entry (`,` or `{` at a line end).
        let start = contract[..at].rfind(",\n").max(contract[..at].rfind("{\n")).unwrap_or(0);
        if !contract[start..at].contains("event<") {
            channels.insert(channel.to_owned());
        }
    }
    for (at, marker) in contract.match_indices("untypedRequest(") {
        if let Some(channel) = quoted_after(&contract[at + marker.len()..]) {
            channels.insert(channel.to_owned());
        }
    }
    channels
}

/// The event channels of `packages/contracts/src/ipc-endpoints.ts` (`event<Payload>()("<channel>")`), with the same
/// text reader as [`contract_request_channels`].
pub fn contract_event_channels(contract: &str) -> std::collections::BTreeSet<String> {
    let mut channels = std::collections::BTreeSet::new();
    for (at, marker) in contract.match_indices("()(") {
        let rest = contract[at + marker.len()..].trim_start();
        let Some(channel) = rest.strip_prefix('"').and_then(|rest| rest.find('"').map(|end| &rest[..end])) else {
            continue;
        };
        let start = contract[..at].rfind(",\n").max(contract[..at].rfind("{\n")).unwrap_or(0);
        if contract[start..at].contains("event<") {
            channels.insert(channel.to_owned());
        }
    }
    channels
}

/// The file [`contract_request_channels`] reads, from a crate of this workspace (tests).
pub fn contract_file() -> std::path::PathBuf {
    std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../packages/contracts/src/ipc-endpoints.ts")
}

/// True when the Tauri shell may pass `method` from the renderer straight to the core: only the names of
/// [`RENDERER_METHODS`] and the `requests` of the channel groups (`crate::channels::GROUPS`). Both lists hold contract
/// channels only (tests here and in `channels::tests`), never an internal method (`db:`, `runtime:`, ...).
pub fn renderer_may_call(method: &str) -> bool {
    RENDERER_METHODS.contains(&method) || crate::channels::renderer_may_call(method)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn main_only_names_are_hidden_from_the_renderer() {
        assert!(!renderer_may_call("db:init"));
        assert!(!renderer_may_call("runtime:planContinuation.init"));
        assert!(!renderer_may_call("os:secrets.keyring.get"));
        assert!(!renderer_may_call("debug.echo"));
        assert!(renderer_may_call("explorer:roots"));
        assert!(!renderer_may_call("os:notify.show"));
        assert!(!renderer_may_call("os:idle.seconds"));
        assert!(!renderer_may_call("os:launcher.request"));
        for internal in [
            "catalog:skills.slugify",
            "workflows:cron.next",
            "services:agents.parseSave",
            "team:support.decode",
            "messaging:text.chunks",
            "workspace:local-server.start",
            "workspace:port.open",
            "workspace:file-map.build",
        ] {
            assert!(!renderer_may_call(internal), "{internal}");
        }
    }

    #[test]
    fn renderer_methods_are_app_channels_and_never_internal() {
        let contract = std::fs::read_to_string(contract_file()).expect("read ipc-endpoints.ts");
        let channels = contract_request_channels(&contract);
        // The reader finds the whole contract: the explorer group, a call that breaks over lines, an untyped request,
        // and no event.
        assert!(channels.len() > 900, "only {} channels found", channels.len());
        for name in ["explorer:git-commit-files", "browser:send-live-view-input", "notifications:test"] {
            assert!(channels.contains(name), "{name}");
        }
        for event in ["explorer:changed", "notifications:opened-event", "update:event"] {
            assert!(!channels.contains(event), "{event} is an event");
        }
        for method in RENDERER_METHODS {
            assert!(channels.contains(*method), "{method} is not an app request channel");
            assert!(!MAIN_ONLY_PREFIXES.iter().any(|p| method.starts_with(p)), "{method} has a main-only prefix");
            assert!(renderer_may_call(method));
        }
    }

    #[test]
    fn the_app_preference_channels_are_renderer_channels() {
        let allowed: Vec<&str> = RENDERER_METHODS.iter().copied().filter(|m| m.starts_with("app:")).collect();
        assert_eq!(allowed, crate::app_prefs::METHODS);
        for event in crate::app_prefs::EVENTS {
            assert!(renderer_may_receive(event), "{event}");
        }
    }

    #[test]
    fn the_agent_data_channels_are_renderer_channels() {
        for method in crate::agent_groups::METHODS {
            assert!(renderer_may_call(method), "{method}");
            assert!(crate::channels::routes_remote(method), "{method} routes other servers");
        }
        for event in crate::agent_groups::EVENTS {
            assert!(renderer_may_receive(event), "{event}");
        }
    }

    #[test]
    fn velm_renderer_names_match_the_velm_host() {
        // Exactly the host's renderer methods are allowed, and none of its main-process methods.
        let allowed: Vec<&str> = RENDERER_METHODS.iter().copied().filter(|m| m.starts_with("velm:")).collect();
        assert_eq!(allowed, codebot_velm_host::RENDERER_METHODS);
        for method in codebot_velm_host::MAIN_METHODS {
            assert!(!renderer_may_call(method), "{method} is for the main process only");
        }
        assert_eq!(
            codebot_velm_host::METHODS.len(),
            codebot_velm_host::RENDERER_METHODS.len() + codebot_velm_host::MAIN_METHODS.len()
        );
        for event in [
            codebot_velm_host::EVENT_CHANGED,
            codebot_velm_host::EVENT_OPEN_REQUESTED,
            codebot_velm_host::EVENT_FLUSH_REQUESTED,
        ] {
            assert!(renderer_may_receive(event), "{event}");
        }
    }

    #[test]
    fn renderer_events_are_app_events_and_internal_events_stay_inside() {
        let contract = std::fs::read_to_string(contract_file()).expect("read ipc-endpoints.ts");
        let events = contract_event_channels(&contract);
        assert!(events.len() > 50, "only {} events found", events.len());
        for name in ["explorer:changed", "notifications:opened-event", "update:event"] {
            assert!(events.contains(name), "{name}");
        }
        assert!(!events.contains("explorer:roots"), "a request is not an event");
        for event in RENDERER_EVENTS {
            assert!(events.contains(*event), "{event} is not an app event");
            assert!(renderer_may_receive(event));
        }
        for internal in [
            "$/ready",
            "os:launcher",
            "messaging:conn",
            "runtime:host.call",
            "runtime:turns.changed",
            "workflows:scheduler.enqueue",
            "team:egress.frame",
            "team:egress.closed",
            "services:bw.changed",
            "services:bw.log",
            "services:bw.keyFileMade",
        ] {
            assert!(!renderer_may_receive(internal), "{internal}");
        }
    }
}
