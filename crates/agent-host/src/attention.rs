//! Prompts, approvals, browser secret requests and browser takeovers: the `AttentionRegistry` of `AgentService`
//! (`src/backend/agent/attention-registry.ts`, ported as `codebot_runtime::attention_approvals::registry`) and its
//! channels `agent:respond-to-prompt`, `agent:respond-to-approval`, `agent:read-pending-approval`,
//! `agent:list-pending-prompts`, `agent:respond-to-browser-secret` and `agent:respond-to-browser-takeover`.
//!
//! The registry is a synchronous state machine over its ports ([`ports::HostPorts`]). Every use is one *step*
//! ([`step`]), on the agent thread:
//! 1. The registry clock moves to now, and the timers that are due fire (`setTimeout` of the TS: the detach of a
//!    prompt, the end of an unanswered question, the release of a takeover), in due order.
//! 2. The operation runs.
//! 3. The registry is free again. Then the events of the step go out, in order ([`ports::flush`]); the takeover calls
//!    that ended get their results ([`RegistryAttention`]); the tool approvals that were decided wake their callers
//!    ([`await_tool_answer`]); and a timer task is set for the next due timer.
//!
//! A step never runs inside another step: the registry is borrowed while a step runs, so a nested step fails with
//! [`REENTERED`] (the TS registry is re-entrant, but no TS path calls back into it from inside its own step).
//!
//! The server requests of the providers (RT-WIRE3's dispatch of `CodeBotToolRouter.handle`) use the functions with the
//! TS names ([`surface_approval`], [`surface_prompt`], ... [`cancel_request`]); the browser tools use [`browser`] (the
//! `BrowserAttention` of RT-NET: takeovers, Vault requests and card fills). The turn engine's ports are
//! [`register_ports`].
//!
//! Owner: AGENT-ATTN. Each channel is added to [`METHODS`] when its handler is registered here (the Tauri shell passes
//! only these names to the core).
mod cards;
mod inputs;
pub mod ports;
pub mod vault;

use crate::error::{AgentError, AgentResult};
use crate::host::AgentHost;
use crate::ports::SharedClient;
use crate::request::scoped_payload;
use codebot_bridge::server::Registry;
use codebot_runtime::agent_client::{RequestId, ServerRequest};
use codebot_runtime::attention_approvals::registry::{
    AttentionOptions, AttentionPorts, AttentionRegistry, PortError, PromptResponder, SurfacedUiBlock,
};
use codebot_runtime::attention_approvals::takeovers::SecretWork;
use codebot_runtime::attention_approvals::{ApprovalFailure, AwaitOptions, Decision, ToolAnswer};
use codebot_runtime::tools::net::BoxFuture;
use codebot_runtime::tools::net::browser::attention::{AttentionCell, CardFills, RegistryAttention};
use serde_json::{Map, Value, json};
use std::cell::Cell;
use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError, Weak};
use tokio::sync::oneshot;

pub use inputs::{
    ApprovalResponse, PromptResponse, ReadPendingApproval, TakeoverResponse, parse_approval_response,
    parse_browser_takeover_response, parse_local_browser_secret_response, parse_prompt_response,
    parse_read_pending_approval, request_key,
};

pub const RESPOND_TO_PROMPT: &str = "agent:respond-to-prompt";
pub const RESPOND_TO_APPROVAL: &str = "agent:respond-to-approval";
pub const READ_PENDING_APPROVAL: &str = "agent:read-pending-approval";
pub const LIST_PENDING_PROMPTS: &str = "agent:list-pending-prompts";
pub const RESPOND_TO_BROWSER_SECRET: &str = "agent:respond-to-browser-secret";
pub const RESPOND_TO_BROWSER_TAKEOVER: &str = "agent:respond-to-browser-takeover";

pub const METHODS: &[&str] = &[
    RESPOND_TO_PROMPT,
    RESPOND_TO_APPROVAL,
    READ_PENDING_APPROVAL,
    LIST_PENDING_PROMPTS,
    RESPOND_TO_BROWSER_SECRET,
    RESPOND_TO_BROWSER_TAKEOVER,
];

/// `PENDING_PROMPTS_LIMIT`.
const PENDING_PROMPTS_LIMIT: usize = 200;
/// `PENDING_PROMPTS_BYTES_LIMIT` (`AGENT_RUNTIME_SNAPSHOT_BYTES_LIMIT`).
const PENDING_PROMPTS_BYTES_LIMIT: usize = 256 * 1024;

/// The error of a step inside a step.
pub const REENTERED: &str = "The attention registry is already in use.";

