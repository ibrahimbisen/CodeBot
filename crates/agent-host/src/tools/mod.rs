//! The server requests of the providers: `CodeBotToolRouter` (`src/backend/agent/codebot-tool-router.ts`) and the
//! abort listener of `AgentService` that `app-server-client.ts` starts for each request.
//!
//! RT-WIRE3's `bindClient` listener calls [`on_request`] for each server request of a client (inside
//! `turns().after_earlier_events(..)`) and [`on_request_cancelled`] when the provider stops waiting for one
//! (`request.signal` of the TS; only Codex sends it, for `item/tool/call`).
//!
//! | Part | Module | TypeScript |
//! | --- | --- | --- |
//! | `handle`: approvals, prompts, elicitations, the current time, unknown methods | [`dispatch`] | `handle` |
//! | `item/tool/call`: the request shape, the subagent parent, the gates, the namespaces | [`call`] | `handle` |
//! | `tool_search`, `tool_describe`, `tool_call` | [`catalog`] | `handle`, `#deferredMcpNote`, `#userMcpTool`, `#searchSignIns` |
//! | `history_search`, `history_read` | [`history`] | `handle` |
//! | the `codebot_browser` namespace | [`browser`] | `handle` (`codebot_browser`) |
//! | `ask_ui`, `acknowledge_request`, `request_location`, the screen capture, the API keys, the MCP servers | [`prelude`] | `#askUi`, `#acknowledgeRequest`, `#locationTool`, `#screenCaptureTool`, `#apiKeyTool`, `#mcpServerTool` |
//! | the tools of the Rust tools engine (Velm, sidebar, data) | [`engine`] | `#rustTool`, `RustToolRoute` |
//! | every other `codebot` tool | [`codebot`] | `#handleCodeBotTool` |
//! | `list_agents` | [`agents`] | `#handleCodeBotTool`, `#reachableAgents` |
//! | `react_to_user_message`, `pin_message` | [`messages`] | `#react`, `#pin` |
//! | who asked in a turn, the routine run of a turn | [`turn`] | `#requestedByPerson`, `#memberRequesters`, `#runRoutinePause`, `#endRoutineRunTurn` |
//! | the wording of failures for the model | [`errors`] | `profileToolErrorMessage`, `channelAgentToolErrorMessage` |
//!
//! The router reaches the rest of the service through [`env::ToolEnv`]: one method for each call of the TS. The host's
//! environment ([`host_env::HostEnv`]) answers what the Rust host has; a part it does not have yet fails as a not-ready
//! app (`error.app.notReady`, see [`env::not_ready`]); `69bec9a41:docs/rust-migration/status/agent-host.md` lists those parts.
//!
//! Cancellation (the TS `AbortSignal`): a request that is already aborted when it comes is not handled. Else the abort
//! listener (`attention.cancelRequest(client, id, providerStoppedWaiting)`) stays for the life of the request, also
//! after `handle` ends (a prompt or an approval waits after it). While `handle` runs, the abort cancels the request's
//! token and the registry step in one step ([`codebot_runtime::tools::net::browser::attention::RegistryAttention::abort_request`]).
pub mod agents;
pub mod api_keys;
pub mod app;
pub mod attachments;
pub(crate) mod cards;
mod settings;
mod visuals;
mod delete_agents;
mod owner_settings;
pub mod channel_agent;
pub(crate) mod channel_tasks;
pub(crate) mod web_search;
mod mcp_servers;
mod skills;
pub mod feedback;
pub mod html_preview;
pub mod member_tools;
mod read_image;
pub(crate) use read_image::fitted_picture;
mod read_video;
mod screen_capture;
pub mod messaging;
mod marketplace;
pub mod library;
mod routine_schedule;
mod routines;
pub(crate) mod routine_flows;
pub mod workflows;
pub mod crm;
pub mod browser;
pub mod browser_ports;
pub mod call;
pub mod catalog;
pub mod client;
pub mod codebot;
pub mod dev_server_tools;
pub mod dispatch;
pub mod engine;
pub mod env;
pub mod errors;
pub mod history;
pub mod history_service;
pub mod host_env;
mod host_send;
pub mod interrupt;
pub mod limits;
pub mod messages;
pub mod names;
pub mod projects;
pub mod prelude;
pub mod profile;
pub mod request;
pub mod schema;
mod tables;
pub mod send;
pub mod share;
pub mod state;
pub mod turn;

use crate::host::AgentHost;
use crate::ports::SharedClient;
use codebot_runtime::agent_client::{RequestId, ServerRequest};
use codebot_runtime::tool_catalog::Gate;
use std::collections::{HashMap, HashSet, VecDeque};
use std::future::Future;
use std::sync::{Arc, Mutex, OnceLock, PoisonError};
use std::task::Context;
use tokio_util::sync::CancellationToken;

