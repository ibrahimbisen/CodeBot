//! The provider clients of the runtime: one async interface ([`RuntimeClient`]) over the clients of `codebot-providers`,
//! the handle that the runtime keeps per client ([`ClientHandle`]: TS compares client objects, here the handle's id),
//! and the sync `AgentClient` of the turn engine ([`SharedClient`]) on the same client and the same ordered events.
use crate::ports::SharedClient;
use async_trait::async_trait;
use codebot_runtime::agent_client::{
    self as engine, Capabilities, ClientEvent, ClientMembers, Notification, RequestId, ServerRequest,
};
use serde_json::{Value, json};
use std::collections::{HashSet, VecDeque};
use std::future::Future;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock, PoisonError};
use std::time::Duration;
use tokio::runtime::{Handle, RuntimeFlavor};
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

/// One item of a client's ordered stream (`notification`, `request`, `diagnostic`, `exit` listeners of TS).
#[derive(Debug, Clone, PartialEq)]
pub enum RuntimeEvent {
    Notification { method: String, params: Value },
    Request { id: Value, method: String, params: Value },
    /// The `abort` of a server request's `signal`: the provider stopped waiting for the answer
    /// (`provider_stopped_waiting`: the reason is `PROVIDER_STOPPED_WAITING`). A request that is already aborted when
    /// it comes has its cancellation first.
    RequestCancelled { id: Value, provider_stopped_waiting: bool },
    Diagnostic { message: String, during_stop: bool, stderr: bool },
    /// `exit`: the error text and, for `AgentProcessExitError`, the crash record (`detail`).
    Exit { message: String, detail: Option<String>, process_exit: bool },
}

/// `detachAfterMs`, `answerBeforeMs` and `subagent` of a server request (`AppServerRequest`): the client keeps them
/// per request id and the handle reads them once, when it forwards the request.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct RequestOptions {
    pub detach_after_ms: Option<u64>,
    pub answer_before_ms: Option<u64>,
    pub subagent: bool,
}

/// A failed client call, with what the TS error classes tell apart.
#[derive(Debug, Clone, PartialEq)]
pub enum ClientFailure {
    /// `RequestTimeoutError(providerName, method)`.
    Timeout { provider_name: String, method: String },
    /// `TimeoutError(message)`: a timeout with a text of its own.
    TimedOut(String),
    /// A JSON-RPC error answer (`AppServerError`).
    Rpc { code: i64, message: String, data: Option<Value> },
    /// `ProviderStoppedError`.
    Stopped(String),
    /// `ProviderTurnActiveError`: the thread is in a turn that the provider started itself; its end starts the message.
    TurnActive(String),
    /// `ProviderSessionBusyError`: the session still ends an earlier turn. No event tells its end, so the engine tries
    /// again after a while.
    SessionBusy(String),
    /// `ProviderSettingsConflictError`: the agent changed the session while its settings were set.
    SettingsConflict(String),
    /// `ProviderModelNotOfferedError`: the account does not have the model (any more).
    ModelNotOffered(String),
    /// `ProviderModelLimitedError`: the provider refuses the model because of a limit.
    ModelLimited(String),
    /// `AgentProcessExitError(message, detail)`.
    ProcessExit { message: String, detail: Option<String> },
    /// `MissingClaudeSessionError`, `MissingPiSessionError`: the saved session is gone, so the engine opens a new one.
    MissingSession(String),
    /// `ProviderSignInError`: the saved sign-in or key does not work.
    SignIn(String),
    /// Any other failure (`Error` with this message).
    Other(String),
}

impl ClientFailure {
    pub fn message(&self) -> String {
        match self {
            ClientFailure::Timeout { provider_name, method } => format!("{provider_name} request timed out: {method}"),
            ClientFailure::Rpc { message, .. }
            | ClientFailure::TimedOut(message)
            | ClientFailure::Stopped(message)
            | ClientFailure::TurnActive(message)
            | ClientFailure::SessionBusy(message)
            | ClientFailure::SettingsConflict(message)
            | ClientFailure::ModelNotOffered(message)
            | ClientFailure::ModelLimited(message)
            | ClientFailure::ProcessExit { message, .. }
            | ClientFailure::MissingSession(message)
            | ClientFailure::SignIn(message)
            | ClientFailure::Other(message) => message.clone(),
        }
    }

    /// The failure for the engines. They read its kind to decide what happens with the message: a new session, a later
    /// try, another account, or a failed message. So a failure with a kind goes as the JSON of the TypeScript error
    /// (`{ kind, message, ... }`), and any other one as its text.
    pub fn port_text(&self, provider: &str) -> String {
        let kind = match self {
            ClientFailure::Timeout { provider_name, method } => {
                return json!({ "kind": "RequestTimeoutError", "message": self.message(), "providerName": provider_name, "method": method })
                    .to_string();
            }
            ClientFailure::Rpc { code, message, data } => {
                return json!({ "kind": "AppServerError", "message": message, "code": code, "data": data }).to_string();
            }
            ClientFailure::MissingSession(_) if provider == "claude" => "MissingClaudeSessionError",
            ClientFailure::MissingSession(_) => "MissingPiSessionError",
            ClientFailure::TimedOut(_) => "TimeoutError",
            ClientFailure::Stopped(_) => "ProviderStoppedError",
            ClientFailure::TurnActive(_) => "ProviderTurnActiveError",
            ClientFailure::SessionBusy(_) => "ProviderSessionBusyError",
            ClientFailure::SettingsConflict(_) => "ProviderSettingsConflictError",
            ClientFailure::ModelNotOffered(_) => "ProviderModelNotOfferedError",
            ClientFailure::ModelLimited(_) => "ProviderModelLimitedError",
            ClientFailure::SignIn(_) => "ProviderSignInError",
            ClientFailure::ProcessExit { message, .. } | ClientFailure::Other(message) => return message.clone(),
        };
        json!({ "kind": kind, "message": self.message() }).to_string()
    }

