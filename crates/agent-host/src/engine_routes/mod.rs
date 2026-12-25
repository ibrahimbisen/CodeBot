//! The engine routes of the drain scheduler, boot recovery and the thread lifecycle: the `drain`, `boot` and `threads`
//! scopes of the engines' port calls, and the host's API over `runtime:drain.*`, `runtime:boot.*` and
//! `runtime:threads.*` (the calls that `AgentService` makes to `#drain`, `#boot` and `#threads`).
//!
//! How the ports are answered (the rule of `69bec9a41:docs/rust-migration/status/agent-host.md`): the owner of each TypeScript
//! object writes `register_ports(host, scope)`; [`install`] calls them for the three scopes, then registers the
//! answers of these routes (the hooks of the constructors in `agent-service.ts` that are AgentService code, `crypto`,
//! `i18n`, `userErrors`, the `fs.*` of the thread lifecycle, the `store.database.*` reads). A port with no owner yet
//! stays unanswered: the engine fails with "The app has no port X.", and the gap is listed in `agent-host.md`.
//!
//! The host rule: all state changes on the agent thread ([`crate::agent_thread`]). The drain requests go through one
//! queue ([`drain::DrainRoute`]); the synchronous reads of the TypeScript `DrainScheduler` and `BootRecovery` read the
//! engine state at once ([`codebot_runtime::host_ports::engines::Engines::drain_read`]).
//!
//! Owner: AGENT-ENGINES.
pub mod backfill;
pub mod boot;
pub mod drain;
pub mod fs;
pub mod gates;
pub mod history_import;
pub mod history_messages;
pub mod limits;
pub mod thread_calls;
pub mod thread_ports;
pub mod user_errors;
pub mod workspace;

use crate::error::{AgentError, AgentResult};
use crate::host::AgentHost;
use crate::ports::{PortRequest, PortResult};
use codebot_runtime::host_ports::HostCall;
use codebot_runtime::turn_lifecycle::{PortError, PortResult as EnginePortResult, TurnPorts};
use serde_json::{Map, Value, json};
use std::sync::{Arc, Mutex, PoisonError, Weak};

/// The port scopes of these routes.
pub const SCOPES: [&str; 3] = ["drain", "boot", "threads"];

/// The state of the routes (one per host, [`AgentHost::engine_routes`]).
#[derive(Default)]
pub struct EngineRoutes {
    drain: drain::DrainRoute,
    limits: limits::Limits,
    /// `foundFolders` of `workspace-sandbox.ts`.
    folders: workspace::Folders,
    /// The app values behind the thread lifecycle's options.
    options: thread_ports::OptionSources,
    /// The provider history backfill and the compactions (`#historyCompacted`, `#threadEventsCompacted`).
    history: backfill::HistoryState,
    /// The engines got their construction values (`runtime:threads.init`, `runtime:drain.init`).
    started: tokio::sync::OnceCell<()>,
    /// The thread lifecycle values that the app gives (`serverHost`, `agentCursorDrawn`, `computerUseOnWayland`,
    /// `computerUseForegroundInput`; the `AgentService` options of `application-services.ts`). None given: false, as
    /// in a TypeScript app without them.
    thread_options: Mutex<Map<String, Value>>,
}

impl EngineRoutes {
    /// The drain route (`#drain`).
    pub fn drain(&self) -> &drain::DrainRoute {
        &self.drain
    }

    /// The state of the provider history backfill.
    pub fn history(&self) -> &backfill::HistoryState {
        &self.history
    }

    /// The state of the usage-limit and runtime follow-ups.
    pub fn limits(&self) -> &limits::Limits {
        &self.limits
    }

    /// The folders that `checkAgentFolders` found.
    pub fn folders(&self) -> &workspace::Folders {
        &self.folders
    }

    /// The sources of the thread lifecycle's options ([`thread_ports::set_option_source`]).
    pub fn options(&self) -> &thread_ports::OptionSources {
        &self.options
    }

    /// Sets the thread lifecycle values of the app (before the first engine request; later values are not used).
    pub fn set_thread_options(&self, options: Map<String, Value>) {
        *self.thread_options.lock().unwrap_or_else(PoisonError::into_inner) = options;
    }
}