/// The registry clock (`Date.now()`).
enum Clock {
    /// The wall clock at the start, moved on by a monotonic clock (timers do not jump with the system time).
    System { epoch_ms: f64, start: std::time::Instant },
    /// A clock that only tests move ([`Attention::use_manual_clock`]); no timer task is set.
    Manual(f64),
}

impl Clock {
    fn system() -> Self {
        let epoch_ms = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0.0, |elapsed| elapsed.as_secs_f64() * 1000.0)
            .floor();
        Self::System { epoch_ms, start: std::time::Instant::now() }
    }

    fn now_ms(&self) -> f64 {
        match self {
            Self::System { epoch_ms, start } => (epoch_ms + start.elapsed().as_secs_f64() * 1000.0).floor(),
            Self::Manual(now) => *now,
        }
    }
}

thread_local! {
    /// True while this thread runs a step.
    static IN_STEP: Cell<bool> = const { Cell::new(false) };
}

/// Marks this thread as in a step until it is dropped.
struct StepMark;

impl StepMark {
    fn enter() -> Option<Self> {
        IN_STEP.with(|in_step| (!in_step.replace(true)).then_some(Self))
    }
}

impl Drop for StepMark {
    fn drop(&mut self) {
        IN_STEP.with(|in_step| in_step.set(false));
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The attention state of the host (`#attention` of `AgentService`).
pub struct Attention {
    registry: Mutex<AttentionRegistry>,
    /// The held card fill approvals of the browser tools (shared with [`RegistryAttention`]).
    fills: CardFills,
    /// The `BrowserAttention` of the browser tools (made at its first use).
    browser: OnceLock<Arc<RegistryAttention>>,
    /// The Vault and the password managers of the app (none until the app gives them).
    vault: std::sync::RwLock<Option<Arc<dyn vault::AgentVault>>>,
    /// The callers that wait for a tool approval, by the JSON text of its request id.
    waiters: Mutex<HashMap<String, oneshot::Sender<Decision>>>,
    secret_waiters: Mutex<HashMap<u64, oneshot::Sender<Result<(), ApprovalFailure>>>>,
    /// When the timer task that is set will run (registry clock).
    wake: Mutex<Option<f64>>,
    clock: Mutex<Clock>,
}

impl Default for Attention {
    fn default() -> Self {
        Self::with_options(AttentionOptions { has_api_keys: true, can_prepare_secret: true, ..AttentionOptions::default() })
    }
}

impl Attention {
    /// The Vault and the password managers of the app.
    pub fn vault(&self) -> Option<Arc<dyn vault::AgentVault>> {
        self.vault.read().unwrap_or_else(PoisonError::into_inner).clone()
    }

    /// Gives the registry the Vault (`vaultItems`) and the password managers (`passwordVault`) of the app.
    pub fn set_vault(&self, vault: Option<Arc<dyn vault::AgentVault>>) {
        let given = vault.is_some();
        *self.vault.write().unwrap_or_else(PoisonError::into_inner) = vault;
        let mut registry = lock(&self.registry);
        let options = registry.options_mut();
        options.has_vault_items = given;
        options.has_password_vault = given;
    }

    /// The options of the app: no API keys, no Vault, no password manager and no secure browser input until their
    /// owners give them (the TS `AgentService` without `agentApiKeys`, `vaultItems`, `passwordVault`).
    pub fn with_options(options: AttentionOptions) -> Self {
        let clock = Clock::system();
        let mut registry = AttentionRegistry::new(options);
        registry.set_now(clock.now_ms());
        Self {
            registry: Mutex::new(registry),
            fills: CardFills::default(),
            browser: OnceLock::new(),
            vault: std::sync::RwLock::new(None),
            waiters: Mutex::default(),
            secret_waiters: Mutex::default(),
            wake: Mutex::default(),
            clock: Mutex::new(clock),
        }
    }

    /// Tests: the registry clock stays at `now_ms` until [`Attention::set_now`]; no timer task is set ([`tick`] fires
    /// the due timers).
    pub fn use_manual_clock(&self, now_ms: f64) {
        *lock(&self.clock) = Clock::Manual(now_ms);
        lock(&self.registry).set_now(now_ms);
    }

    /// Tests: moves the manual clock (the timers fire at the next step).
    pub fn set_now(&self, now_ms: f64) {
        let mut clock = lock(&self.clock);
        if let Clock::Manual(now) = &mut *clock {
            *now = now_ms;
        }
    }

    fn now_ms(&self) -> f64 {
        lock(&self.clock).now_ms()
    }

    fn manual(&self) -> bool {
        matches!(*lock(&self.clock), Clock::Manual(_))
    }

    /// Wakes the callers of the decided tool approvals. A decision with no caller (a card fill approval, or a caller
    /// that went away) is dropped.
    fn deliver_decisions(&self, decisions: Vec<Decision>) {
        if decisions.is_empty() {
            return;
        }
        let mut waiters = lock(&self.waiters);
        for decision in decisions {
            if let Some(waiter) = waiters.remove(&decision.request_id.to_string()) {
                let _ = waiter.send(decision);
            }
        }
    }

    /// Sets a timer task for `due` when no earlier one is set.
    fn schedule(&self, host: &Arc<AgentHost>, due: Option<f64>) {
        let Some(due) = due else { return };
        if self.manual() {
            return;
        }
        {
            let mut wake = lock(&self.wake);
            if wake.is_some_and(|set| set <= due) {
                return;
            }
            *wake = Some(due);
        }
        let delay_ms = (due - self.now_ms()).max(0.0).ceil();
        let weak = Arc::downgrade(host);
        let spawned = host.spawn(move |host| {
            drop(host);
            async move {
                tokio::time::sleep(std::time::Duration::from_millis(delay_ms as u64)).await;
                let Some(host) = weak.upgrade() else { return };
                {
                    let mut wake = lock(&host.attention().wake);
                    if *wake == Some(due) {
                        *wake = None;
                    }
                }
                if let Err(error) = step_at(&host, Some(due), |_, _| ()) {
                    tracing::warn!(error = %error.message, "The attention timers could not run.");
                }
            }
        });
        if !spawned {
            let mut wake = lock(&self.wake);
            if *wake == Some(due) {
                *wake = None;
            }
        }
    }
}

/// One step of the registry (see the module docs). Call it on the agent thread, never inside another step.
pub fn step<R>(
    host: &Arc<AgentHost>,
    f: impl FnOnce(&mut AttentionRegistry, &mut dyn AttentionPorts) -> R,
) -> AgentResult<R> {
    step_at(host, None, f)
}

/// [`step`] with the clock at least at `due` (a timer task: `setTimeout` never fires early).
fn step_at<R>(
    host: &Arc<AgentHost>,
    due: Option<f64>,
    f: impl FnOnce(&mut AttentionRegistry, &mut dyn AttentionPorts) -> R,
) -> AgentResult<R> {
    let Some(mark) = StepMark::enter() else {
        tracing::warn!("An attention step was asked for inside another step.");
        return Err(AgentError::new(REENTERED));
    };
    let attention = host.attention();
    let mut effects = ports::Effects::default();
    let (out, ended, decisions, next_due, secret_work) = {
        let mut registry = lock(&attention.registry);
        let mut host_ports = ports::HostPorts::new(host, &attention.fills, &mut effects);
        host_ports.defer_secret_work(!attention.manual());
        let now = due.map_or_else(|| attention.now_ms(), |due| attention.now_ms().max(due));
        registry.advance_to(&mut host_ports, now);
        let out = f(&mut registry, &mut host_ports);
        (out, registry.take_takeover_results(), registry.take_decisions(), registry.next_due(), registry.take_secret_work())
    };
    drop(mark);
    ports::flush(host, effects);
    if !ended.is_empty() {
        browser(host).deliver_takeover_results(ended);
    }
    attention.deliver_decisions(decisions);
    attention.schedule(host, next_due);
    for (id, work) in secret_work {
        run_secret_work(host, id, work);
    }
    Ok(out)
}

fn run_secret_work(host: &Arc<AgentHost>, id: u64, work: SecretWork) {
    let mut worker = ports::SecretWorker::new(host);
    let weak = Arc::downgrade(host);
    let started = host.spawn(move |host| {
        drop(host);
        async move {
            let done = tokio::task::spawn_blocking(move || work.run(&mut worker)).await.ok();
            let Some(host) = weak.upgrade() else { return };
            let finished = step(&host, |registry, ports| registry.finish_secret_work(ports, id, done));
            let waiter = lock(&host.attention().secret_waiters).remove(&id);
            if let (Some(waiter), Ok(finished)) = (waiter, finished) {
                let _ = waiter.send(finished);
            }
        }
    });
    if !started {
        lock(&host.attention().secret_waiters).remove(&id);
        tracing::warn!("The secure input could not start.");
    }
}

/// Fires the due timers (a step with no operation).
pub fn tick(host: &Arc<AgentHost>) -> AgentResult<()> {
    step(host, |_, _| ())
}

/// The registry of a host for the browser tools ([`AttentionCell`]).
struct HostCell(Weak<AgentHost>);

impl AttentionCell for HostCell {
    fn with_registry(&self, f: &mut dyn FnMut(&mut AttentionRegistry, &mut dyn AttentionPorts)) {
        let Some(host) = self.0.upgrade() else { return };
        // A refused step leaves `f` unrun: the browser tools then fail as with no registry.
        let _ = step(&host, |registry, ports| f(registry, ports));
    }

    fn logins_for(&self, origin: String, agent_id: Option<String>) -> Option<BoxFuture<'static, Result<Option<Vec<Value>>, PortError>>> {
        let vault = self.0.upgrade()?.attention().vault()?;
        Some(Box::pin(async move {
            let read = tokio::task::spawn_blocking(move || vault.logins_for(&origin, agent_id.as_deref())).await;
            read.unwrap_or_else(|_| Err(PortError::plain("The password manager did not answer.")))
        }))
    }
}

/// The `BrowserAttention` of the browser tools: `surfaceBrowserTakeover`, `browserTakeoverBlocks`,
/// `requestVaultItem`, `listVaultLogins`, `listVaultItems`, `saveVaultItem`, `deleteVaultItem`, the card fills
/// (`card_vault`) and the abort of a request (`abort_request`). Clients are named by [`client_id`].
pub fn browser(host: &Arc<AgentHost>) -> Arc<RegistryAttention> {
    let attention = host.attention();
    Arc::clone(attention.browser.get_or_init(|| {
        let cell: Arc<dyn AttentionCell> = Arc::new(HostCell(Arc::downgrade(host)));
        let cards = Arc::new(cards::HostCards(Arc::downgrade(host)));
        Arc::new(RegistryAttention::new(cell, Some(cards), attention.fills.clone()))
    }))
}

/// The name of a client in the registry (its id among the clients of the engines' ports).
pub fn client_id(host: &Arc<AgentHost>, client: &SharedClient) -> String {
    let encoded = host.ports().encode_client(client, "", false);
    encoded.get("$client").and_then(Value::as_str).unwrap_or_default().to_string()
}

/// A request id as JSON (`string | number`).
pub fn request_id_json(id: &RequestId) -> Value {
    match id {
        RequestId::Str(text) => Value::String(text.clone()),
        RequestId::Num(number) => Value::from(*number),
    }
}

/// `AppServerRequest` as the registry reads it: `{ method, id, params, detachAfterMs?, subagent?, answerBeforeMs? }`.
pub fn request_json(request: &ServerRequest) -> Value {
    let mut object = Map::new();
    object.insert("method".into(), json!(request.method));
    object.insert("id".into(), request_id_json(&request.id));
    object.insert("params".into(), request.params.clone());
    if let Some(ms) = request.detach_after_ms {
        object.insert("detachAfterMs".into(), json!(ms));
    }
    if request.subagent {
        object.insert("subagent".into(), json!(true));
    }
    if let Some(ms) = request.answer_before_ms {
        object.insert("answerBeforeMs".into(), json!(ms));
    }
    Value::Object(object)
}

/// The error of a failed registry operation: the TS throws a plain `Error` (`InactiveAttentionRequest`,
/// `ForbiddenAttentionAnswer` and `new Error(...)` keep the name `Error`), and `runCauseEffect` throws that cause.
pub fn failure_error(failure: &ApprovalFailure) -> AgentError {
    AgentError::new(failure.message())
}

/// A synchronous `surface*` of the TS: an error is the text of what the TS threw.
fn surface(
    host: &Arc<AgentHost>,
    client: &SharedClient,
    request: &ServerRequest,
    run: impl FnOnce(&mut AttentionRegistry, &mut dyn AttentionPorts, &str, &Value) -> Result<(), String>,
) -> Result<(), String> {
    let client = client_id(host, client);
    let request = request_json(request);
    step(host, |registry, ports| run(registry, ports, &client, &request)).map_err(|error| error.message)?
}

/// `surfaceApproval(client, request, kind)`.
pub fn surface_approval(
    host: &Arc<AgentHost>,
    client: &SharedClient,
    request: &ServerRequest,
    kind: &str,
) -> Result<(), String> {
    surface(host, client, request, |registry, ports, client, request| {
        registry.surface_approval(ports, client, request, kind)
    })
}

/// `surfaceLegacyApproval(client, request)`.
pub fn surface_legacy_approval(host: &Arc<AgentHost>, client: &SharedClient, request: &ServerRequest) -> Result<(), String> {
    surface(host, client, request, |registry, ports, client, request| {
        registry.surface_legacy_approval(ports, client, request)
    })
}

/// `surfacePrompt(client, request)`.
pub fn surface_prompt(host: &Arc<AgentHost>, client: &SharedClient, request: &ServerRequest) -> Result<(), String> {
    surface(host, client, request, |registry, ports, client, request| registry.surface_prompt(ports, client, request))
}

/// `surfaceMcpElicitation(client, request)`.
pub fn surface_mcp_elicitation(
    host: &Arc<AgentHost>,
    client: &SharedClient,
    request: &ServerRequest,
) -> Result<(), String> {
    surface(host, client, request, |registry, ports, client, request| {
        registry.surface_mcp_elicitation(ports, client, request)
    })
}

/// `surfaceDynamicPrompt(client, request)`.
pub fn surface_dynamic_prompt(
    host: &Arc<AgentHost>,
    client: &SharedClient,
    request: &ServerRequest,
) -> Result<(), String> {
    surface(host, client, request, |registry, ports, client, request| {
        registry.surface_dynamic_prompt(ports, client, request)
    })
}

/// A `SurfacedUiBlock` from its JSON: `{ blockId, spec, apiKey?: { name, vault? }, vault?: { kind }, location?: true }`.
pub fn ui_block(value: &Value) -> SurfacedUiBlock {
    let text = |value: &Value| value.as_str().unwrap_or_default().to_string();
    SurfacedUiBlock {
        block_id: text(&value["blockId"]),
        spec: value.get("spec").cloned().unwrap_or(Value::Null),
        api_key: value
            .get("apiKey")
            .filter(|key| key.is_object())
            .map(|key| (text(&key["name"]), key["vault"].as_bool() == Some(true))),
        vault_kind: value.get("vault").filter(|vault| vault.is_object()).map(|vault| text(&vault["kind"])),
        location: value["location"].as_bool() == Some(true),
    }
}

/// `surfaceUiBlock(client, request, block, autoAnswer?)`: `block` as [`ui_block`] reads it, `auto_answer` is
/// `{ actionId, afterMs }`.
pub fn surface_ui_block(
    host: &Arc<AgentHost>,
    client: &SharedClient,
    request: &ServerRequest,
    block: &Value,
    auto_answer: Option<&Value>,
) -> Result<(), String> {
    let block = ui_block(block);
    let auto_answer = auto_answer.map(|answer| {
        (answer["actionId"].as_str().unwrap_or_default().to_string(), answer["afterMs"].as_f64().unwrap_or(0.0))
    });
    surface(host, client, request, |registry, ports, client, request| {
        let auto_answer = auto_answer.as_ref().map(|(action, after)| (action.as_str(), *after));
        registry.surface_ui_block(ports, client, request, block, auto_answer)
    })
}

/// `waitsFor(agentId)`: what the agent waits for (`approval`, `answer`, `browser`).
pub fn waits_for(host: &Arc<AgentHost>, agent_id: &str) -> AgentResult<Vec<&'static str>> {
    step(host, |registry, _| registry.waits_for(agent_id))
}