    pub fn is_timeout(&self) -> bool {
        matches!(self, ClientFailure::Timeout { .. } | ClientFailure::TimedOut(_))
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClientProcess {
    pub pid: u32,
    pub thread: Option<String>,
}

impl ClientProcess {
    pub fn shared(pid: Option<u32>) -> Vec<Self> {
        pid.map(|pid| Self { pid, thread: None }).into_iter().collect()
    }

    pub fn of_threads(threads: Vec<(String, u32)>) -> Vec<Self> {
        threads.into_iter().map(|(thread, pid)| Self { pid, thread: Some(thread) }).collect()
    }
}

/// A running provider client, as the provider runtime and the turn engine drive it (`AgentClient` of TS).
#[async_trait]
pub trait RuntimeClient: Send + Sync {
    fn provider(&self) -> &str;
    fn capabilities(&self) -> Capabilities;
    fn running(&self) -> bool;
    fn start(&self) -> Result<(), String>;
    async fn request(&self, method: &str, params: Value, timeout: Option<Duration>) -> Result<Value, ClientFailure>;
    fn notify(&self, method: &str, params: Option<Value>);
    fn respond(&self, id: &Value, result: Value);
    fn respond_error(&self, id: &Value, code: i64, message: &str, data: Option<Value>);
    async fn stop(&self);
    /// The event stream; the runtime takes it once, when it binds the client.
    fn take_events(&self) -> Option<mpsc::UnboundedReceiver<RuntimeEvent>>;
    fn processes(&self) -> Vec<ClientProcess> {
        Vec::new()
    }
    /// Which optional members the client has (`contextWindow`, `wakesAfterBackgroundWork`, `wakeAfterLostWork`,
    /// `readHistory`).
    fn members(&self) -> ClientMembers {
        ClientMembers::default()
    }
    /// `canReleaseProcess?.()`: `None` when the client has no such method.
    fn can_release_process(&self) -> Option<bool> {
        None
    }
    /// `runsBackgroundWork?()`.
    fn runs_background_work(&self) -> bool {
        false
    }
    /// The [`RequestOptions`] of the server request `id` that this client sent, taken (asked once per request).
    fn take_request_options(&self, _id: &Value) -> RequestOptions {
        RequestOptions::default()
    }
    /// `promptCacheTtlMs?(externalThreadId)`.
    fn prompt_cache_ttl_ms(&self, _external_thread_id: &str) -> Option<u64> {
        None
    }
    /// `contextWindow?(externalThreadId)`.
    fn context_window(&self, _external_thread_id: &str) -> Option<u64> {
        None
    }
    /// `deferredMcpTools?(externalThreadId)`.
    fn deferred_mcp_tools(&self, _external_thread_id: &str) -> bool {
        false
    }
    /// `mcpToolsFixedAtStart?(externalThreadId)`.
    fn mcp_tools_fixed_at_start(&self, _external_thread_id: &str) -> bool {
        false
    }
    /// `catalogAsMcpTools?(model)`.
    fn catalog_as_mcp_tools(&self, _model: &str) -> bool {
        false
    }
    /// `runsTurn?(externalThreadId, turnId)`: `None` when the client has no such member.
    fn runs_turn(&self, _external_thread_id: &str, _turn_id: &str) -> Option<bool> {
        None
    }
    /// `releaseIdleThreads?()`: the memory hold's "idle" release (not forwarded to the engine client: the hold's hook
    /// calls it).
    async fn release_idle_threads(&self) -> Result<(), ClientFailure> {
        Ok(())
    }
    /// `imageInput?(externalThreadId)`.
    fn image_input(&self, _external_thread_id: &str) -> bool {
        false
    }
    /// `structuredOutput?`: the client answers `outputSchema` of a tool-less thread with JSON of that form.
    fn structured_output(&self) -> bool {
        false
    }
    /// `releaseThread?(threadId, resumes)`.
    async fn release_thread(&self, _thread_id: &str, _resumes: bool) -> Result<(), ClientFailure> {
        Ok(())
    }
    /// `archiveThread?(threadId)`.
    async fn archive_thread(&self, _thread_id: &str) -> Result<(), ClientFailure> {
        Ok(())
    }
    /// `newestTurnId?(threadId)`.
    async fn newest_turn_id(&self, _thread_id: &str) -> Result<Option<String>, ClientFailure> {
        Ok(None)
    }
    /// `nameThread?(threadId, name)`.
    async fn name_thread(&self, _thread_id: &str, _name: &str) -> Result<(), ClientFailure> {
        Ok(())
    }
    /// `holdsBackgroundWork?(threadId)`.
    async fn holds_background_work(&self, _thread_id: &str) -> Result<bool, ClientFailure> {
        Ok(false)
    }
    /// `replaceForNextTurn?(threadIds)`: false when the client has no such member.
    async fn replace_for_next_turn(&self, _thread_ids: &[String]) -> bool {
        false
    }
    /// `readHistory?(request, consume)` with a consumer that keeps every fragment: the fragments
    /// (`ProviderHistoryFragment[]`) of `request` (`{ threadId, cwd?, items: "none" | "full" }`), newest turn first. A
    /// history that the provider cannot read (`LineTooLongError`, a missing Codex rollout) fails with a text that
    /// starts with [`UNREADABLE_HISTORY`]. Ask only a client whose [`ClientMembers::read_history`] is true.
    async fn read_history(&self, _request: Value) -> Result<Value, ClientFailure> {
        Err(ClientFailure::Other(NO_HISTORY_READER.into()))
    }
    /// `readHistory?(request, consume)`: each fragment goes to `consume`, until it answers false.
    async fn consume_history(
        &self,
        request: Value,
        consume: &mut (dyn FnMut(Value) -> bool + Send),
    ) -> Result<(), ClientFailure> {
        let Value::Array(fragments) = self.read_history(request).await? else { return Ok(()) };
        for fragment in fragments {
            if !consume(fragment) {
                break;
            }
        }
        Ok(())
    }
    /// `wakesAfterBackgroundWork?(threadId)`: false when the client has no such member.
    async fn wakes_after_background_work(&self, _thread_id: &str) -> Result<bool, ClientFailure> {
        Ok(false)
    }
    /// `wakeAfterLostWork?(threadId)`: nothing when the client has no such member.
    async fn wake_after_lost_work(&self, _thread_id: &str) -> Result<(), ClientFailure> {
        Ok(())
    }
    /// `sessionMcpServerName?(config, cwd)`: `None` when the client has no such member (the caller then uses
    /// `providerMcpServerName(config.name)`).
    fn session_mcp_server_name(&self, _config: &Value, _workspace: Option<&str>) -> Option<String> {
        None
    }
}

/// The text prefix of a history that the provider cannot read (`unreadableHistory(failure)` of boot recovery).
pub const UNREADABLE_HISTORY: &str = "unreadable-history:";

/// The failure of `readHistory` on a client without a history reader (`handoff-tool-steps.ts`).
pub const NO_HISTORY_READER: &str = "Provider history reader is unavailable.";

/// One item of a bound client's stream as the host's reader takes it ([`ClientHandle::next_reader_event`]): an event
/// of the engine's stream, or the cancellation of a server request, in the order the provider produced them.
#[derive(Debug, Clone, PartialEq)]
pub enum ReaderEvent {
    Event(ClientEvent),
    RequestCancelled { id: RequestId, provider_stopped_waiting: bool },
}

/// The name of the agent thread (`AgentThread::start`): a blocking client call there stops every agent job.
const AGENT_THREAD_NAME: &str = "codebot-agents";

/// The runtime of the client process I/O and of the engines' blocking client calls when the host gives none and the
/// caller has no multi-thread runtime: two worker threads for the life of the process.
fn shared_io() -> Handle {
    static IO: OnceLock<tokio::runtime::Runtime> = OnceLock::new();
    IO.get_or_init(|| {
        tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .thread_name("codebot-provider-io")
            .enable_all()
            .build()
            .expect("the provider I/O runtime starts")
    })
    .handle()
    .clone()
}

/// The I/O runtime of the clients: `given`, else the caller's runtime when it is a multi-thread one, else
/// [`shared_io`]. Never a single-thread runtime that the caller did not give (the agent thread is one).
pub fn io_handle(given: Option<Handle>) -> Handle {
    given
        .or_else(|| Handle::try_current().ok().filter(|handle| handle.runtime_flavor() == RuntimeFlavor::MultiThread))
        .unwrap_or_else(shared_io)
}

/// The runtime's handle of one client.
pub struct ClientHandle {
    pub id: u64,
    pub client: Arc<dyn RuntimeClient>,
    queue: Arc<Mutex<VecDeque<ReaderEvent>>>,
    /// Wakes a reader of the engine's stream ([`ClientHandle::wait_event`]).
    ready: Condvar,
    /// The client's stream ended (no event comes after the ones in the queue).
    closed: AtomicBool,
    shared: SharedClient,
    io: Handle,
    executable: OnceLock<PathBuf>,
}

/// What [`ClientHandle::wait_event`] found.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClientWait {
    /// An event is in the engine's stream.
    Ready,
    /// Nothing came before the time ran out.
    Idle,
    /// The stream ended and its queue is empty.
    Closed,
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

impl ClientHandle {
    /// `io`: the runtime that runs the client's process I/O and the engine's calls (not the agent thread; `None`: see
    /// [`io_handle`]).
    pub fn new(client: Arc<dyn RuntimeClient>, io: Option<Handle>) -> Arc<Self> {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        let io = io_handle(io);
        let queue: Arc<Mutex<VecDeque<ReaderEvent>>> = Arc::default();
        let adapter = EngineClient {
            capabilities: client.capabilities(),
            client: Arc::clone(&client),
            queue: Arc::clone(&queue),
            handle: io.clone(),
        };
        Arc::new(Self {
            id: NEXT.fetch_add(1, Ordering::Relaxed),
            client,
            queue,
            ready: Condvar::new(),
            closed: AtomicBool::new(false),
            shared: Arc::new(Mutex::new(Box::new(adapter))),
            io,
            executable: OnceLock::new(),
        })
    }

    pub fn set_executable(&self, executable: &str) {
        let _ = self.executable.set(PathBuf::from(executable));
    }

    pub fn running_executable(&self) -> Option<PathBuf> {
        if self.client.running() { self.executable.get().cloned() } else { None }
    }

    pub fn provider(&self) -> &str {
        self.client.provider()
    }

    /// The engine's client: the same client, its events in provider order. The same `Arc` for the client's life (the
    /// ports know a client by it).
    pub fn shared(&self) -> SharedClient {
        Arc::clone(&self.shared)
    }

    /// True when `shared` is this client's engine client.
    pub fn is(&self, shared: &SharedClient) -> bool {
        Arc::ptr_eq(&self.shared, shared)
    }

    /// `client.start()`, with the process I/O on the I/O runtime.
    pub fn start(&self) -> Result<(), String> {
        let _io = self.io.enter();
        self.client.start()
    }

    /// The client's event stream, read on the I/O runtime.
    pub fn take_events(&self) -> Option<mpsc::UnboundedReceiver<RuntimeEvent>> {
        let _io = self.io.enter();
        self.client.take_events()
    }

    /// The I/O runtime of the client.
    pub fn io(&self) -> &Handle {
        &self.io
    }

    /// Hands one event to the engine's stream (the `hooks.bindClient` listeners come first in TS).
    pub fn forward(&self, event: &RuntimeEvent) {
        let item = match event {
            RuntimeEvent::Notification { method, params } => ReaderEvent::Event(ClientEvent::Notification(Notification {
                method: method.clone(),
                params: params.clone(),
            })),
            RuntimeEvent::Request { id, method, params } => {
                let options = self.client.take_request_options(id);
                ReaderEvent::Event(ClientEvent::Request(ServerRequest {
                    method: method.clone(),
                    id: request_id(id),
                    params: params.clone(),
                    detach_after_ms: options.detach_after_ms,
                    subagent: options.subagent,
                    answer_before_ms: options.answer_before_ms,
                }))
            }
            RuntimeEvent::RequestCancelled { id, provider_stopped_waiting } => ReaderEvent::RequestCancelled {
                id: request_id(id),
                provider_stopped_waiting: *provider_stopped_waiting,
            },
            RuntimeEvent::Diagnostic { message, during_stop, stderr } => ReaderEvent::Event(ClientEvent::Diagnostic {
                message: message.clone(),
                origin: Some(engine::DiagnosticOrigin { during_stop: *during_stop, stderr: *stderr }),
            }),
            RuntimeEvent::Exit { message, .. } => ReaderEvent::Event(ClientEvent::Exit { error: message.clone() }),
        };
        lock(&self.queue).push_back(item);
        self.ready.notify_all();
    }

    /// The next item of the stream for the host's reader: the engine's events and the request cancellations in one
    /// order. Use it or `next_event` of the engine client, not both.
    pub fn next_reader_event(&self) -> Option<ReaderEvent> {
        lock(&self.queue).pop_front()
    }

    /// The client's stream ended: a reader that finds the queue empty stops.
    pub fn close(&self) {
        let _queue = lock(&self.queue);
        self.closed.store(true, Ordering::SeqCst);
        self.ready.notify_all();
    }

    /// Waits (on the caller's thread) until the engine's stream has an event, it ends, or `timeout` passes.
    pub fn wait_event(&self, timeout: Duration) -> ClientWait {
        let deadline = std::time::Instant::now() + timeout;
        let mut queue = lock(&self.queue);
        loop {
            if !queue.is_empty() {
                return ClientWait::Ready;
            }
            if self.closed.load(Ordering::SeqCst) {
                return ClientWait::Closed;
            }
            let now = std::time::Instant::now();
            if now >= deadline {
                return ClientWait::Idle;
            }
            queue = self.ready.wait_timeout(queue, deadline - now).unwrap_or_else(PoisonError::into_inner).0;
        }
    }
}

fn request_id(id: &Value) -> RequestId {
    match id {
        Value::Number(number) if number.is_i64() => RequestId::Num(number.as_i64().unwrap_or_default()),
        Value::String(text) => RequestId::Str(text.clone()),
        other => RequestId::Str(other.to_string()),
    }
}

fn request_id_value(id: &RequestId) -> Value {
    match id {
        RequestId::Num(number) => Value::from(*number),
        RequestId::Str(text) => Value::from(text.clone()),
    }
}

/// The text of a blocking client call that would never end: the caller's thread runs the runtime of the call.
pub const BLOCKED_CALL: &str = "A provider call was made on a thread that must not wait for it.";

/// Runs `work` to its end from sync code (the engines call from blocking threads), on the client's I/O runtime.
///
/// A call on the agent thread, or on any single-thread runtime, stops that runtime until the answer comes. It is a
/// bug of the caller (use the async client, [`super::ProviderRuntime::runtime_client`]): it is logged, and when the
/// I/O runtime is a single-thread one too (the same runtime, or one that may need this thread), the call fails with
/// [`BLOCKED_CALL`] at once instead of a deadlock.
fn wait_for<T, F>(handle: &Handle, work: F) -> Result<T, ClientFailure>
where
    T: Send + 'static,
    F: Future<Output = Result<T, ClientFailure>> + Send + 'static,
{
    let on_agent_thread = std::thread::current().name() == Some(AGENT_THREAD_NAME);
    let single = Handle::try_current().is_ok_and(|current| current.runtime_flavor() == RuntimeFlavor::CurrentThread);
    if on_agent_thread || single {
        tracing::error!(on_agent_thread, "A blocking provider client call was made on a single-thread runtime.");
        if handle.runtime_flavor() != RuntimeFlavor::MultiThread {
            return Err(ClientFailure::Other(BLOCKED_CALL.into()));
        }
    }
    let (sender, receiver) = std::sync::mpsc::channel();
    handle.spawn(async move {
        let _ = sender.send(work.await);
    });
    receiver.recv().unwrap_or_else(|_| Err(ClientFailure::Stopped("The provider client call ended without an answer.".into())))
}

struct EngineClient {
    capabilities: Capabilities,
    client: Arc<dyn RuntimeClient>,
    queue: Arc<Mutex<VecDeque<ReaderEvent>>>,
    handle: Handle,
}

/// The engine's error of a failed client call (also for the context compaction's requests).
pub(crate) fn engine_error(provider: &str, failure: ClientFailure) -> engine::ClientError {
    match failure {
        ClientFailure::Timeout { method, .. } => engine::ClientError::Timeout { provider: provider.to_string(), method },
        ClientFailure::Rpc { code, message, .. } => engine::ClientError::Rpc(code, message),
        ClientFailure::Stopped(message) => engine::ClientError::Stopped { provider: provider.to_string(), message },
        ClientFailure::TurnActive(_) | ClientFailure::SessionBusy(_) => engine::ClientError::TurnActive { provider: provider.to_string() },
        ClientFailure::ProcessExit { message, .. }
        | ClientFailure::TimedOut(message)
        | ClientFailure::SettingsConflict(message)
        | ClientFailure::ModelNotOffered(message)
        | ClientFailure::ModelLimited(message)
        | ClientFailure::MissingSession(message)
        | ClientFailure::SignIn(message)
        | ClientFailure::Other(message) => engine::ClientError::Other(message),
    }
}

impl EngineClient {
    fn call<T, F, Fut>(&self, work: F) -> Result<T, engine::ClientError>
    where
        T: Send + 'static,
        F: FnOnce(Arc<dyn RuntimeClient>) -> Fut,
        Fut: Future<Output = Result<T, ClientFailure>> + Send + 'static,
    {
        let future = work(Arc::clone(&self.client));
        wait_for(&self.handle, future).map_err(|failure| engine_error(self.client.provider(), failure))
    }
}

impl engine::AgentClient for EngineClient {
    fn capabilities(&self) -> &Capabilities {
        &self.capabilities
    }

    fn members(&self) -> ClientMembers {
        self.client.members()
    }

    fn running(&self) -> bool {
        self.client.running()
    }

    fn start(&mut self) {
        let _io = self.handle.enter();
        let _ = self.client.start();
    }

    fn stop(&mut self) -> Result<(), engine::ClientError> {
        self.call(|client| async move {
            client.stop().await;
            Ok(())
        })
    }

    fn request(&mut self, method: &str, params: Value, timeout_ms: Option<u64>) -> Result<Value, engine::ClientError> {
        let method = method.to_string();
        self.call(move |client| async move { client.request(&method, params, timeout_ms.map(Duration::from_millis)).await })
    }

    fn notify(&mut self, method: &str, params: Option<Value>) {
        self.client.notify(method, params);
    }

    fn respond(&mut self, id: &RequestId, result: Value) {
        self.client.respond(&request_id_value(id), result);
    }

    fn respond_error(&mut self, id: &RequestId, error: engine::RpcError) {
        self.client.respond_error(&request_id_value(id), error.code, &error.message, error.data);
    }

    /// The engine's stream: the request cancellations are the host reader's ([`ClientHandle::next_reader_event`]).
    fn next_event(&mut self) -> Option<ClientEvent> {
        let mut queue = lock(&self.queue);
        while let Some(item) = queue.pop_front() {
            if let ReaderEvent::Event(event) = item {
                return Some(event);
            }
        }
        None
    }

    fn image_input(&self, external_thread_id: &str) -> bool {
        self.client.image_input(external_thread_id)
    }

    fn prompt_cache_ttl_ms(&self, external_thread_id: &str) -> Option<u64> {
        self.client.prompt_cache_ttl_ms(external_thread_id)
    }

    fn context_window(&self, external_thread_id: &str) -> Option<u64> {
        self.client.context_window(external_thread_id)
    }

    fn deferred_mcp_tools(&self, external_thread_id: &str) -> bool {
        self.client.deferred_mcp_tools(external_thread_id)
    }

    fn mcp_tools_fixed_at_start(&self, external_thread_id: &str) -> bool {
        self.client.mcp_tools_fixed_at_start(external_thread_id)
    }

    fn catalog_as_mcp_tools(&self, model: &str) -> bool {
        self.client.catalog_as_mcp_tools(model)
    }

    fn session_mcp_server_name(&self, config: &Value, workspace: Option<&str>) -> Option<String> {
        self.client.session_mcp_server_name(config, workspace)
    }

    fn can_release_process(&self) -> bool {
        self.client.can_release_process().unwrap_or(false)
    }

    fn runs_background_work(&self) -> bool {
        self.client.runs_background_work()
    }

    fn runs_turn(&self, external_thread_id: &str, turn_id: &str) -> Option<bool> {
        self.client.runs_turn(external_thread_id, turn_id)
    }

    fn thread_process_ids(&self, external_thread_id: &str) -> Vec<u32> {
        self.client
            .processes()
            .into_iter()
            .filter(|process| process.thread.as_deref() == Some(external_thread_id))
            .map(|process| process.pid)
            .collect()
    }

    fn release_thread(&mut self, external_thread_id: &str, resumes: bool) -> Result<(), engine::ClientError> {
        let thread = external_thread_id.to_string();
        self.call(move |client| async move { client.release_thread(&thread, resumes).await })
    }

    fn archive_thread(&mut self, external_thread_id: &str) -> Result<(), engine::ClientError> {
        let thread = external_thread_id.to_string();
        self.call(move |client| async move { client.archive_thread(&thread).await })
    }

    fn newest_turn_id(&mut self, external_thread_id: &str) -> Result<Option<String>, engine::ClientError> {
        let thread = external_thread_id.to_string();
        self.call(move |client| async move { client.newest_turn_id(&thread).await })
    }

    fn name_thread(&mut self, external_thread_id: &str, name: &str) -> Result<(), engine::ClientError> {
        let (thread, name) = (external_thread_id.to_string(), name.to_string());
        self.call(move |client| async move { client.name_thread(&thread, &name).await })
    }

    fn holds_background_work(&mut self, external_thread_id: &str) -> Result<bool, engine::ClientError> {
        let thread = external_thread_id.to_string();
        self.call(move |client| async move { client.holds_background_work(&thread).await })
    }

    fn wakes_after_background_work(&mut self, external_thread_id: &str) -> Result<bool, engine::ClientError> {
        let thread = external_thread_id.to_string();
        self.call(move |client| async move { client.wakes_after_background_work(&thread).await })
    }
}

mod codex_context;
pub use codex_context::CodexTurnContext;

/// [`RuntimeClient`] on the Rust Codex client (`codebot_providers::codex::CodexClient`; TS `CodexAppServerClient`).
pub struct CodexRuntimeClient {
    client: codebot_providers::codex::CodexClient,
    blocks: codex_context::TurnBlocks,
    events: Mutex<Option<mpsc::UnboundedReceiver<codebot_providers::codex::Event>>>,
    stopping: Arc<AtomicBool>,
    /// The server requests answered since the stream last looked ([`watch_cancellations`]).
    answered: Arc<Mutex<HashSet<String>>>,
    codex_home: std::path::PathBuf,
    /// The user sends ChatGPT to an address of their own (`modelAddressVariable`).
    own_address: bool,
}

impl CodexRuntimeClient {
    pub fn new(config: codebot_providers::codex::CodexConfig, context: CodexTurnContext) -> Self {
        let codex_home = crate::codex_commands::codex_home(&config.extra_env);
        let own_address = !config.config_overrides.is_empty();
        let (client, events) = codebot_providers::codex::CodexClient::new(config);
        Self {
            client,
            blocks: codex_context::TurnBlocks::new(context),
            events: Mutex::new(Some(events)),
            stopping: Arc::default(),
            answered: Arc::default(),
            codex_home,
            own_address,
        }
    }

    async fn send(&self, method: &str, params: Value, timeout: Option<Duration>) -> Result<Value, ClientFailure> {
        match timeout {
            Some(timeout) => self.client.request_with_timeout(method, params, timeout).await,
            None => self.client.request(method, params).await,
        }
        .map_err(codex_failure)
    }

    async fn with_commands(&self, mut params: Value) -> Value {
        let Some(name) = params.get("input").and_then(crate::codex_commands::first_command) else {
            return params;
        };
        let cwd = params.get("cwd").and_then(Value::as_str).map(str::to_string);
        let home = self.codex_home.clone();
        let read_cwd = cwd.clone();
        let prompts = tokio::task::spawn_blocking(move || crate::codex_commands::prompts(&home, read_cwd.as_deref()))
            .await
            .unwrap_or_default();
        let skills = if crate::codex_commands::needs_skills(&name, &prompts) {
            let request = json!({ "cwds": cwd.iter().collect::<Vec<_>>() });
            match self.send(crate::codex_commands::SKILLS_METHOD, request, Some(Duration::from_secs(5))).await {
                Ok(answer) => crate::codex_commands::skill_rows(&answer).into_iter().map(|(name, _, _)| name).collect(),
                Err(_) => Vec::new(),
            }
        } else {
            Vec::new()
        };
        if let Some(input) = params.get_mut("input") {
            crate::codex_commands::rewrite_input(input, &prompts, &skills);
        }
        params
    }
}

/// The tool requests whose `signal` can still abort (`#toolRequests` of `app-server-client.ts`), in the order they
/// came.
#[derive(Default)]
struct Cancellable {
    waiting: Vec<(String, CancellationToken)>,
}

impl Cancellable {
    /// Sends the cancellation of each waiting request whose token the client cancelled, in the order the requests
    /// came, and forgets the answered ones (an answer ends the wait: `#takeServerRequestId`). False when the stream
    /// is gone.
    fn sweep(&mut self, answered: &Mutex<HashSet<String>>, sender: &mpsc::UnboundedSender<RuntimeEvent>) -> bool {
        let answered = std::mem::take(&mut *lock(answered));
        let mut open = true;
        self.waiting.retain(|(id, token)| {
            if answered.contains(id) {
                return false;
            }
            if !token.is_cancelled() {
                return true;
            }
            let cancelled = RuntimeEvent::RequestCancelled { id: Value::from(id.clone()), provider_stopped_waiting: false };
            open &= sender.send(cancelled).is_ok();
            false
        });
        open
    }

    /// Ends when a waiting request's token is cancelled (never when none waits).
    async fn cancelled(&self) {
        if self.waiting.is_empty() {
            return std::future::pending().await;
        }
        futures_util::future::select_all(self.waiting.iter().map(|(_, token)| Box::pin(token.cancelled()))).await;
    }
}

fn codex_failure(error: codebot_providers::codex::ClientError) -> ClientFailure {
    use codebot_providers::codex::ClientError as Codex;
    use codebot_providers::rpc::RpcError;
    match error {
        Codex::Rpc(RpcError::Timeout { method, .. }) => ClientFailure::Timeout { provider_name: "Codex".into(), method },
        Codex::Rpc(RpcError::Remote { code, message, data }) => ClientFailure::Rpc { code, message, data },
        Codex::Rpc(RpcError::ProcessExit { message, detail }) => ClientFailure::ProcessExit { message, detail },
        Codex::NotRunning(message) => ClientFailure::Stopped(message),
        Codex::SessionBusy => ClientFailure::SessionBusy(Codex::SessionBusy.to_string()),
        Codex::TurnActive(name) => ClientFailure::TurnActive(Codex::TurnActive(name).to_string()),
        other => ClientFailure::Other(other.to_string()),
    }
}

fn record_ok(value: Value) -> Result<(), ClientFailure> {
    if value.is_object() { Ok(()) } else { Err(ClientFailure::Other("Invalid response.".into())) }
}

#[async_trait]
impl RuntimeClient for CodexRuntimeClient {
    fn provider(&self) -> &str {
        "codex"
    }

    fn capabilities(&self) -> Capabilities {
        Capabilities {
            provider: "codex".into(),
            context_compaction: Some(engine::ContextCompaction::Events),
            turn_context: true,
            model_address_variable: self.own_address.then(|| super::drivers::CODEX_ADDRESS_VARIABLE.to_string()),
            ..Capabilities::default()
        }
    }

    fn processes(&self) -> Vec<ClientProcess> {
        ClientProcess::shared(self.client.pid())
    }

    fn running(&self) -> bool {
        self.client.running()
    }

    fn start(&self) -> Result<(), String> {
        if self.client.running() {
            return Ok(());
        }
        self.stopping.store(false, Ordering::SeqCst);
        self.client.start().map_err(|error| error.to_string())
    }

    async fn request(&self, method: &str, params: Value, timeout: Option<Duration>) -> Result<Value, ClientFailure> {
        match method {
            crate::codex_commands::PROMPTS_METHOD => {
                let home = self.codex_home.clone();
                let cwd = params.get("cwd").and_then(Value::as_str).map(str::to_string);
                tokio::task::spawn_blocking(move || crate::codex_commands::prompt_rows(&home, cwd.as_deref()))
                    .await
                    .map_err(|error| ClientFailure::Other(error.to_string()))
            }
            "turn/start" => {
                let mut params = self.with_commands(params).await;
                let sent = self.blocks.start_turn(&mut params);
                let answer = self.send(method, params, timeout).await?;
                if let Some(sent) = sent {
                    sent.answered();
                }
                Ok(answer)
            }
            "turn/steer" => {
                let params = self.with_commands(params).await;
                self.send(method, params, timeout).await
            }
            _ => {
                let answer = self.send(method, params.clone(), timeout).await?;
                self.blocks.answered(method, &params, &answer);
                Ok(answer)
            }
        }
    }

    fn notify(&self, method: &str, params: Option<Value>) {
        let _ = self.client.notify(method, params.unwrap_or_else(|| json!({})));
    }

    fn respond(&self, id: &Value, result: Value) {
        lock(&self.answered).insert(id_text(id));
        let _ = self.client.respond(&id_text(id), result);
    }

    fn respond_error(&self, id: &Value, code: i64, message: &str, _data: Option<Value>) {
        lock(&self.answered).insert(id_text(id));
        let _ = self.client.respond_error(&id_text(id), code, message);
    }

    async fn stop(&self) {
        self.stopping.store(true, Ordering::SeqCst);
        self.blocks.provider_ended();
        self.client.stop().await;
    }

    fn image_input(&self, _external_thread_id: &str) -> bool {
        true
    }

    fn members(&self) -> ClientMembers {
        ClientMembers {
            read_history: true,
            release_thread: true,
            name_thread: true,
            holds_background_work: true,
            archive_thread: true,
            newest_turn_id: true,
            ..ClientMembers::default()
        }
    }

    /// The client's events, with the aborts of the `item/tool/call` signals in their place: the client cancels a
    /// request's token before it sends the event that follows the abort (`turn/completed`), so each event goes out
    /// after the cancellations that came before it; a cancellation with no event after it goes out when it comes.
    fn take_events(&self) -> Option<mpsc::UnboundedReceiver<RuntimeEvent>> {
        let mut source = lock(&self.events).take()?;
        let stopping = Arc::clone(&self.stopping);
        let answered = Arc::clone(&self.answered);
        let blocks = self.blocks.clone();
        let (sender, receiver) = mpsc::unbounded_channel();
        tokio::spawn(async move {
            use codebot_providers::codex::Event;
            let mut cancellable = Cancellable::default();
            loop {
                let event = tokio::select! {
                    event = source.recv() => event,
                    () = cancellable.cancelled() => {
                        if cancellable.sweep(&answered, &sender) {
                            continue;
                        }
                        break;
                    }
                };
                let Some(event) = event else { break };
                if !cancellable.sweep(&answered, &sender) {
                    break;
                }
                let mapped = match event {
                    Event::Notification { method, mut params } => {
                        blocks.observe(&method, &mut params);
                        RuntimeEvent::Notification { method, params }
                    }
                    Event::Request { id, method, params, cancel } => {
                        if let Some(token) = cancel {
                            if token.is_cancelled() {
                                // `if (request.signal?.aborted) return;`: the abort comes before the request.
                                let cancelled = RuntimeEvent::RequestCancelled {
                                    id: Value::from(id.clone()),
                                    provider_stopped_waiting: false,
                                };
                                if sender.send(cancelled).is_err() {
                                    break;
                                }
                            } else {
                                cancellable.waiting.push((id.clone(), token));
                            }
                        }
                        RuntimeEvent::Request { id: Value::from(id), method, params }
                    }
                    Event::Diagnostic(message) => {
                        RuntimeEvent::Diagnostic { message, during_stop: stopping.load(Ordering::SeqCst), stderr: true }
                    }
                    Event::Exit { message, detail } => {
                        blocks.provider_ended();
                        RuntimeEvent::Exit { message, detail, process_exit: true }
                    }
                };
                if sender.send(mapped).is_err() {
                    break;
                }
            }
            cancellable.sweep(&answered, &sender);
        });
        Some(receiver)
    }

    async fn release_thread(&self, thread_id: &str, resumes: bool) -> Result<(), ClientFailure> {
        if !resumes {
            self.blocks.forget(thread_id);
        }
        self.client.release_thread(thread_id).await.map_err(codex_failure)
    }

    async fn archive_thread(&self, thread_id: &str) -> Result<(), ClientFailure> {
        self.client.archive_thread(thread_id).await.map_err(codex_failure)?;
        self.blocks.forget(thread_id);
        Ok(())
    }

    async fn newest_turn_id(&self, thread_id: &str) -> Result<Option<String>, ClientFailure> {
        let page = self
            .request(
                "thread/turns/list",
                json!({ "threadId": thread_id, "limit": 1, "sortDirection": "desc", "itemsView": "notLoaded" }),
                None,
            )
            .await?;
        let data = page
            .get("data")
            .and_then(Value::as_array)
            .ok_or_else(|| ClientFailure::Other("Invalid Codex turn history page.".into()))?;
        Ok(data.first().and_then(|turn| turn.get("id")).and_then(Value::as_str).map(String::from))
    }

    async fn name_thread(&self, thread_id: &str, name: &str) -> Result<(), ClientFailure> {
        if !self.client.running() {
            return Ok(());
        }
        record_ok(self.request("thread/name/set", json!({ "threadId": thread_id, "name": name }), None).await?)
    }

    async fn holds_background_work(&self, thread_id: &str) -> Result<bool, ClientFailure> {
        self.client.holds_background_work(thread_id).await.map_err(codex_failure)
    }

    async fn replace_for_next_turn(&self, thread_ids: &[String]) -> bool {
        self.client.replace_for_next_turn(thread_ids).await
    }

    /// `CodexAppServerClient.readHistory`.
    async fn read_history(&self, request: Value) -> Result<Value, ClientFailure> {
        let mut fragments = Vec::new();
        self.consume_history(request, &mut |fragment| {
            fragments.push(fragment);
            true
        })
        .await?;
        Ok(Value::Array(fragments))
    }

    async fn consume_history(
        &self,
        request: Value,
        consume: &mut (dyn FnMut(Value) -> bool + Send),
    ) -> Result<(), ClientFailure> {
        let thread_id = request.get("threadId").and_then(Value::as_str).unwrap_or_default().to_string();
        let with_items = request.get("items").and_then(Value::as_str) != Some("none");
        let mut take = |fragment: codebot_providers::codex::HistoryFragment| consume(history_fragment(fragment));
        self.client
            .read_history(&thread_id, with_items, &codebot_providers::codex::is_turn_context_block, &mut take)
            .await
            .map_err(history_failure)
    }
}

/// `toHistoryFragment(turn, items, complete, itemOffset)`.
fn history_fragment(fragment: codebot_providers::codex::HistoryFragment) -> Value {
    let mut record = serde_json::Map::new();
    record.insert("turnId".into(), json!(fragment.turn_id));
    if let Some(status) = fragment.status {
        record.insert("status".into(), json!(status));
    }
    if let Some(started_at) = fragment.started_at {
        record.insert("startedAt".into(), json!(started_at));
    }
    if let Some(offset) = fragment.item_offset {
        record.insert("itemOffset".into(), json!(offset));
    }
    record.insert("items".into(), Value::Array(fragment.items));
    record.insert("complete".into(), json!(fragment.complete));
    Value::Object(record)
}

/// The text of the Rust JSON-RPC peer when a line was over its limit (`codebot_providers::rpc`).
const LINE_TOO_LONG_TEXT: &str = "A provider message was larger than ";

/// A `readHistory` failure: a history that Codex cannot give (`LineTooLongError`, `isCodexMissingRollout`) carries
/// [`UNREADABLE_HISTORY`], with the text of the TS error.
fn history_failure(error: codebot_providers::codex::ClientError) -> ClientFailure {
    use codebot_providers::codex::ClientError as Codex;
    use codebot_providers::rpc::{LINE_LIMIT_BYTES, RpcError};
    match &error {
        Codex::Rpc(RpcError::Closed(reason) | RpcError::ProcessExit { message: reason, .. })
            if reason.starts_with(LINE_TOO_LONG_TEXT) =>
        {
            let limit = (LINE_LIMIT_BYTES / (1024 * 1024)) as f64;
            let text = crate::texts::text_with(
                "error.provider.messageTooLarge",
                &[("provider", crate::texts::Param::Text("Codex")), ("limit", crate::texts::Param::Number(limit))],
            );
            ClientFailure::Other(format!("{UNREADABLE_HISTORY} {text}"))
        }
        Codex::Rpc(RpcError::Remote { code, message, .. })
            if codebot_runtime::provider_errors::is_codex_missing_rollout(
                &json!({ "kind": "AppServerError", "code": code, "message": message }),
            ) =>
        {
            ClientFailure::Other(format!("{UNREADABLE_HISTORY} {message}"))
        }
        _ => codex_failure(error),
    }
}

fn id_text(id: &Value) -> String {
    match id {
        Value::String(text) => text.clone(),
        other => other.to_string(),
    }
}

/// A scripted client for tests (no process): it answers requests from a script, and the test sends its events.
pub mod fake {
    use super::*;

    pub type Answer = Box<dyn Fn(&str, &Value) -> Option<Result<Value, ClientFailure>> + Send + Sync>;

    pub struct FakeClient {
        pub provider: String,
        pub answer: Answer,
        pub calls: Mutex<Vec<(String, Value, Option<u64>)>>,
        pub notes: Mutex<Vec<String>>,
        running: AtomicBool,
        sender: mpsc::UnboundedSender<RuntimeEvent>,
        receiver: Mutex<Option<mpsc::UnboundedReceiver<RuntimeEvent>>>,
    }

    impl FakeClient {
        pub fn new(provider: &str, answer: Answer) -> Arc<Self> {
            let (sender, receiver) = mpsc::unbounded_channel();
            Arc::new(Self {
                provider: provider.to_string(),
                answer,
                calls: Mutex::default(),
                notes: Mutex::default(),
                running: AtomicBool::default(),
                sender,
                receiver: Mutex::new(Some(receiver)),
            })
        }

        pub fn send(&self, event: RuntimeEvent) {
            if matches!(event, RuntimeEvent::Exit { .. }) {
                self.running.store(false, Ordering::SeqCst);
            }
            let _ = self.sender.send(event);
        }

        pub fn methods(&self) -> Vec<String> {
            lock(&self.calls).iter().map(|(method, _, _)| method.clone()).collect()
        }

        pub fn notes(&self) -> Vec<String> {
            lock(&self.notes).clone()
        }
    }

    #[async_trait]
    impl RuntimeClient for FakeClient {
        fn provider(&self) -> &str {
            &self.provider
        }
        fn capabilities(&self) -> Capabilities {
            Capabilities { provider: self.provider.clone(), ..Capabilities::default() }
        }
        fn running(&self) -> bool {
            self.running.load(Ordering::SeqCst)
        }
        fn start(&self) -> Result<(), String> {
            lock(&self.notes).push("start".into());
            self.running.store(true, Ordering::SeqCst);
            Ok(())
        }
        async fn request(&self, method: &str, params: Value, timeout: Option<Duration>) -> Result<Value, ClientFailure> {
            lock(&self.calls).push((method.to_string(), params.clone(), timeout.map(|t| t.as_millis() as u64)));
            match (self.answer)(method, &params) {
                Some(answer) => answer,
                None => {
                    tokio::time::sleep(timeout.unwrap_or(Duration::from_secs(30))).await;
                    Err(ClientFailure::Timeout { provider_name: self.provider.clone(), method: method.to_string() })
                }
            }
        }
        fn notify(&self, method: &str, _params: Option<Value>) {
            lock(&self.notes).push(format!("notify {method}"));
        }
        fn respond(&self, _id: &Value, _result: Value) {}
        fn respond_error(&self, _id: &Value, _code: i64, _message: &str, _data: Option<Value>) {}
        async fn stop(&self) {
            lock(&self.notes).push("stop".into());
            self.running.store(false, Ordering::SeqCst);
        }
        fn take_events(&self) -> Option<mpsc::UnboundedReceiver<RuntimeEvent>> {
            lock(&self.receiver).take()
        }
    }
}