/// Requests whose abort listener stays after `handle` ended; the oldest are dropped past this number.
const ARRIVED_LIMIT: usize = 4096;
/// Cancellations that came before their request; the oldest are dropped past this number.
const EARLY_LIMIT: usize = 256;

/// A request of a client: the client's registry id and [`request::id_key`].
type Key = (String, String);

/// The advanced-feature switches and the browser gate (`toolGate()` of the TS).
pub type GateReader = Arc<dyn Fn() -> Gate + Send + Sync>;
pub type ChosenTimezone = Arc<dyn Fn() -> Option<String> + Send + Sync>;
pub type MissingPermissions = Arc<dyn Fn() -> Vec<String> + Send + Sync>;

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// A bounded set in arrival order.
#[derive(Default)]
struct Bounded {
    order: VecDeque<Key>,
    members: HashSet<Key>,
}

impl Bounded {
    fn insert(&mut self, key: Key, limit: usize) {
        if self.members.insert(key.clone()) {
            self.order.push_back(key);
        }
        while self.order.len() > limit {
            if let Some(old) = self.order.pop_front() {
                self.members.remove(&old);
            }
        }
    }

    fn take(&mut self, key: &Key) -> bool {
        if !self.members.remove(key) {
            return false;
        }
        self.order.retain(|member| member != key);
        true
    }
}

/// What a cancellation of a request does ([`Requests::cancel`]).
#[derive(Debug, Clone)]
pub enum Cancel {
    /// `handle` runs: cancel its token (and the registry's step for the request).
    Running(CancellationToken),
    /// `handle` ended: the abort listener runs `attention.cancelRequest`.
    Arrived,
    /// The request has not come: it comes aborted, and is not handled.
    Early,
    /// The listener already fired.
    Done,
}

/// The abort listeners of the requests: which requests run, which ended with their listener still set, and the
/// cancellations that came first. A request is a `(client id, request id key)` pair.
#[derive(Default)]
pub struct Requests {
    /// The requests whose `handle` runs, with their tokens.
    running: Mutex<HashMap<Key, CancellationToken>>,
    /// The requests whose `handle` ended and whose abort listener has not fired.
    arrived: Mutex<Bounded>,
    /// Cancellations that came before their request (`signal.aborted` when it comes).
    early: Mutex<Bounded>,
}

impl Requests {
    /// A request comes: its token, or `None` when it was cancelled before it came (`signal.aborted`: not handled).
    pub fn begin(&self, client_id: &str, id: &RequestId) -> Option<CancellationToken> {
        let key = (client_id.to_string(), request::id_key(id));
        if lock(&self.early).take(&key) {
            return None;
        }
        let token = CancellationToken::new();
        lock(&self.running).insert(key, token.clone());
        Some(token)
    }

    /// `handle` of a request ended: its abort listener stays until it fires (once).
    pub fn end(&self, client_id: &str, id: &RequestId) {
        let key = (client_id.to_string(), request::id_key(id));
        let token = lock(&self.running).remove(&key);
        if token.is_some_and(|token| !token.is_cancelled()) {
            lock(&self.arrived).insert(key, ARRIVED_LIMIT);
        }
    }

    /// The provider stopped waiting for a request.
    pub fn cancel(&self, client_id: &str, id: &RequestId) -> Cancel {
        let key = (client_id.to_string(), request::id_key(id));
        if let Some(token) = lock(&self.running).get(&key).cloned() {
            return if token.is_cancelled() { Cancel::Done } else { Cancel::Running(token) };
        }
        if lock(&self.arrived).take(&key) {
            return Cancel::Arrived;
        }
        lock(&self.early).insert(key, EARLY_LIMIT);
        Cancel::Early
    }
}