/// `cancelRequest(client, requestId, providerStoppedWaiting)` (a request with a running call that holds a cancel token
/// uses [`RegistryAttention::abort_request`] of [`browser`] instead: it cancels the token in the same step).
pub fn cancel_request(
    host: &Arc<AgentHost>,
    client: &SharedClient,
    request_id: &RequestId,
    provider_stopped_waiting: bool,
) -> AgentResult<()> {
    let client = client_id(host, client);
    let request_id = request_id_json(request_id);
    step(host, |registry, ports| registry.cancel_request(ports, &client, &request_id, provider_stopped_waiting))
}

/// `#awaitToolAnswer(client, request, approval, options)`: `request` is `{ id, params }`, `aborted` is
/// `request.signal?.aborted`. The decision comes when the owner answers (or the request is cancelled). A wait whose
/// approval is replaced by a new one with the same request id never ends, as the TS `Deferred` of the replaced
/// approval is never done; drop the future to stop waiting.
pub async fn await_tool_answer(
    host: &Arc<AgentHost>,
    client: &SharedClient,
    request: &Value,
    aborted: bool,
    approval: &Value,
    options: AwaitOptions,
) -> AgentResult<Decision> {
    let client = client_id(host, client);
    let attention = host.attention();
    let waiting = step(host, |registry, ports| {
        match registry.await_tool_answer(ports, &client, request, aborted, approval, options) {
            ToolAnswer::Decided(decision) => Ok(decision),
            ToolAnswer::Waiting => {
                let (sender, receiver) = oneshot::channel();
                lock(&attention.waiters).insert(request["id"].to_string(), sender);
                Err(receiver)
            }
        }
    })?;
    match waiting {
        Ok(decision) => Ok(decision),
        Err(receiver) => match receiver.await {
            Ok(decision) => Ok(decision),
            Err(_) => std::future::pending().await,
        },
    }
}