/// Registers the answers of the `drain`, `boot` and `threads` scopes and the `turns` ports of these routes, and starts
/// the drain queue. Called by [`crate::install_parts`] before the turn engine starts.
pub fn install(host: &Arc<AgentHost>) {
    // The owners' answers (each ignores the names its object does not have in a scope).
    for scope in SCOPES {
        crate::conversation::ports::register_ports(host, scope);
        crate::lifecycle::register_ports(host, scope);
        crate::threads::register_ports(host, scope);
        crate::ports::database::register_ports(host, scope);
        crate::compaction::register_ports(host, scope);
        crate::mailbox::ports::register_ports(host, scope);
    }
    for scope in SCOPES {
        crate::providers::register_ports(host, scope);
    }
    for scope in ["drain", "boot"] {
        crate::mailbox::sync::register_ports(host, scope);
    }
    crate::usage_limits::register_ports(host, "drain");
    // The answers of these routes.
    fs::register_ports(host, "threads");
    // RT-WIRE3's `client.*` answers: the thread lifecycle names the client in the first argument.
    crate::client_ports::register_ports(host, "threads");
    workspace::register_ports(host);
    thread_ports::register_ports(host);
    thread_calls::install(host);
    user_errors::register_ports(host, "drain");
    boot::register_hooks(host);
    limits::install(host);
    drain::install(host);
    gates::register_ports(host);
    // REV-BD: the routine runs' answers (they replace the stand-ins above).
    crate::routines::register_ports(host);
}

/// `process.platform`.
pub(crate) fn platform() -> &'static str {
    match std::env::consts::OS {
        "macos" => "darwin",
        "windows" => "win32",
        other => other,
    }
}

/// The construction values of the thread lifecycle (`ThreadLifecycle` options of `agent-service.ts`).
fn thread_config(host: &Arc<AgentHost>) -> AgentResult<Value> {
    let store = host.store()?;
    let mut config = host.engine_routes().thread_options.lock().unwrap_or_else(PoisonError::into_inner).clone();
    config.insert("userDataPath".into(), json!(host.user_data().display().to_string()));
    config.insert("sharedRoot".into(), json!(store.shared_root().display().to_string()));
    config.insert("platform".into(), json!(platform()));
    Ok(Value::Object(config))
}

/// Gives the engines their construction values once, before the first request of these routes: the thread lifecycle
/// config, then the drain scheduler with its `threads.*` ports on the thread lifecycle (`nativeThreads`) and each lane
/// on its own (`ownLanes`). A failure is tried again at the next request.
pub(crate) async fn start_engines(host: &Arc<AgentHost>) -> AgentResult<()> {
    host.engine_routes()
        .started
        .get_or_try_init(|| async {
            let config = thread_config(host)?;
            let reply = host.engine_call("runtime:threads.init", config).await.map_err(|error| AgentError::new(error.message))?;
            reply_result(host, "threads", "init", &reply)?;
            let reply = host
                .engine_call("runtime:drain.init", json!({ "nativeThreads": true, "ownLanes": true }))
                .await
                .map_err(|error| AgentError::new(error.message))?;
            reply_result(host, "drain", "init", &reply)?;
            Ok::<(), AgentError>(())
        })
        .await
        .map(drop)
}

/// The result of an engine reply (`{status, result | message | reason, quietFailures}`); its quiet failures (the port
/// failures that the engine could not report to the operation) are logged.
pub(crate) fn reply_result(_host: &Arc<AgentHost>, engine: &str, method: &str, reply: &Value) -> AgentResult<Value> {
    for failure in reply.get("quietFailures").and_then(Value::as_array).into_iter().flatten() {
        tracing::warn!(engine, method, failure = %failure, "A port call of a Rust engine failed.");
    }
    let text = |key: &str| reply.get(key).and_then(Value::as_str).unwrap_or_default().to_string();
    match reply.get("status").and_then(Value::as_str) {
        Some("ok") => Ok(reply.get("result").cloned().unwrap_or(Value::Null)),
        Some("failed") => Err(AgentError::new(text("message"))),
        Some("unsupported") => {
            Err(AgentError::new(format!("The Rust {engine} engine does not run this case: {}", text("reason"))))
        }
        _ => Err(AgentError::new(format!("The Rust {engine} engine sent no status for {method}."))),
    }
}