/// The router's state on the host (`AgentHost::tools`).
#[derive(Default)]
pub struct Tools {
    /// The state of `CodeBotToolRouter` (tool failures, browser primer, feedback searches, routine runs).
    pub state: state::RouterState,
    /// The abort listeners of the requests.
    pub requests: Requests,
    /// The tool names of the Rust tools engine (`runtime:tools.list`), read at the first engine route.
    pub(crate) engine_tools: tokio::sync::OnceCell<HashSet<String>>,
    /// `toolGate()`.
    gate: OnceLock<GateReader>,
    /// The app's own requests (the core's channel handlers) for the tools whose work is in the app ([`app::AppCalls`]).
    pub(crate) app: std::sync::RwLock<Option<std::sync::Arc<dyn app::AppCalls>>>,
    pub(crate) library: std::sync::RwLock<Option<std::sync::Arc<dyn library::AgentLibrary>>>,
    /// The app's workflow service for the workflow tools ([`workflows::WorkflowTools`]).
    pub(crate) workflows: std::sync::RwLock<Option<std::sync::Arc<dyn workflows::WorkflowTools>>>,
    /// The app's messaging service for the messaging and Marketplace tools ([`messaging::AppMessaging`]).
    pub(crate) messaging: std::sync::RwLock<Option<std::sync::Arc<dyn messaging::AppMessaging>>>,
    /// The app facts of a feedback report ([`feedback::set_feedback_facts`]).
    pub(crate) feedback_facts: OnceLock<codebot_runtime::tools::net::feedback::FeedbackFacts>,
    /// The app's CRM for the CRM tools ([`crm::CrmTools`]).
    pub(crate) crm: std::sync::RwLock<Option<std::sync::Arc<dyn crm::CrmTools>>>,
    chosen_timezone: OnceLock<ChosenTimezone>,
    missing_permissions: OnceLock<MissingPermissions>,
}

impl Tools {
    /// Sets the source of the advanced-feature switches and the browser gate (`configureAdvancedFeatureGate`,
    /// `configureBrowserGate` of the TS). Until it is set, the TS defaults hold (`DEFAULT_ADVANCED_FEATURES`; the
    /// browser is allowed).
    pub fn set_gate(&self, reader: GateReader) -> bool {
        self.gate.set(reader).is_ok()
    }

    pub fn set_chosen_timezone(&self, zone: ChosenTimezone) -> bool {
        self.chosen_timezone.set(zone).is_ok()
    }

    pub(crate) fn chosen_timezone(&self) -> Option<String> {
        self.chosen_timezone.get().and_then(|zone| zone())
    }

    pub(crate) fn timezone(&self) -> String {
        self.chosen_timezone().unwrap_or_else(|| {
            jiff::tz::TimeZone::system()
                .iana_name()
                .and_then(codebot_workflows::zone::resolved_name)
                .unwrap_or_else(|| "UTC".to_owned())
        })
    }

    pub fn set_missing_permissions(&self, permissions: MissingPermissions) -> bool {
        self.missing_permissions.set(permissions).is_ok()
    }

    pub fn missing_permissions(&self) -> Vec<String> {
        self.missing_permissions.get().map(|permissions| permissions()).unwrap_or_default()
    }

    /// `toolGate()`.
    pub fn gate(&self) -> Gate {
        let mut gate = match self.gate.get() {
            Some(reader) => reader(),
            None => default_gate(),
        };
        if gate.features.get("routines") != Some(&true) {
            gate.hidden.insert("await_event".to_string());
        }
        gate
    }

    pub fn gate_for(&self, host: &AgentHost, agent_id: &str) -> Gate {
        let mut gate = self.gate();
        if !agent_id.is_empty() && host.member_of_agent(agent_id).is_some() {
            let refused = codebot_runtime::tool_catalog::builtin_tools().filter(|tool| !member_tools::MEMBER_TOOLS.contains(tool));
            gate.hidden.extend(refused.map(str::to_string));
        }
        gate
    }
}

/// `{ features: DEFAULT_ADVANCED_FEATURES, browser: true }`.
pub fn default_gate() -> Gate {
    let features = [
        ("routines", false),
        ("channels", false),
        ("marketplace", false),
        ("chatApps", false),
        ("computerUse", false),
        ("remoteDesktop", true),
    ];
    Gate { features: features.iter().map(|(name, on)| ((*name).to_string(), *on)).collect(), browser: true, threads_on_request: true, ..Gate::default() }
}

/// `router.handle(client, request)` with the abort listener of the TS: runs the request on the agent thread.
pub fn on_request(host: &Arc<AgentHost>, client: &SharedClient, request: ServerRequest) {
    let client_id = crate::attention::client_id(host, client);
    let Some(token) = host.tools().requests.begin(&client_id, &request.id) else {
        // `if (request.signal?.aborted) return;`: no listener, no answer.
        return;
    };
    let client = SharedClient::clone(client);
    let run = move |host: Arc<AgentHost>| async move {
        let id = request.id.clone();
        let request = request::ToolRequest::new(request, token);
        let tool_client = client::HostClient::new(&client);
        let env = host_env::HostEnv::new(&host, &client);
        let cx = dispatch::Cx { env: &env, state: &host.tools().state, client: &tool_client };
        dispatch::handle(&cx, &request).await;
        host.tools().requests.end(&client_id, &id);
    };
    if host.on_agent_thread() {
        start_immediately(run(Arc::clone(host)));
    } else {
        host.spawn(run);
    }
}