/// `awaitToolApproval(client, request, approval, { alwaysAsk, ownerOnly })`: the decision.
pub async fn await_tool_approval(
    host: &Arc<AgentHost>,
    client: &SharedClient,
    request: &Value,
    aborted: bool,
    approval: &Value,
    always_ask: bool,
    owner_only: bool,
) -> AgentResult<String> {
    let options = AwaitOptions { always_ask, owner_only, needs_phone: false };
    Ok(await_tool_answer(host, client, request, aborted, approval, options).await?.decision)
}

/// `awaitPhoneFeedbackApproval(client, request, approval)`: the decision and the phone of a phone answer.
pub async fn await_phone_feedback_approval(
    host: &Arc<AgentHost>,
    client: &SharedClient,
    request: &Value,
    aborted: bool,
    approval: &Value,
) -> AgentResult<Decision> {
    let options = AwaitOptions { always_ask: false, owner_only: true, needs_phone: true };
    await_tool_answer(host, client, request, aborted, approval, options).await
}

/// `pendingPromptsWithinLimits(prompts)`: the first 200, while their JSON stays within 256 KiB.
pub fn pending_prompts_within_limits(prompts: Vec<Value>) -> Vec<Value> {
    let mut kept = Vec::new();
    let mut bytes = 0usize;
    for prompt in prompts.into_iter().take(PENDING_PROMPTS_LIMIT) {
        bytes += serde_json::to_string(&prompt).map_or(0, |text| text.len());
        if bytes > PENDING_PROMPTS_BYTES_LIMIT {
            break;
        }
        kept.push(prompt);
    }
    kept
}