/// A port answer that needs the host (`error.app.notReady` when it is gone).
pub(crate) fn port_now(
    host: &Weak<AgentHost>,
    answer: impl Fn(&Arc<AgentHost>, &mut PortRequest<'_>) -> PortResult + Send + Sync + 'static,
) -> impl Fn(&mut PortRequest<'_>) -> PortResult + Send + Sync + 'static {
    let host = host.clone();
    move |request| {
        let host = host.upgrade().ok_or_else(|| AgentError::text("error.app.notReady").message)?;
        answer(&host, request)
    }
}

/// The ports of a synchronous engine read on the agent thread: each call is answered at once by one scope of the port
/// table (as the TypeScript objects answer a synchronous call of the engine object).
pub(crate) struct InlinePorts<'a> {
    pub host: &'a Arc<AgentHost>,
    pub scope: &'static str,
}

impl TurnPorts for InlinePorts<'_> {
    fn call(&mut self, name: &str, args: &[Value]) -> EnginePortResult {
        self.host.ports().handle(&HostCall::new(self.scope, None, name, args.to_vec())).map_err(PortError)
    }

    fn put_snapshot(&mut self, _agent_id: &str, _thread_id: &str, _snapshot: &Value) {}
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::host::{AgentHostConfig, HostHooks};
    use codebot_app_services::AppServices;
    use codebot_db::endpoints::MainDb;
    use std::collections::BTreeSet;

    /// The ports that the drain scheduler, boot recovery and the thread lifecycle call, by scope (from the runtime's
    /// sources: `drain_scheduler*`, `turn_slots.rs`, `start_retry.rs`, `boot_recovery.rs`, `thread_lifecycle*`), and
    /// under `turns` the turn-engine ports that AGENT-ENGINES answers.
    const ENGINE_PORTS: &str = include_str!("engine_ports.json");

    /// The ports with no answer yet, by owner (the gap table of `agent-host.md`). A port that gets an answer leaves the
    /// list; a new port with no answer fails the test.
    const KNOWN_GAPS: &[&str] = &[
        // Left out on purpose: the history of Claude gives each turn as completed, so an answer that a crash cut off
        // would look finished.
        "boot client.readHistory",
    ];

    /// A host with an empty data folder of its own in the temp folder (no user data).
    pub(super) fn host() -> Arc<AgentHost> {
        let folder = std::env::temp_dir().join(format!("codebot-engine-routes-{}", uuid::Uuid::new_v4()));
        AgentHost::with_hooks(
            AgentHostConfig {
                user_data: folder.clone(),
                home: folder,
                app_version: "0.0.0".into(),
                db: Arc::new(MainDb::new(None)),
                services: AppServices::default(),
            },
            HostHooks::default(),
        )
    }

    /// The ports that the runtime answers itself (`host_ports/native.rs`: the plan chains; `host_ports/engines.rs`:
    /// the drain scheduler's `threads.*` with `nativeThreads` and its `timers.*`).
    fn native(scope: &str, name: &str) -> bool {
        name.starts_with("planContinuation.") || (scope == "drain" && (name.starts_with("threads.") || name.starts_with("timers.")))
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn every_engine_port_has_an_answer_or_is_a_known_gap() {
        let host = host();
        let ports: Map<String, Value> = serde_json::from_str(ENGINE_PORTS).unwrap();
        let known: BTreeSet<&str> = KNOWN_GAPS.iter().copied().collect();
        let mut missing = BTreeSet::new();
        let mut filled = BTreeSet::new();
        for (scope, names) in &ports {
            let answered: BTreeSet<String> = host.ports().answered(scope).into_iter().collect();
            for name in names.as_array().unwrap().iter().filter_map(Value::as_str).filter(|name| !native(scope, name)) {
                let key = format!("{scope} {name}");
                match (answered.contains(name), known.contains(key.as_str())) {
                    (false, false) => missing.insert(key),
                    (true, true) => filled.insert(key),
                    _ => false,
                };
            }
        }
        assert!(missing.is_empty(), "Engine ports with no answer and no gap entry: {missing:#?}");
        assert!(filled.is_empty(), "Known gaps that now have an answer (remove them from KNOWN_GAPS): {filled:#?}");
    }
}