/// The abort listener: the provider stopped waiting for a request (`provider_stopped_waiting`: the reason is
/// `PROVIDER_STOPPED_WAITING`).
pub fn on_request_cancelled(
    host: &Arc<AgentHost>,
    client: &SharedClient,
    id: &RequestId,
    provider_stopped_waiting: bool,
) {
    let client_id = crate::attention::client_id(host, client);
    match host.tools().requests.cancel(&client_id, id) {
        Cancel::Running(token) => crate::attention::browser(host).abort_request(
            &client_id,
            &request::id_json(id),
            &token,
            provider_stopped_waiting,
        ),
        Cancel::Arrived => {
            if let Err(error) = crate::attention::cancel_request(host, client, id, provider_stopped_waiting) {
                tracing::warn!(error = %error.message, "A request could not be cancelled in the attention registry.");
            }
        }
        Cancel::Early | Cancel::Done => {}
    }
}

/// `Effect.forkIn(scope, { startImmediately: true })`: the work runs at once up to its first wait, then as a task of the
/// agent thread.
fn start_immediately(work: impl Future<Output = ()> + 'static) {
    let mut work = Box::pin(work);
    let mut context = Context::from_waker(futures_util::task::noop_waker_ref());
    if work.as_mut().poll(&mut context).is_pending() {
        tokio::task::spawn_local(work);
    }
}

/// Installs the router on the host (from `install_parts`): the ports of the Rust tools engine (scope `tools`, see
/// [`engine::register_ports`]) and the handlers of the provider requests, and of their aborts, of the client readers.
pub fn install(host: &Arc<AgentHost>) {
    engine::register_ports(host);
    host.client_readers().set_request_handler(Arc::new(on_request));
    host.client_readers().set_cancel_handler(Arc::new(on_request_cancelled));
}

#[cfg(test)]
mod tests {
    use super::{Cancel, Requests};
    use codebot_runtime::agent_client::RequestId;

    #[test]
    fn a_cancellation_before_the_request_drops_it() {
        let requests = Requests::default();
        assert!(matches!(requests.cancel("c1", &RequestId::Num(7)), Cancel::Early));
        assert!(requests.begin("c1", &RequestId::Num(7)).is_none());
        // Once only: the same id comes again as a new request.
        assert!(requests.begin("c1", &RequestId::Num(7)).is_some());
    }

    #[test]
    fn a_cancellation_while_handle_runs_cancels_its_token_once() {
        let requests = Requests::default();
        let token = requests.begin("c1", &RequestId::Str("a".into())).expect("token");
        let Cancel::Running(running) = requests.cancel("c1", &RequestId::Str("a".into())) else { panic!("running") };
        running.cancel();
        assert!(token.is_cancelled());
        assert!(matches!(requests.cancel("c1", &RequestId::Str("a".into())), Cancel::Done));
        // The listener fired while `handle` ran: nothing stays after it.
        requests.end("c1", &RequestId::Str("a".into()));
        assert!(matches!(requests.cancel("c1", &RequestId::Str("a".into())), Cancel::Early));
    }

    #[test]
    fn the_listener_stays_after_handle_until_it_fires() {
        let requests = Requests::default();
        requests.begin("c1", &RequestId::Num(1)).expect("token");
        requests.end("c1", &RequestId::Num(1));
        assert!(matches!(requests.cancel("c1", &RequestId::Num(1)), Cancel::Arrived));
        assert!(matches!(requests.cancel("c1", &RequestId::Num(1)), Cancel::Early));
    }

    #[test]
    fn requests_of_other_clients_and_ids_are_apart() {
        let requests = Requests::default();
        let first = requests.begin("c1", &RequestId::Num(1)).expect("first");
        let other_client = requests.begin("c2", &RequestId::Num(1)).expect("other client");
        let text_id = requests.begin("c1", &RequestId::Str("1".into())).expect("text id");
        let Cancel::Running(token) = requests.cancel("c2", &RequestId::Num(1)) else { panic!("running") };
        token.cancel();
        assert!(other_client.is_cancelled() && !first.is_cancelled() && !text_id.is_cancelled());
        requests.end("c1", &RequestId::Num(1));
        assert!(matches!(requests.cancel("c1", &RequestId::Num(1)), Cancel::Arrived));
        assert!(matches!(requests.cancel("c1", &RequestId::Str("1".into())), Cancel::Running(_)));
    }

    #[test]
    fn the_early_cancellations_are_bounded() {
        let requests = Requests::default();
        for id in 0..(super::EARLY_LIMIT as i64 + 10) {
            requests.cancel("c1", &RequestId::Num(id));
        }
        // The oldest were dropped: those requests are handled.
        assert!(requests.begin("c1", &RequestId::Num(0)).is_some());
        assert!(requests.begin("c1", &RequestId::Num(super::EARLY_LIMIT as i64 + 9)).is_none());
    }
}