/// `service.respondToPrompt(parsed, { sender?, privileged: true })` of the local handler.
pub async fn respond_to_prompt(host: &Arc<AgentHost>, input: &PromptResponse) -> AgentResult<()> {
    let sender = host.services().host().conversation_sender().await;
    answer_prompt(host, input, &PromptResponder { sender, privileged: true, automatic: false })
}

fn answer_prompt(host: &Arc<AgentHost>, input: &PromptResponse, responder: &PromptResponder) -> AgentResult<()> {
    let turn = step(host, |registry, _| registry.turn_for_prompt(&input.request_id))?;
    step(host, |registry, ports| registry.respond_to_prompt(ports, &input.request_id, &input.answers, Some(responder)))?
        .map_err(|failure| failure_error(&failure))?;
    if let Some((agent_id, turn_id)) = turn {
        crate::plan_mode::card_answered(host, &agent_id, &turn_id, &input.answers);
    }
    Ok(())
}

/// `service.respondToPrompt(parsed, { sender?, privileged })` of a Team API member (`route-agents.ts`).
pub fn respond_to_prompt_as(
    host: &Arc<AgentHost>,
    input: &PromptResponse,
    sender: Option<Value>,
    privileged: bool,
) -> AgentResult<()> {
    answer_prompt(host, input, &PromptResponder { sender, privileged, automatic: false })
}

/// `service.respondToApproval(parsed, { owner })` of a Team API member (`route-agents.ts`).
pub fn respond_to_approval_as(host: &Arc<AgentHost>, input: &ApprovalResponse, owner: bool) -> AgentResult<()> {
    let responder = codebot_runtime::attention_approvals::Responder { owner, phone: None };
    step(host, |registry, ports| registry.respond_to_approval(ports, &input.request_id, &input.decision, Some(&responder)))?
        .map_err(|failure| failure_error(&failure))
}

/// `service.agentIdForRequest(requestId)`.
pub fn agent_id_for_request(host: &Arc<AgentHost>, request_id: &Value) -> Option<String> {
    step(host, |registry, _| registry.agent_id_for_request(request_id)).ok().flatten()
}

pub fn thread_id_for_request(host: &Arc<AgentHost>, request_id: &Value) -> AgentResult<Option<String>> {
    step(host, |registry, _| registry.thread_id_for_request(request_id))
}

/// `service.respondToApproval(parsed)` of the local handler (no responder).
pub fn respond_to_approval(host: &Arc<AgentHost>, input: &ApprovalResponse) -> AgentResult<()> {
    step(host, |registry, ports| registry.respond_to_approval(ports, &input.request_id, &input.decision, None))?
        .map_err(|failure| failure_error(&failure))
}

/// `service.respondToApproval({ requestId, decision: "accept" }, { owner, phone })`: the phone feedback approval of a
/// Team API client (`route-phone-feedback.ts`).
pub fn accept_with_phone(host: &Arc<AgentHost>, request_id: &Value, owner: bool, phone: Value) -> AgentResult<()> {
    let responder = codebot_runtime::attention_approvals::Responder { owner, phone: Some(phone) };
    step(host, |registry, ports| registry.respond_to_approval(ports, request_id, "accept", Some(&responder)))?
        .map_err(|failure| failure_error(&failure))
}

/// `service.pendingApproval(requestId)`, when it is an approval of `agentId` (else null).
pub fn read_pending_approval(host: &Arc<AgentHost>, input: &ReadPendingApproval) -> AgentResult<Value> {
    let approval = step(host, |registry, _| registry.pending_approval(&input.request_id))?;
    Ok(approval
        .filter(|approval| approval.get("agentId").and_then(Value::as_str) == Some(input.agent_id.as_str()))
        .unwrap_or(Value::Null))
}

/// `pendingPromptsWithinLimits(service.pendingPrompts())`.
pub fn list_pending_prompts(host: &Arc<AgentHost>) -> AgentResult<Value> {
    let prompts = step(host, |registry, _| registry.pending_prompts())?;
    Ok(Value::Array(pending_prompts_within_limits(prompts)))
}

/// `AgentService.attentionThreadIds()`: the threads with a pending prompt (not detached), approval or browser takeover.
pub fn attention_thread_ids(host: &Arc<AgentHost>) -> AgentResult<Vec<String>> {
    let attention = step(host, |registry, _| registry.runtime_attention())?;
    let mut ids: Vec<String> = Vec::new();
    for (key, skip_detached) in [("pendingPrompts", true), ("pendingApprovals", false), ("pendingBrowserTakeovers", false)] {
        for entry in attention.get(key).and_then(Value::as_array).into_iter().flatten() {
            if skip_detached && entry.get("detached").and_then(Value::as_bool) == Some(true) {
                continue;
            }
            if let Some(id) = entry.get("threadId").and_then(Value::as_str)
                && !ids.iter().any(|known| known == id)
            {
                ids.push(id.to_string());
            }
        }
    }
    Ok(ids)
}

/// `service.respondToBrowserSecret(parsed)`.
pub async fn respond_to_browser_secret(
    host: &Arc<AgentHost>,
    input: &codebot_runtime::attention_approvals::takeovers::SecretResponse,
) -> AgentResult<()> {
    let attention = host.attention();
    let waiting = step(host, |registry, ports| {
        let started = registry.start_browser_secret_answer(ports, input, None)?;
        Ok(started.map(|id| {
            let (sender, receiver) = oneshot::channel();
            lock(&attention.secret_waiters).insert(id, sender);
            receiver
        }))
    })?
    .map_err(|failure: ApprovalFailure| failure_error(&failure))?;
    let Some(receiver) = waiting else { return Ok(()) };
    let answered = receiver.await.map_err(|_| AgentError::text("error.app.notReady"))?;
    answered.map_err(|failure| failure_error(&failure))
}

/// `service.respondToBrowserTakeover(parsed, fromMember)`.
pub fn respond_to_browser_takeover(host: &Arc<AgentHost>, input: &TakeoverResponse, from_member: bool) -> AgentResult<()> {
    step(host, |registry, ports| {
        registry.respond_to_browser_takeover(ports, &input.request_id, &input.decision, from_member)
    })?
    .map_err(|failure| failure_error(&failure))
}

/// The engine ports of the registry in `scope` (the turn engine calls them in `turns`): `attention.clearForTurn`,
/// `attention.hasAttentionFor`, `attention.hasAttentionForTurn` and `browser.endControl`.
pub fn register_ports(host: &Arc<AgentHost>, scope: &'static str) {
    let weak = Arc::downgrade(host);
    let alive = move || weak.upgrade().ok_or_else(|| AgentError::text("error.app.notReady").message);
    let host_of = alive.clone();
    host.ports().answer(scope, "attention.clearForTurn", move |req| {
        let host = host_of()?;
        let thread_id = req.str_arg(0)?.to_string();
        let turn_id = req.str_arg(1)?.to_string();
        let completed = req.arg(2).as_bool().unwrap_or(false);
        step(&host, |registry, ports| registry.clear_for_turn(ports, &thread_id, &turn_id, completed))
            .map_err(|error| error.message)?;
        Ok(Value::Null)
    });
    let host_of = alive.clone();
    host.ports().answer(scope, "attention.hasAttentionFor", move |req| {
        let host = host_of()?;
        let agent_id = req.str_arg(0)?.to_string();
        let has = step(&host, |registry, _| registry.has_attention_for(&agent_id)).map_err(|error| error.message)?;
        Ok(Value::Bool(has))
    });
    let host_of = alive.clone();
    host.ports().answer(scope, "attention.hasAttentionForTurn", move |req| {
        let host = host_of()?;
        let thread_id = req.str_arg(0)?.to_string();
        let turn_id = req.str_arg(1)?.to_string();
        let has = step(&host, |registry, _| registry.has_attention_for_turn(&thread_id, &turn_id))
            .map_err(|error| error.message)?;
        Ok(Value::Bool(has))
    });
    let host_of = alive;
    host.ports().answer(scope, "browser.endControl", move |req| {
        let host = host_of()?;
        let thread_id = req.str_arg(0)?.to_string();
        let turn_id = req.str_arg(1)?.to_string();
        ports::stand_in::end_control(&host, &thread_id, &turn_id);
        Ok(Value::Null)
    });
}

/// The work of a channel on the agent thread.
type ChannelWork<T> = fn(Arc<AgentHost>, T) -> std::pin::Pin<Box<dyn std::future::Future<Output = AgentResult<Value>>>>;

/// Registers one channel: the renderer connection is kept, the payload decoded, and the work runs on the agent thread.
fn channel<T: Send + 'static>(
    registry: &mut Registry,
    host: &Arc<AgentHost>,
    method: &'static str,
    decode: fn(&Value) -> AgentResult<T>,
    work: ChannelWork<T>,
) {
    let host = Arc::clone(host);
    registry.register(method, move |call| {
        let host = Arc::clone(&host);
        async move {
            host.remember(&call);
            let payload = scoped_payload(&call.params)?;
            let input = decode(&payload)?;
            let value = host.run(move |host| work(host, input)).await??;
            Ok(value)
        }
    });
}

pub fn register(registry: &mut Registry, host: &Arc<AgentHost>) {
    channel(registry, host, RESPOND_TO_PROMPT, parse_prompt_response, |host, input| {
        Box::pin(async move { respond_to_prompt(&host, &input).await.map(|()| Value::Null) })
    });
    channel(registry, host, RESPOND_TO_APPROVAL, parse_approval_response, |host, input| {
        Box::pin(async move { respond_to_approval(&host, &input).map(|()| Value::Null) })
    });
    channel(registry, host, READ_PENDING_APPROVAL, parse_read_pending_approval, |host, input| {
        Box::pin(async move { read_pending_approval(&host, &input) })
    });
    channel(registry, host, LIST_PENDING_PROMPTS, |_| Ok(()), |host, ()| {
        Box::pin(async move { list_pending_prompts(&host) })
    });
    channel(registry, host, RESPOND_TO_BROWSER_SECRET, parse_local_browser_secret_response, |host, input| {
        Box::pin(async move { respond_to_browser_secret(&host, &input).await.map(|()| Value::Null) })
    });
    channel(registry, host, RESPOND_TO_BROWSER_TAKEOVER, parse_browser_takeover_response, |host, input| {
        Box::pin(async move { respond_to_browser_takeover(&host, &input, false).map(|()| Value::Null) })
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prompts_within_limits() {
        let small: Vec<Value> = (0..250).map(|i| json!({ "requestId": i })).collect();
        assert_eq!(pending_prompts_within_limits(small).len(), 200);
        let big = "x".repeat(100 * 1024);
        let prompts = vec![json!({ "t": big }), json!({ "t": big }), json!({ "t": big }), json!({ "t": "y" })];
        assert_eq!(pending_prompts_within_limits(prompts).len(), 2);
    }

    #[test]
    fn requests_as_json() {
        let request = ServerRequest {
            method: "item/tool/requestUserInput".into(),
            id: RequestId::Num(7),
            params: json!({ "threadId": "t" }),
            detach_after_ms: Some(5),
            subagent: true,
            answer_before_ms: None,
        };
        assert_eq!(
            serde_json::to_string(&request_json(&request)).unwrap(),
            r#"{"method":"item/tool/requestUserInput","id":7,"params":{"threadId":"t"},"detachAfterMs":5,"subagent":true}"#
        );
    }
}
