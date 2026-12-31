//! The run engine of the workflows (src/backend/workflows/workflows.ts, `Workflows.layer`): the channels that start and
//! steer runs (`startRun`, `runStep`, `stopStep`, `stopRun`, `retryStep`, `decide`, `githubLastEvent`), the run pass
//! (`advance`, planned by `codebot_workflows::plan::plan` like `advanceWithPlan`), the step workers (agent hand-offs,
//! model and media steps, outputs to channels, chats and GitHub) and the coalesced sweep with its agent-event notice.
//!
//! The work of a step goes to the shared agent service (hand-offs, deliveries, models, media, channel notes), to the
//! late-bound GitHub side ([`WorkflowGitHub`]) and to the late-bound messaging side ([`WorkflowMessaging`]). Their
//! not-ready answers fail the step with the TypeScript texts. Differences from TypeScript:
//! - a plan the engine declines (a store failure inside the plan) is logged and the pass ends (no TypeScript pass);
//! - a worker stopped by a panic is not settled (Effect's defect branch); an aborted output post is marked uncertain.
mod chat_triggers;
mod event_triggers;

use super::file_output;
use super::github;
use super::media;
use super::outputs::{self, ChatPlan, GitHubPlan};
use super::runs::{NewStep, Run, Step, StepEnd};
use super::service::Workflows;
use super::store::{missing_error, refused_error, store_error};
use super::text::{text, text_with};
use crate::contracts::AGENT_PROVIDERS;
use crate::fail::{Failure, Outcome};
use crate::js;
use crate::routine_results::{is_no_update_answer, result_text};
use async_trait::async_trait;
use codebot_app_services::{Events, ServiceError, Subscription};
use codebot_db::store::CodeBotDb;
use codebot_workflows::answers::{
    Answer, CHECK_FIELD, Reader, TemplateValues, answer_fields, answer_fields_of, answer_fix_ask, answer_json_schema,
    answer_problem_names, answer_sources, check_passes, fill_template, js_number_text, js_number_value,
    model_answer_ask, parse_check, read_answer, read_given_answer, run_input_problems, step_answer, template_values,
    with_run_answer_spec,
};
use codebot_workflows::graph::{self as walk, Graph, Node, RunStart};
use codebot_workflows::plan::{self, Op};
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock, PoisonError, RwLock, Weak};
use std::time::{Duration, Instant};
use tokio::sync::Semaphore;

/// `RUST_PLAN_ROUNDS`: most plan rounds of one pass.
const PLAN_ROUNDS: usize = 256;
/// `CREDIT_MEDIA_AT_ONCE`.
const CREDIT_MEDIA_AT_ONCE: usize = 4;
/// `SUBSCRIPTION_MEDIA_AT_ONCE`.
const SUBSCRIPTION_MEDIA_AT_ONCE: usize = 2;
/// `GITHUB_CHAIN_RUNS`.
const GITHUB_CHAIN_RUNS: f64 = 3.0;
/// `GITHUB_CHAIN_WINDOW_MS`.
const GITHUB_CHAIN_WINDOW_MS: i64 = 10 * 60_000;
/// Safety net only: Message trigger starts of one workflow that are allowed in `GITHUB_CHAIN_WINDOW_MS`. It is far above
/// what a person writes. A start over it is logged and shown as a notice, never dropped without a sign.
const MESSAGE_CHAIN_RUNS: usize = 60;
/// How many workflows a message may pass through (workflow run, agent, message, workflow run, ...) before it stops.
const MESSAGE_ORIGIN_DEPTH: usize = 4;
/// Most runs whose message lineage is kept in memory.
const LINEAGE_LIMIT: usize = 2_000;
/// `INPUT_LIMITS.attachments`.
const ATTACHMENT_LIMIT: usize = 10;
/// `INPUT_LIMITS.accountName`.
const ACCOUNT_NAME_LIMIT: usize = 120;
/// `MODEL_IMAGE_TYPES`.
const MODEL_IMAGE_TYPES: &[&str] = &["image/png", "image/jpeg", "image/gif", "image/webp"];
/// `AGENT_REASONING_EFFORTS`.
const REASONING_EFFORTS: &[&str] = &["none", "minimal", "low", "medium", "high", "xhigh", "max", "ultra"];
const UNREAD_RETRY: Duration = Duration::from_secs(10);
const UNREAD_TIME: Duration = Duration::from_secs(120);
const OPEN_RUN: &[&str] = &["running", "approval", "stopping"];

// -------------------------------------------------------------------------------------------- late-bound sides

/// `{ posted: true } | { failure: MessagingPostFailure }` of the messaging service.
pub type PostResult = Value;

fn not_running() -> PostResult {
    json!({ "failure": "not-running" })
}

/// The messaging side of the workflows (application-services.ts: `connectionOn`, `post`, `discordSend`,
/// `telegramSend`, `slackSend` of `service.messaging`). Not bound: every connection is off and every post answers
/// "not-running".
#[async_trait]
#[allow(unused_variables)]
pub trait WorkflowMessaging: Send + Sync {
    /// `connectionOn(connectionId)`: the connection exists and is enabled.
    fn connection_on(&self, connection_id: &str) -> bool {
        false
    }

    /// `post(connectionId, placeId, markdown)`.
    async fn post(&self, connection_id: &str, place_id: &str, markdown: &str) -> PostResult {
        not_running()
    }

    /// `discordSend(connectionId, send)`.
    async fn discord_send(&self, connection_id: &str, send: &Value) -> PostResult {
        not_running()
    }

    /// `telegramSend(connectionId, send)`.
    async fn telegram_send(&self, connection_id: &str, send: &Value) -> PostResult {
        not_running()
    }

    /// `slackSend(connectionId, send)`.
    async fn slack_send(&self, connection_id: &str, send: &Value) -> PostResult {
        not_running()
    }
}

struct NoMessaging;

impl WorkflowMessaging for NoMessaging {}

/// `WorkflowGitHubApiFailure`: `{ code, message }`.
#[derive(Debug, Clone, PartialEq)]
pub struct GitHubFailure {
    pub code: String,
    pub message: String,
}

impl GitHubFailure {
    pub fn not_connected() -> Self {
        Self { code: "notConnected".into(), message: text("error.workflow.githubNotConnected") }
    }
}

// ------------------------------------------------------------------------------------------------ engine state

/// `redactText`: a text without the secrets that the app knows.
pub type Redact = Box<dyn Fn(&str) -> String + Send + Sync>;

/// What the engine keeps beside the stores: the working step tasks (`working`), the model and media limits, the
/// sweep's coalescing flags, the notice hub and the late-bound messaging side.
pub(super) struct Engine {
    working: Mutex<HashMap<String, (u64, tokio::task::AbortHandle)>>,
    next_work: AtomicU64,
    generation: Semaphore,
    credit_media: Semaphore,
    subscription_media: Semaphore,
    sweeping: AtomicBool,
    again: AtomicBool,
    notices: Arc<Events>,
    messaging: RwLock<Arc<dyn WorkflowMessaging>>,
    redact: OnceLock<Redact>,
    runtime: OnceLock<tokio::runtime::Handle>,
    subscription: Mutex<Option<Subscription>>,
    /// The times (ms) of the last Message trigger starts of each workflow, for the chain limit.
    message_starts: Mutex<HashMap<String, Vec<i64>>>,
    /// Run id -> the workflow ids that a Message trigger run came through (the origin of its message first).
    run_lineage: Mutex<HashMap<String, Vec<String>>>,
    unread: Mutex<HashMap<String, Unread>>,
}

struct Unread {
    since: Instant,
    retry_planned: bool,
}

impl Engine {
    /// True when the workflow has started `MESSAGE_CHAIN_RUNS` times from messages in the window; else records a start.
    fn message_chain_too_long(&self, workflow_id: &str, now: i64) -> bool {
        let mut starts = self.message_starts.lock().unwrap_or_else(PoisonError::into_inner);
        let times = starts.entry(workflow_id.to_owned()).or_default();
        times.retain(|time| now - *time < GITHUB_CHAIN_WINDOW_MS);
        if times.len() >= MESSAGE_CHAIN_RUNS {
            return true;
        }
        times.push(now);
        false
    }

    /// `withRedactedError(step)`: the step as the plan reads it.
    fn plan_step(&self, step: &Step) -> Value {
        let mut value = step.plan_value();
        if let Some((error, redact)) = step.error.as_deref().zip(self.redact.get()) {
            value["error"] = json!(redact(js::trim(error)));
        }
        value
    }

    /// The workflows that a message came through: the workflow of its origin, then those of the run that made it.
    fn message_lineage(&self, origin: &Value) -> Vec<String> {
        let Some(workflow_id) = origin["workflowId"].as_str().filter(|id| !id.is_empty()) else { return Vec::new() };
        let mut lineage = vec![workflow_id.to_owned()];
        if let Some(run_id) = origin["runId"].as_str() {
            let known = self.run_lineage.lock().unwrap_or_else(PoisonError::into_inner);
            lineage.extend(known.get(run_id).into_iter().flatten().cloned());
        }
        lineage
    }

    fn remember_lineage(&self, run_id: &str, lineage: Vec<String>) {
        let mut known = self.run_lineage.lock().unwrap_or_else(PoisonError::into_inner);
        if known.len() >= LINEAGE_LIMIT {
            known.clear();
        }
        known.insert(run_id.to_owned(), lineage);
    }
}

impl Default for Engine {
    fn default() -> Self {
        Self {
            working: Mutex::default(),
            next_work: AtomicU64::new(1),
            generation: Semaphore::new(1),
            credit_media: Semaphore::new(CREDIT_MEDIA_AT_ONCE),
            subscription_media: Semaphore::new(SUBSCRIPTION_MEDIA_AT_ONCE),
            sweeping: AtomicBool::new(false),
            again: AtomicBool::new(false),
            notices: Arc::default(),
            messaging: RwLock::new(Arc::new(NoMessaging)),
            redact: OnceLock::new(),
            runtime: OnceLock::new(),
            subscription: Mutex::new(None),
            message_starts: Mutex::default(),
            run_lineage: Mutex::default(),
            unread: Mutex::default(),
        }
    }
}

/// Removes a finished worker from `working` (also when it is aborted).
struct WorkDone {
    workflows: Weak<Workflows>,
    step_id: String,
    token: u64,
}

impl Drop for WorkDone {
    fn drop(&mut self) {
        if let Some(workflows) = self.workflows.upgrade() {
            let mut working = workflows.engine.working.lock().unwrap_or_else(PoisonError::into_inner);
            if working.get(&self.step_id).is_some_and(|(token, _)| *token == self.token) {
                working.remove(&self.step_id);
            }
        }
    }
}

/// Marks an output post that was aborted while sending as uncertain (`startPost`'s interrupt branch).
struct PostGuard {
    workflows: Arc<Workflows>,
    step_id: String,
    finished: bool,
}

impl Drop for PostGuard {
    fn drop(&mut self) {
        if self.finished {
            return;
        }
        let step_id = self.step_id.clone();
        let result = self.workflows.db.run(|db| {
            Workflows::runs(db).end_output(&step_id, "uncertain", Some("interrupted"), js::now_ms())
        });
        if let Err(error) = result {
            tracing::warn!(step_id = %self.step_id, cause = %error.message, "An interrupted workflow output was not marked.");
        }
    }
}

/// How a run starts (`RunOrigin`).
/// The event of the agent host for a message that came to an agent or a channel.
pub const MESSAGE_EVENT: &str = "message-received";
/// The text of a message that a Message trigger gives to its run.
const MESSAGE_TRIGGER_TEXT_LIMIT: usize = 20_000;

struct Origin {
    source: &'static str,
    scheduled_for: Option<String>,
    idempotency_key: String,
    payload: Option<String>,
}

/// The extra writes of a run start, in the start's transaction (`recordWrites`): `(runId, startedAt) -> writes`.
type RecordWrites = Box<dyn Fn(&str, &str) -> Vec<Value> + Send>;

/// The graph a step runs in and the latest steps of its nodes (`stepGraph`).
struct Context {
    graph: Graph,
    walk: HashMap<String, walk::Step>,
}

impl Context {
    fn fill(&self, text: &str, node_id: &str, reader: Reader) -> String {
        if !text.contains("{{") {
            return text.to_owned();
        }
        fill_template(text, &template_values(&self.graph, node_id, &self.walk, reader))
    }
}

/// `fillOf(step, run)` without a graph: the templates fill with no values.
fn fill_in(context: Option<&Context>, text: &str, node_id: &str, reader: Reader) -> String {
    match context {
        Some(context) => context.fill(text, node_id, reader),
        None if text.contains("{{") => fill_template(text, &TemplateValues(Vec::new())),
        None => text.to_owned(),
    }
}

/// One dispatched step of a plan: the stored step and its node.
struct Dispatched {
    step: Step,
    node: Node,
}

/// What a plan round leaves to do after its writes.
struct Planned {
    run: Run,
    notices: Vec<Value>,
    dispatches: Vec<Dispatched>,
    status: Option<String>,
}

/// The send of an output delivery.
enum Outbound {
    Plain { connection_id: String, place_id: String, text: String },
    Discord(ChatPlan),
    Telegram(ChatPlan),
    Slack(ChatPlan),
}

// ---------------------------------------------------------------------------------------------- pure helpers

fn field_text(node: &Node, name: &str) -> String {
    node.fields.get(name).and_then(Value::as_str).unwrap_or_default().to_owned()
}

/// A `WorkflowNode` JSON value as the walk reads it.
fn node_of(value: &Value) -> Option<Node> {
    Graph::from_value(&json!({ "nodes": [value], "edges": [] })).nodes.into_iter().next()
}

fn find_node(graph: &Value, node_id: &str) -> Option<Value> {
    graph["nodes"].as_array()?.iter().find(|node| node["id"] == node_id).cloned()
}

/// `nodeAgentId`.
fn node_agent_id(node: &Node) -> Option<String> {
    let agent = node.fields.get("agentId").and_then(Value::as_str).filter(|id| !id.is_empty());
    agent.filter(|_| node.kind == "agent").map(str::to_owned)
}

fn walk_step(step: &Step) -> walk::Step {
    walk::Step::from_value(&step.plan_value())
}

/// `latestSteps(runId)`: the last attempt of each node.
fn latest_steps(steps: Vec<Step>) -> HashMap<String, Step> {
    let mut latest: HashMap<String, Step> = HashMap::new();
    for step in steps {
        if latest.get(&step.node_id).is_none_or(|current| step.attempt >= current.attempt) {
            latest.insert(step.node_id.clone(), step);
        }
    }
    latest
}

fn by_node(steps: Vec<Step>) -> HashMap<String, Step> {
    steps.into_iter().map(|step| (step.node_id.clone(), step)).collect()
}

fn walk_map(latest: &HashMap<String, Step>) -> HashMap<String, walk::Step> {
    latest.iter().map(|(node_id, step)| (node_id.clone(), walk_step(step))).collect()
}

fn identity(text: &str) -> String {
    text.to_owned()
}

/// `stepOfRequest`: request ids are `runId:nodeId:attempt`.
fn step_of_request(steps: &[Step], request_id: &str) -> Option<Step> {
    steps
        .iter()
        .find(|step| {
            format!("{}:{}:{}", step.run_id.as_deref().unwrap_or("null"), step.node_id, js_number_text(step.attempt))
                == request_id
        })
        .cloned()
}

/// `outputError(reason)`.
fn output_error(reason: Option<&str>) -> String {
    text(match reason {
        Some("not-running") => "error.workflow.outputNotRunning",
        Some("gone") => "error.workflow.outputConnectionOff",
        Some("refused") => "error.workflow.outputRefused",
        _ => "error.workflow.outputUncertain",
    })
}

/// `attachmentMimeTypeForName(name)` for the model picture check.
fn picture_type(path: &str) -> Option<&'static str> {
    let base = path.rsplit(['/', '\\']).next().unwrap_or_default();
    let base = js::lower(js::trim(base));
    let dot = base.rfind('.')?;
    match &base[dot + 1..] {
        "png" => Some("image/png"),
        "jpg" | "jpeg" => Some("image/jpeg"),
        "gif" => Some("image/gif"),
        "webp" => Some("image/webp"),
        _ => None,
    }
}

/// The `addStep` input of a plan op as a [`NewStep`].
fn new_step_of(input: &Value) -> NewStep {
    let string = |key: &str| input[key].as_str().map(str::to_owned);
    NewStep {
        workflow_id: string("workflowId").unwrap_or_default(),
        run_id: string("runId"),
        node_id: string("nodeId").unwrap_or_default(),
        kind: string("kind").unwrap_or_default(),
        request_id: string("requestId").unwrap_or_default(),
        agent_id: string("agentId"),
        status: string("status").unwrap_or_default(),
        input: string("input").unwrap_or_default(),
        settings: input.get("settings").filter(|value| !value.is_null()).cloned(),
        sources: input.get("sources").filter(|value| !value.is_null()).cloned(),
        output: string("output"),
        branch: string("branch"),
        error: string("error"),
    }
}

/// `{ settings, sources }` of `stepRecord(graph, node, latest)` on a new step.
fn with_record(mut step: NewStep, graph: &Graph, node: &Node, latest: &HashMap<String, walk::Step>) -> NewStep {
    let record = walk::step_record(graph, node, latest);
    step.settings = Some(record["settings"].clone());
    step.sources = Some(record["sources"].clone());
    step
}

fn store_failure(failure: &Failure) -> bool {
    failure.reference.as_deref().is_some_and(|reference| reference.starts_with("code/"))
}

fn step_end_of(value: &Value) -> StepEnd {
    let string = |key: &str| value[key].as_str().map(str::to_owned);
    StepEnd {
        status: string("status").unwrap_or_default(),
        output: string("output"),
        branch: string("branch"),
        error: string("error"),
    }
}

// --------------------------------------------------------------------------------------------- the engine

impl Workflows {
    /// Binds the messaging side (`connectionOn`, `post`, `discordSend`, `telegramSend`, `slackSend`).
    pub fn set_messaging(&self, messaging: Arc<dyn WorkflowMessaging>) {
        *self.engine.messaging.write().unwrap_or_else(PoisonError::into_inner) = messaging;
    }

    /// Binds `redactText`: the error of a step goes into the message of the next step.
    pub fn set_redaction(&self, redact: Redact) {
        let _ = self.engine.redact.set(redact);
    }

    /// The workflow notices (`notify(notice)`: `("notice", [WorkflowNotice])`), for the desktop notifications.
    pub fn notices(&self) -> &Arc<Events> {
        &self.engine.notices
    }

    /// `working()`: a model, media or output step is being worked on.
    pub fn working(&self) -> bool {
        !self.engine.working.lock().unwrap_or_else(PoisonError::into_inner).is_empty()
    }

    /// Starts listening to the agent events (`service.on("event", ...)` with `workflowNoticeEvent`). Call it inside
    /// the tokio runtime. The first [`Workflows::sweep`] is the agent host's, after it started.
    pub fn start(self: &Arc<Self>) {
        let _ = self.runtime();
        let weak = Arc::downgrade(self);
        let subscription = self.services.agent_events().subscribe(move |name, args| {
            let kind = &args[0]["type"];
            if name == "event" && (kind == "turn-completed" || kind == "queue-changed" || kind == "agents-changed")
                && let Some(workflows) = weak.upgrade()
            {
                workflows.request_sweep();
            }
            if name == MESSAGE_EVENT
                && let Some(workflows) = weak.upgrade()
                && let Some(runtime) = workflows.runtime()
            {
                let message = args[0].clone();
                runtime.spawn(async move { workflows.start_message(&message).await });
            }
        });
        *self.engine.subscription.lock().unwrap_or_else(PoisonError::into_inner) = Some(subscription);
    }

    /// `close()`: no more notices; the working steps stop.
    pub fn close(&self) {
        self.engine.subscription.lock().unwrap_or_else(PoisonError::into_inner).take();
        let working: Vec<_> =
            self.engine.working.lock().unwrap_or_else(PoisonError::into_inner).drain().map(|(_, (_, work))| work).collect();
        for work in working {
            work.abort();
        }
    }

    fn messaging(&self) -> Arc<dyn WorkflowMessaging> {
        Arc::clone(&self.engine.messaging.read().unwrap_or_else(PoisonError::into_inner))
    }

    /// The runtime of the background work: the current one (kept for calls from other threads, like the agent-event
    /// listener), else the one kept.
    fn runtime(&self) -> Option<tokio::runtime::Handle> {
        match tokio::runtime::Handle::try_current() {
            Ok(handle) => {
                let _ = self.engine.runtime.set(handle.clone());
                Some(handle)
            }
            Err(_) => self.engine.runtime.get().cloned(),
        }
    }

    /// `Fiber.interrupt(working.get(step.id))` and `working.delete(step.id)` of `stopNow`.
    pub(super) fn abort_work(&self, step_id: &str) {
        let work = self.engine.working.lock().unwrap_or_else(PoisonError::into_inner).remove(step_id);
        if let Some((_, work)) = work {
            work.abort();
        }
    }

    fn is_working(&self, step_id: &str) -> bool {
        self.engine.working.lock().unwrap_or_else(PoisonError::into_inner).contains_key(step_id)
    }

    /// `Effect.forkIn(work, scope)` with `working.set(step.id, fiber)` and `working.delete` at the end.
    fn spawn_work(self: &Arc<Self>, step_id: &str, work: impl Future<Output = ()> + Send + 'static) {
        let Some(runtime) = self.runtime() else {
            tracing::warn!(step_id, "A workflow step could not start: no runtime.");
            return;
        };
        let token = self.engine.next_work.fetch_add(1, Ordering::Relaxed);
        let done = WorkDone { workflows: Arc::downgrade(self), step_id: step_id.to_owned(), token };
        let mut working = self.engine.working.lock().unwrap_or_else(PoisonError::into_inner);
        let handle = runtime.spawn(async move {
            let _done = done;
            work.await;
        });
        working.insert(step_id.to_owned(), (token, handle.abort_handle()));
    }

    /// `notify(notice)`.
    fn notify(&self, notice: Value) {
        self.engine.notices.publish("notice", &json!([notice]));
    }

    // ------------------------------------------------------------------------------------------------ sweep

    /// `requestSweep()`: a coalesced sweep in the background.
    pub fn request_sweep(self: &Arc<Self>) {
        if self.engine.sweeping.swap(true, Ordering::SeqCst) {
            self.engine.again.store(true, Ordering::SeqCst);
            return;
        }
        let Some(runtime) = self.runtime() else {
            self.engine.sweeping.store(false, Ordering::SeqCst);
            return;
        };
        let this = Arc::clone(self);
        runtime.spawn(async move { this.sweep_passes().await });
    }

    /// `sweep()`: settles what changed since the last pass (deliveries, interrupted workers, stopping runs, waiting
    /// GitHub deliveries). Coalesced: a sweep asked during a sweep runs once more after it.
    pub async fn sweep(self: &Arc<Self>) {
        if self.engine.sweeping.swap(true, Ordering::SeqCst) {
            self.engine.again.store(true, Ordering::SeqCst);
            return;
        }
        Arc::clone(self).sweep_passes().await;
    }

    async fn sweep_passes(self: Arc<Self>) {
        loop {
            loop {
                self.engine.again.store(false, Ordering::SeqCst);
                let turn = self.lock.lock().await;
                if let Err(failure) = self.sweep_once().await {
                    tracing::warn!(cause = %failure.message, "A workflow sweep failed.");
                }
                drop(turn);
                if !self.engine.again.load(Ordering::SeqCst) {
                    break;
                }
            }
            self.engine.sweeping.store(false, Ordering::SeqCst);
            if !(self.engine.again.load(Ordering::SeqCst) && !self.engine.sweeping.swap(true, Ordering::SeqCst)) {
                break;
            }
        }
    }

    /// `sweepOnce()`.
    async fn sweep_once(self: &Arc<Self>) -> Outcome<()> {
        let queued: Vec<String> = self.queued_steps.lock().unwrap_or_else(PoisonError::into_inner).iter().cloned().collect();
        let (open_runs, unreadable, gone) = self
            .blocking(move |_, db| {
                let runs = Self::runs(db);
                let mut gone = Vec::new();
                for step_id in queued {
                    if runs.step(&step_id)?.is_none_or(|step| step.status != "running") {
                        gone.push(step_id);
                    }
                }
                let open = runs.open_runs()?;
                let mut stopping = Vec::new();
                for run in &open {
                    if run.status == "stopping" {
                        stopping.extend(runs.steps(&run.id)?.into_iter().filter(Step::is_open));
                    }
                }
                Ok(((open, stopping), runs.unreadable_open_run_ids()?, gone))
            })
            .await?;
        {
            let mut set = self.queued_steps.lock().unwrap_or_else(PoisonError::into_inner);
            for step_id in gone {
                set.remove(&step_id);
            }
        }
        let (open_runs, stopping) = open_runs;
        let mut run_ids: Vec<String> = Vec::new();
        for run in &open_runs {
            if !run_ids.contains(&run.id) {
                run_ids.push(run.id.clone());
            }
        }
        for step in stopping {
            self.stop_now(step).await?;
        }
        let unreadable: HashSet<String> = unreadable.into_iter().collect();
        let open_steps = self.blocking(|_, db| Self::runs(db).open_steps()).await?;
        for step in open_steps {
            if step.status != "running" || step.run_id.as_ref().is_some_and(|run_id| unreadable.contains(run_id)) {
                continue;
            }
            let ended = match step.kind.as_str() {
                "agent" if step.delivery_id.is_none() => {
                    self.send_agent_step(step.clone()).await?;
                    self.step_ended(&step.id).await?
                }
                "agent" => self.settle_from_delivery(step.clone()).await?,
                "llm" | "condition" | "image" | "output" => {
                    if self.is_working(&step.id) {
                        continue;
                    }
                    if step.kind == "output" {
                        self.resume_output_step(step.clone()).await?
                    } else {
                        self.settle_async(&step, StepEnd::failed(text("error.workflow.interrupted"))).await?
                    }
                }
                _ => {
                    let found = self.run_and_node(&step).await?;
                    match found {
                        (run, Some(node)) => self.execute(step.clone(), node, run).await?,
                        _ => {
                            self.settle_async(&step, StepEnd::failed(text("error.workflow.nodeMissing"))).await?;
                        }
                    }
                    self.step_ended(&step.id).await?
                }
            };
            if ended && let Some(run_id) = &step.run_id && !run_ids.contains(run_id) {
                run_ids.push(run_id.clone());
            }
        }
        for run_id in run_ids {
            self.advance(&run_id).await?;
        }
        let waiting = self.blocking(|_, db| github::waiting_workflows(db)).await?;
        for workflow_id in waiting {
            self.start_waiting(&workflow_id).await?;
        }
        Ok(())
    }

    // ------------------------------------------------------------------------------------------------ helpers

    fn title_of(&self, db: &CodeBotDb, workflow_id: &str) -> String {
        self.with_store(db, |store| store.detail(workflow_id))
            .ok()
            .flatten()
            .and_then(|detail| detail["summary"]["title"].as_str().map(str::to_owned))
            .unwrap_or_default()
    }

    /// `stepGraph(step, run)`.
    fn context_in(&self, db: &CodeBotDb, step: &Step, run: Option<&Run>) -> Outcome<Option<Context>> {
        let graph_value = match run {
            Some(run) => Some(run.graph.clone()),
            None => self.with_store(db, |store| store.detail(&step.workflow_id))?.map(|detail| detail["graph"].clone()),
        };
        let Some(graph_value) = graph_value else { return Ok(None) };
        let runs = Self::runs(db);
        let latest = match run {
            Some(run) => latest_steps(runs.steps(&run.id)?),
            None => by_node(runs.latest_done(&step.workflow_id)?),
        };
        Ok(Some(Context { graph: Graph::from_value(&graph_value), walk: walk_map(&latest) }))
    }

    async fn context(self: &Arc<Self>, step: &Step, run: Option<&Run>) -> Outcome<Option<Context>> {
        let (step, run) = (step.clone(), run.cloned());
        self.blocking(move |this, db| this.context_in(db, &step, run.as_ref())).await
    }

    async fn settle_async(self: &Arc<Self>, step: &Step, end: StepEnd) -> Outcome<bool> {
        let step = step.clone();
        self.blocking(move |this, db| this.settle(db, &step, &end)).await
    }

    /// Settles a step from a worker: a store failure is logged (the sweep reads the step again).
    async fn settle_logged(self: &Arc<Self>, step: &Step, end: StepEnd) {
        if let Err(failure) = self.settle_async(step, end).await {
            tracing::warn!(step_id = %step.id, cause = %failure.message, "A workflow step could not be settled.");
        }
    }

    /// `runs.step(id)?.status !== "running"`.
    async fn step_ended(self: &Arc<Self>, step_id: &str) -> Outcome<bool> {
        let step_id = step_id.to_owned();
        self.blocking(move |_, db| Ok(Self::runs(db).step(&step_id)?.is_none_or(|step| step.status != "running"))).await
    }

    async fn run_of(self: &Arc<Self>, run_id: Option<&str>) -> Outcome<Option<Run>> {
        let Some(run_id) = run_id.map(str::to_owned) else { return Ok(None) };
        self.blocking(move |_, db| Self::runs(db).run(&run_id)).await
    }

    /// The run of a step and its node (in the run's graph, else the workflow's).
    async fn run_and_node(self: &Arc<Self>, step: &Step) -> Outcome<(Option<Run>, Option<Node>)> {
        let step = step.clone();
        self.blocking(move |this, db| {
            let run = match &step.run_id {
                Some(run_id) => Self::runs(db).run(run_id)?,
                None => None,
            };
            let graph = match &run {
                Some(run) => Some(run.graph.clone()),
                None => this.with_store(db, |store| store.detail(&step.workflow_id))?.map(|detail| detail["graph"].clone()),
            };
            let node = graph.and_then(|graph| find_node(&graph, &step.node_id)).and_then(|node| node_of(&node));
            Ok((run, node))
        })
        .await
    }

    /// `shownStep(runs.step(id) ?? step)`.
    async fn shown_step(self: &Arc<Self>, step: Step) -> Outcome<Value> {
        let id = step.id.clone();
        let current = self.blocking(move |_, db| Self::runs(db).step(&id)).await?.unwrap_or(step);
        let queued = self.queued_ids(std::iter::once(&current)).await;
        Ok(self.shown(&current, &queued))
    }

    /// `runDetail(runs.run(id))`.
    async fn run_detail_of(self: &Arc<Self>, run_id: &str) -> Outcome<Value> {
        let run_id = run_id.to_owned();
        let (run, steps) = self
            .blocking(move |_, db| {
                let runs = Self::runs(db);
                let run = runs.run(&run_id)?.ok_or_else(|| missing_error("error.workflow.runMissing"))?;
                let steps = runs.steps(&run.id)?;
                Ok((run, steps))
            })
            .await?;
        Ok(self.run_detail(&run, &steps).await)
    }

    /// `inputFilePaths(attachmentIds)`.
    async fn input_file_paths(&self, attachment_ids: &[String]) -> Result<Vec<String>, String> {
        if attachment_ids.len() > ATTACHMENT_LIMIT {
            return Err(text_with("error.backend.attachLimit", &[("limit", ATTACHMENT_LIMIT.to_string().as_str())]));
        }
        let agents = self.services.agents();
        let mut paths = Vec::new();
        for attachment_id in attachment_ids {
            match agents.workflow_attachment_path(attachment_id).await {
                Some(path) if !path.is_empty() => paths.push(path),
                _ => return Err(text("error.workflow.mediaInputMissing")),
            }
        }
        Ok(paths)
    }

    // ------------------------------------------------------------------------------------------------ the pass

    /// `advance(runId)`: one run pass, planned in Rust (`advanceWithPlan`).
    pub(super) async fn advance(self: &Arc<Self>, run_id: &str) -> Outcome<()> {
        for _ in 0..PLAN_ROUNDS {
            let id = run_id.to_owned();
            let planned = self.blocking(move |this, db| this.plan_round(db, &id)).await?;
            let Some(planned) = planned else { return Ok(()) };
            for notice in planned.notices {
                self.notify(notice);
            }
            let mut settled_at_once = false;
            for dispatched in planned.dispatches {
                let step_id = dispatched.step.id.clone();
                self.execute(dispatched.step, dispatched.node, Some(planned.run.clone())).await?;
                if self.step_ended(&step_id).await? {
                    settled_at_once = true;
                }
            }
            if settled_at_once {
                continue;
            }
            if let Some(status) = planned.status {
                self.finish_planned_pass(&planned.run, &status).await?;
            }
            return Ok(());
        }
        tracing::warn!(run_id, "A workflow pass stopped after the most plan rounds.");
        Ok(())
    }

    /// One plan round: the plan of the run, its writes applied (`applyPlanOp`), the dispatched steps read back.
    fn plan_round(&self, db: &CodeBotDb, run_id: &str) -> Outcome<Option<Planned>> {
        let runs = Self::runs(db);
        let Some(run) = runs.run(run_id)? else { return Ok(None) };
        let steps: Vec<Value> = runs.steps(&run.id)?.iter().map(|step| self.engine.plan_step(step)).collect();
        let title = self.title_of(db, &run.workflow_id);
        let planned = plan::plan(&run.plan_value(), &steps, &title, &self.zone(), js::now_ms());
        if let Some(reason) = planned.declined {
            tracing::warn!(run_id, reason = %reason, "The workflow plan declined the run.");
            return Ok(None);
        }
        let mut stored_ids: HashMap<String, String> = HashMap::new();
        for op in &planned.ops {
            match op {
                Op::AddStep { step_id, input } => {
                    let mut input = input.clone();
                    if let Some(sources) = input.get_mut("sources").and_then(Value::as_array_mut) {
                        for source in sources {
                            if let Some(stored) = source["stepId"].as_str().and_then(|id| stored_ids.get(id)) {
                                source["stepId"] = json!(stored);
                            }
                        }
                    }
                    let stored = runs.add_step(&new_step_of(&input), js::now_ms())?;
                    stored_ids.insert(step_id.clone(), stored.id);
                    self.changed(&run.workflow_id, None);
                }
                Op::SettleStep { request_id, end } => {
                    if let Some(step) = step_of_request(&runs.steps(&run.id)?, request_id) {
                        self.settle(db, &step, &step_end_of(end))?;
                    }
                }
                Op::AwaitApproval { request_id } => {
                    if let Some(step) = step_of_request(&runs.steps(&run.id)?, request_id)
                        && runs.await_approval(&step.id, js::now_ms())?
                    {
                        self.changed(&step.workflow_id, None);
                    }
                }
            }
        }
        let steps = runs.steps(&run.id)?;
        let graph = Graph::from_value(&run.graph);
        let dispatches = planned
            .dispatches
            .iter()
            .filter_map(|dispatch| {
                let step = step_of_request(&steps, &dispatch.request_id)?;
                let node = graph.nodes.iter().find(|node| node.id == dispatch.node_id)?.clone();
                (step.status == "running").then_some(Dispatched { step, node })
            })
            .collect();
        Ok(Some(Planned { run, notices: planned.notices, dispatches, status: planned.status }))
    }

    /// `finishPlannedPass(run, status)`.
    async fn finish_planned_pass(self: &Arc<Self>, run: &Run, status: &str) -> Outcome<()> {
        let (run, status) = (run.clone(), status.to_owned());
        let ended_at = js::now_ms();
        let finished = self
            .blocking(move |this, db| {
                let runs = Self::runs(db);
                if !runs.set_run_status(&run.id, &status, None, ended_at)? {
                    return Ok(None);
                }
                this.changed(&run.workflow_id, None);
                if OPEN_RUN.contains(&status.as_str()) {
                    return Ok(None);
                }
                this.rearm();
                let github_run = run.source == "github" || github::run_item(db, &run.id)?.is_some();
                let kinds: Vec<String> = latest_steps(runs.steps(&run.id)?)
                    .into_values()
                    .filter(|step| step.status != "skipped")
                    .map(|step| step.kind)
                    .collect();
                Ok(Some((run, status, github_run, kinds)))
            })
            .await?;
        let Some((run, status, github_run, kinds)) = finished else { return Ok(()) };
        if github_run {
            self.request_sweep();
        }
        let end = json!({
            "runId": run.id, "status": status, "source": run.source, "startedAt": run.started_at,
            "endedAt": js::iso(ended_at), "stepKinds": kinds,
        });
        self.services.agent_events().publish("workflowRun", &json!([end]));
        Ok(())
    }

    // -------------------------------------------------------------------------------------------------- execute

    /// `execute(step, node, run)`.
    async fn execute(self: &Arc<Self>, step: Step, node: Node, run: Option<Run>) -> Outcome<()> {
        if walk::unsupported_node(&node) {
            self.settle_async(&step, StepEnd::failed(text("error.workflow.nodeUnsupported"))).await?;
            return Ok(());
        }
        let context = self.context(&step, run.as_ref()).await?;
        if let Some(context) = &context
            && let Some(gap) = plan::answer_gap_text(&context.graph, &node, &context.walk)
        {
            self.settle_async(&step, StepEnd::failed(gap)).await?;
            return Ok(());
        }
        match node.kind.as_str() {
            "trigger" => {
                let output = self.trigger_output(&node, run.as_ref());
                self.settle_async(&step, StepEnd::done(output)).await?;
            }
            "prompt" => {
                self.settle_async(&step, StepEnd::done(field_text(&node, "text"))).await?;
            }
            "agent" => self.send_agent_step(step).await?,
            "condition" if !js::trim(&field_text(&node, CHECK_FIELD)).is_empty() => {
                let end = match parse_check(&field_text(&node, CHECK_FIELD)) {
                    Some(check) => {
                        let answer = context
                            .as_ref()
                            .map_or_else(|| Answer(Vec::new()), |context| step_answer(&context.graph, &node.id, &context.walk));
                        let branch = if check_passes(&check, &answer) { "yes" } else { "no" };
                        StepEnd { branch: Some(branch.into()), ..StepEnd::done(step.input.clone()) }
                    }
                    None => StepEnd::failed(text("error.workflow.checkInvalid")),
                };
                self.settle_async(&step, end).await?;
            }
            "condition" | "llm" => self.start_generation(step, node, context),
            "image" => self.start_media(step, node, context),
            "asset" => {
                self.settle_async(&step, StepEnd::done(field_text(&node, "fileId"))).await?;
            }
            "approval" => {
                let id = step.id.clone();
                let workflow_id = step.workflow_id.clone();
                let asked = self
                    .blocking(move |this, db| {
                        if !Self::runs(db).await_approval(&id, js::now_ms())? {
                            return Ok(None);
                        }
                        this.changed(&workflow_id, None);
                        Ok(Some(this.title_of(db, &workflow_id)))
                    })
                    .await?;
                if let Some(title) = asked {
                    let question = fill_in(context.as_ref(), &field_text(&node, "question"), &node.id, Reader::Person);
                    self.notify(json!({
                        "kind": "approval", "workflowId": step.workflow_id, "workflowTitle": title, "text": question,
                    }));
                }
            }
            "output" => match field_text(&node, "target").as_str() {
                "channel" => self.send_output(step, &node).await?,
                "chat-channel" => self.send_channel_note(step, &node).await?,
                "file" => self.write_file(step, &node).await?,
                "github" => self.send_github(step, &node, run.as_ref(), context.as_ref()).await?,
                "discord" | "telegram" | "slack" => {
                    let (plan, send) = Self::chat_plan(&step, &node, run.as_ref());
                    self.send_chat(step, plan, send).await?;
                }
                _ => {
                    let workflow_id = step.workflow_id.clone();
                    let title = self.blocking(move |this, db| Ok(this.title_of(db, &workflow_id))).await?;
                    let given = fill_in(context.as_ref(), &field_text(&node, "title"), &node.id, Reader::Person);
                    let given = js::trim(&given);
                    self.notify(json!({
                        "kind": "output", "workflowId": step.workflow_id,
                        "workflowTitle": if given.is_empty() { title.as_str() } else { given }, "text": step.input,
                    }));
                    self.settle_async(&step, StepEnd::done(step.input.clone())).await?;
                }
            },
            _ => {
                self.settle_async(&step, StepEnd::failed(text("error.workflow.nodeUnsupported"))).await?;
            }
        }
        Ok(())
    }

    /// `triggerOutput(node, run)`.
    fn trigger_output(&self, node: &Node, run: Option<&Run>) -> String {
        if let Some(payload) = run.and_then(|run| run.payload.as_deref()).filter(|payload| !payload.is_empty()) {
            return payload.to_owned();
        }
        let Some(run) = run else { return String::new() };
        if node.fields.get("trigger").and_then(Value::as_str) != Some("schedule") {
            return String::new();
        }
        let at = run.scheduled_for.as_deref().unwrap_or(&run.started_at);
        let zone = Some(field_text(node, "timezone")).filter(|zone| !zone.is_empty()).unwrap_or_else(|| self.zone());
        codebot_workflows::events::workflow_schedule_output(at, &zone)
    }

    // ---------------------------------------------------------------------------------------------- agent steps

    /// The hand-off of a step (`sendHandoff` input).
    fn handoff(&self, db: &CodeBotDb, step: &Step, agent_id: &str, text: String, paths: &[String], key: String) -> Value {
        let run = step.run_id.as_deref().and_then(|run_id| Self::runs(db).run(run_id).ok().flatten());
        let scheduled_for =
            run.as_ref().map_or_else(|| step.created_at.clone(), |run| run.scheduled_for.clone().unwrap_or_else(|| run.started_at.clone()));
        json!({
            "run": {
                "id": step.run_id.clone().unwrap_or_else(|| step.id.clone()),
                "routineId": step.workflow_id,
                "routineName": self.title_of(db, &step.workflow_id),
                "scheduledFor": scheduled_for,
            },
            "agentId": agent_id,
            "text": text,
            "sourcePaths": paths,
            "idempotencyKey": key,
        })
    }

    /// `sendAgentStep(step)`.
    async fn send_agent_step(self: &Arc<Self>, step: Step) -> Outcome<()> {
        let Some(agent_id) = step.agent_id.clone() else {
            self.settle_async(&step, StepEnd::failed(text("error.workflow.agentMissing"))).await?;
            return Ok(());
        };
        let probe = step.clone();
        let attachment_ids = self
            .blocking(move |this, db| {
                let run = match &probe.run_id {
                    Some(run_id) => Self::runs(db).run(run_id)?,
                    None => None,
                };
                Ok(this
                    .context_in(db, &probe, run.as_ref())?
                    .map(|context| walk::agent_file_inputs(&context.graph, &probe.node_id, &context.walk))
                    .unwrap_or_default())
            })
            .await?;
        let paths = match self.input_file_paths(&attachment_ids).await {
            Ok(paths) => paths,
            Err(error) => {
                self.settle_async(&step, StepEnd::failed(error)).await?;
                return Ok(());
            }
        };
        let request = {
            let (step, agent_id) = (step.clone(), agent_id.clone());
            self.blocking(move |this, db| {
                let handoff_text = walk::agent_handoff_text(&step.input, paths.len());
                Ok(this.handoff(db, &step, &agent_id, handoff_text, &paths, format!("workflow-step:{}", step.id)))
            })
            .await?
        };
        match self.services.agents().enqueue_routine_handoff(request).await {
            Ok(delivery_id) => {
                let id = step.id.clone();
                self.blocking(move |_, db| Self::runs(db).attach_delivery(&id, &delivery_id, js::now_ms())).await
            }
            Err(failure) => {
                tracing::warn!(step_id = %step.id, agent_id = %agent_id, cause = %failure.message, "A workflow could not send a step to its agent.");
                self.settle_async(&step, StepEnd::failed(text("error.workflow.handoffFailed"))).await?;
                Ok(())
            }
        }
    }

    /// `askAnswerFix(step, agentId, deliveryId, text)`: `sent`, `repeated` or `failed`.
    async fn ask_answer_fix(self: &Arc<Self>, step: &Step, agent_id: &str, delivery_id: &str, ask: String) -> Outcome<&'static str> {
        let request = {
            let (step, agent_id) = (step.clone(), agent_id.to_owned());
            self.blocking(move |this, db| {
                Ok(this.handoff(db, &step, &agent_id, ask, &[], format!("workflow-step:{}:answer", step.id)))
            })
            .await?
        };
        let Ok(sent) = self.services.agents().enqueue_routine_handoff(request).await else { return Ok("failed") };
        if sent == delivery_id {
            return Ok("repeated");
        }
        let (id, delivery_id) = (step.id.clone(), delivery_id.to_owned());
        let replaced =
            self.blocking(move |_, db| Self::runs(db).replace_delivery(&id, &delivery_id, &sent, js::now_ms())).await?;
        Ok(if replaced { "sent" } else { "repeated" })
    }

    fn forget_unread(&self, step_id: &str) {
        self.engine.unread.lock().unwrap_or_else(PoisonError::into_inner).remove(step_id);
    }

    async fn read_later(self: &Arc<Self>, step: &Step, failure: &ServiceError) -> Outcome<bool> {
        let (since, plan_retry) = {
            let mut unread = self.engine.unread.lock().unwrap_or_else(PoisonError::into_inner);
            let entry = unread.entry(step.id.clone()).or_insert_with(|| Unread { since: Instant::now(), retry_planned: false });
            (entry.since, !std::mem::replace(&mut entry.retry_planned, true))
        };
        if since.elapsed() >= UNREAD_TIME {
            self.forget_unread(&step.id);
            return self.settle_async(step, StepEnd::failed(text("error.workflow.agentAnswerUnread"))).await;
        }
        if plan_retry && let Some(runtime) = self.runtime() {
            tracing::warn!(step_id = %step.id, cause = %failure.message, "A workflow could not read the answer of an agent and tries again.");
            let (this, step_id) = (Arc::downgrade(self), step.id.clone());
            runtime.spawn(async move {
                tokio::time::sleep(UNREAD_RETRY).await;
                let Some(this) = this.upgrade() else { return };
                if let Some(entry) = this.engine.unread.lock().unwrap_or_else(PoisonError::into_inner).get_mut(&step_id) {
                    entry.retry_planned = false;
                }
                this.request_sweep();
            });
        }
        Ok(false)
    }

    /// `settleFromDelivery(step)`: true when the step ended.
    async fn settle_from_delivery(self: &Arc<Self>, step: Step) -> Outcome<bool> {
        let Some(delivery_id) = step.delivery_id.clone() else { return Ok(false) };
        let Some(agent_id) = step.agent_id.clone() else {
            return self.settle_async(&step, StepEnd::failed(text("error.workflow.agentMissing"))).await;
        };
        let agents = self.services.agents();
        let delivery = match agents.try_workflow_delivery(&delivery_id).await {
            Ok(Some(delivery)) => delivery,
            Ok(None) => {
                self.forget_unread(&step.id);
                return self.settle_async(&step, StepEnd::failed(text("error.workflow.agentStepEnded"))).await;
            }
            Err(failure) => return self.read_later(&step, &failure).await,
        };
        if delivery["status"] != "completed" {
            self.forget_unread(&step.id);
        }
        let turn_id = delivery["turnId"].as_str().filter(|turn| !turn.is_empty()).map(str::to_owned);
        if let Some(turn_id) = &turn_id {
            let (id, turn_id) = (step.id.clone(), turn_id.clone());
            self.blocking(move |_, db| Self::runs(db).attach_turn(&id, &turn_id, js::now_ms())).await?;
        }
        let error = delivery["error"].as_str().map(str::to_owned);
        match delivery["status"].as_str().unwrap_or_default() {
            "completed" => {
                if let Some(error) = error {
                    return self.settle_async(&step, StepEnd::failed(error)).await;
                }
                let fields = answer_fields(step.settings.as_ref().and_then(Value::as_object));
                if !fields.is_empty() {
                    let id = step.id.clone();
                    let kept = self.blocking(move |_, db| Ok(Self::runs(db).step(&id)?.and_then(|step| step.output))).await?;
                    if let Some(output) = kept {
                        return self.settle_async(&step, StepEnd::done(output)).await;
                    }
                }
                let answer = match &turn_id {
                    Some(turn_id) => match agents.turn_answer(&agent_id, turn_id).await {
                        Ok(answer) => answer,
                        Err(failure) => return self.read_later(&step, &failure).await,
                    },
                    None => None,
                };
                self.forget_unread(&step.id);
                let output = answer.filter(|answer| !is_no_update_answer(answer)).unwrap_or_default();
                if fields.is_empty() {
                    return self.settle_async(&step, StepEnd::done(output)).await;
                }
                if output.is_empty()
                    && let Ok(quiet) = read_given_answer(&fields, &json!({}))
                {
                    return self.settle_async(&step, StepEnd::done(quiet)).await;
                }
                let problems = match read_answer(&fields, &output) {
                    Ok(read) => return self.settle_async(&step, StepEnd::done(read)).await,
                    Err(problems) => problems,
                };
                let fix = self.ask_answer_fix(&step, &agent_id, &delivery_id, answer_fix_ask(&fields, &problems)).await?;
                match fix {
                    "sent" => {
                        self.changed(&step.workflow_id, None);
                        Ok(false)
                    }
                    "failed" => self.settle_async(&step, StepEnd::failed(text("error.workflow.handoffFailed"))).await,
                    _ => {
                        let names = answer_problem_names(&problems);
                        let error = text_with("error.workflow.answerInvalid", &[("fields", names.as_str())]);
                        self.settle_async(&step, StepEnd::failed(error)).await
                    }
                }
            }
            "cancelled" => self.settle_async(&step, StepEnd { error, ..StepEnd::stopped() }).await,
            "failed" | "interrupted" => {
                let error = error.unwrap_or_else(|| text("error.workflow.agentStepStopped"));
                self.settle_async(&step, StepEnd::failed(error)).await
            }
            status => {
                let queued = status == "queued";
                let changed = {
                    let mut set = self.queued_steps.lock().unwrap_or_else(PoisonError::into_inner);
                    if queued { set.insert(step.id.clone()) } else { set.remove(&step.id) }
                };
                if changed {
                    self.changed(&step.workflow_id, None);
                }
                Ok(false)
            }
        }
    }

    // ------------------------------------------------------------------------------------------ model steps

    /// `modelStepImages(step, run)`.
    async fn model_step_images(&self, step: &Step, context: Option<&Context>) -> Result<Vec<String>, String> {
        let mut ids: Vec<String> = Vec::new();
        if let Some(context) = context {
            for input in walk::media_inputs(&context.graph, &step.node_id, &context.walk) {
                if !ids.contains(&input.attachment_id) {
                    ids.push(input.attachment_id);
                }
            }
        }
        let paths = self.input_file_paths(&ids).await?;
        if paths.iter().any(|path| !picture_type(path).is_some_and(|kind| MODEL_IMAGE_TYPES.contains(&kind))) {
            return Err(text("error.workflow.modelImageType"));
        }
        Ok(paths)
    }

    /// `generateText` with the generation lock: a failure's message is the step's error.
    async fn generate_text(&self, request: Value) -> Result<String, String> {
        let _permit = self.engine.generation.acquire().await.map_err(|_| text("error.workflow.modelFailed"))?;
        self.services.agents().generate_workflow_text(request).await.map_err(|failure| failure.message)
    }

    /// `startGeneration(step, node, run)`: an llm step, or a condition with a model rule.
    fn start_generation(self: &Arc<Self>, step: Step, node: Node, context: Option<Context>) {
        let this = Arc::clone(self);
        let step_id = step.id.clone();
        self.spawn_work(&step_id, async move {
            this.generate(step, node, context).await;
            this.request_sweep();
        });
    }

    async fn generate(self: &Arc<Self>, step: Step, node: Node, context: Option<Context>) {
        let condition = node.kind == "condition";
        let images = if condition { Ok(Vec::new()) } else { self.model_step_images(&step, context.as_ref()).await };
        let images = match images {
            Ok(images) => images,
            Err(error) => return self.settle_logged(&step, StepEnd::failed(error)).await,
        };
        let fields = if condition { Vec::new() } else { answer_fields_of(&node) };
        let prompt = if condition {
            walk::condition_prompt(&field_text(&node, "rule"), &step.input)
        } else {
            let fill = |name: &str| fill_in(context.as_ref(), &field_text(&node, name), &node.id, Reader::Model);
            walk::model_step_prompt(&fill("system"), &fill("prompt"), &step.input)
        };
        let prompt = if fields.is_empty() { prompt } else { format!("{prompt}\n\n{}", model_answer_ask(&fields)) };
        let provider = node.fields.get("provider").filter(|value| crate::workflows::contract::one_of(AGENT_PROVIDERS, value));
        let effort = node.fields.get("effort").filter(|value| crate::workflows::contract::one_of(REASONING_EFFORTS, value));
        let model = Some(field_text(&node, "model")).filter(|model| !model.is_empty());
        let mut request = json!({
            "provider": provider.cloned().unwrap_or(Value::Null),
            "model": model,
            "effort": effort.cloned().unwrap_or(Value::Null),
            "prompt": prompt,
            "images": images,
        });
        if !fields.is_empty() {
            request["outputSchema"] = answer_json_schema(&fields);
        }
        let choice = json!({ "provider": request["provider"], "model": request["model"], "effort": request["effort"] });
        let ready = match self.services.agents().choose_workflow_model(choice).await {
            Ok(Value::Object(chosen)) => {
                let (id, used) = (step.id.clone(), chosen.clone());
                if let Err(failure) =
                    self.blocking(move |_, db| Self::runs(db).record_used_settings(&id, &used)).await
                {
                    tracing::warn!(step_id = %step.id, cause = %failure.message, "The settings of a workflow step were not kept.");
                }
                for (key, value) in chosen {
                    request[key] = value;
                }
                Ok(request.clone())
            }
            Ok(_) => Ok(request.clone()),
            Err(failure) => Err(failure.message),
        };
        let generated = |prompt: String| {
            let ready = ready.clone();
            async move {
                let mut request = ready?;
                request["prompt"] = json!(prompt);
                self.generate_text(request).await
            }
        };
        let first_prompt = request["prompt"].as_str().unwrap_or_default().to_owned();
        let result = generated(first_prompt.clone()).await;
        let end = match result {
            Err(error) => StepEnd::failed(error),
            Ok(answer) if !fields.is_empty() => {
                let read = match read_answer(&fields, &answer) {
                    Ok(read) => Ok(Ok(read)),
                    Err(problems) => {
                        let again = format!(
                            "{first_prompt}\n\n--- your answer ---\n{answer}\n\n{}",
                            answer_fix_ask(&fields, &problems)
                        );
                        generated(again).await.map(|text| read_answer(&fields, &text))
                    }
                };
                match read {
                    Err(error) => StepEnd::failed(error),
                    Ok(Ok(output)) => StepEnd::done(output),
                    Ok(Err(problems)) => StepEnd::failed(text_with(
                        "error.workflow.answerInvalid",
                        &[("fields", answer_problem_names(&problems).as_str())],
                    )),
                }
            }
            Ok(answer) if !condition => StepEnd::done(answer),
            Ok(answer) => match walk::condition_answer(&answer) {
                Some(branch) => StepEnd { branch: Some(branch.into()), ..StepEnd::done(step.input.clone()) },
                None => StepEnd::failed(text("error.workflow.conditionUnclear")),
            },
        };
        self.settle_logged(&step, end).await;
    }

    // ------------------------------------------------------------------------------------------ media steps

    /// `startMedia(step, node, run)`.
    fn start_media(self: &Arc<Self>, step: Step, node: Node, context: Option<Context>) {
        let this = Arc::clone(self);
        let step_id = step.id.clone();
        self.spawn_work(&step_id, async move {
            this.make_media(step, node, context).await;
            this.request_sweep();
        });
    }

    async fn make_media(self: &Arc<Self>, step: Step, node: Node, context: Option<Context>) {
        let kind = media::media_kind(&node.fields);
        let inputs = context
            .as_ref()
            .map(|context| walk::media_inputs(&context.graph, &node.id, &context.walk))
            .unwrap_or_default();
        let images = walk::media_images(&node.fields, kind, &inputs);
        let empty = js::trim(&field_text(&node, "prompt")).is_empty() && js::trim(&step.input).is_empty() && images.is_empty();
        let agents = self.services.agents();
        let service = if empty { None } else { node.fields.get("model").and_then(Value::as_str).and_then(media::catalog_source) };
        let live: Vec<Value> = match service {
            Some(service) => match agents.workflow_media_catalog(Some(service)).await {
                Ok(catalog) => catalog["models"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(media::catalog_media_model)
                    .collect(),
                Err(_) => Vec::new(),
            },
            None => Vec::new(),
        };
        let model = media::media_model(&node.fields, &live);
        let specs = media::media_specs(&node.fields, kind, model.as_ref());
        if let Some(model) = &model
            && !empty
        {
            let (id, used) = (step.id.clone(), media::used_media_settings(kind, model, &specs));
            if let Err(failure) = self.blocking(move |_, db| Self::runs(db).record_used_settings(&id, &used)).await {
                tracing::warn!(step_id = %step.id, cause = %failure.message, "The settings of a workflow step were not kept.");
            }
        }
        let result: Result<String, String> = if empty {
            Err(text("error.workflow.mediaEmptyRequest"))
        } else if let Some(model) = &model {
            let provider = model["provider"].as_str().unwrap_or_default().to_owned();
            let limit =
                if media::pays_with_credits(&provider) { &self.engine.credit_media } else { &self.engine.subscription_media };
            let request = json!({
                "kind": kind,
                "provider": provider,
                "model": model.get("providerModel").filter(|value| !value.is_null()).unwrap_or(&model["id"]),
                "catalogId": model["id"],
                "account": walk::media_account(&node.fields),
                "specs": specs.to_value(),
                "prompt": walk::media_step_prompt(&node.fields, kind, &step.input, &specs.prompt_specs(), &provider),
                "images": images.iter().map(|(role, id)| json!({ "role": role, "attachmentId": id })).collect::<Vec<_>>(),
                "voice": walk::media_voice(&node.fields, kind, model["voices"] == Value::Bool(true)),
            });
            match limit.acquire().await {
                Err(_) => Err(text("error.workflow.mediaFailed")),
                Ok(_permit) => match agents.generate_workflow_media(request).await {
                    Err(failure) => Err(failure.message),
                    Ok(attachment_id) => match specs.size {
                        Some((width, height)) => {
                            let size = json!({ "width": js_number_value(width), "height": js_number_value(height) });
                            match agents.size_workflow_picture(&attachment_id, size).await {
                                Ok(sized) => Ok(sized),
                                Err(failure) => {
                                    tracing::warn!(error = %failure.message, "A workflow image could not be cropped to its size.");
                                    Ok(attachment_id)
                                }
                            }
                        }
                        None => Ok(attachment_id),
                    },
                },
            }
        } else {
            Err(text("error.workflow.modelUnavailable"))
        };
        let end = match result {
            Ok(attachment_id) => StepEnd::done(attachment_id),
            Err(error) => StepEnd::failed(error),
        };
        self.settle_logged(&step, end).await;
    }

    // ---------------------------------------------------------------------------------------------- outputs

    /// `startPost(step, output, send)`.
    fn start_post(self: &Arc<Self>, step: Step, send: Outbound) {
        let this = Arc::clone(self);
        let step_id = step.id.clone();
        self.spawn_work(&step_id, async move {
            let id = step.id.clone();
            match this.blocking(move |_, db| Self::runs(db).claim_output(&id, js::now_ms())).await {
                Ok(true) => {}
                Ok(false) => return,
                Err(failure) => {
                    tracing::warn!(step_id = %step.id, cause = %failure.message, "A workflow output could not be claimed.");
                    return;
                }
            }
            let mut guard = PostGuard { workflows: Arc::clone(&this), step_id: step.id.clone(), finished: false };
            let messaging = this.messaging();
            let result = match &send {
                Outbound::Plain { connection_id, place_id, text } => messaging.post(connection_id, place_id, text).await,
                Outbound::Discord(plan) => messaging.discord_send(&plan.connection_id, &plan.send).await,
                Outbound::Telegram(plan) => messaging.telegram_send(&plan.connection_id, &plan.send).await,
                Outbound::Slack(plan) => messaging.slack_send(&plan.connection_id, &plan.send).await,
            };
            guard.finished = true;
            drop(guard);
            let posted = result.get("posted") == Some(&Value::Bool(true));
            let failure = result["failure"].as_str().map(str::to_owned);
            let id = step.id.clone();
            let ended = this
                .blocking(move |_, db| {
                    let runs = Self::runs(db);
                    if posted {
                        runs.end_output(&id, "sent", None, js::now_ms())
                    } else {
                        let status = if failure.as_deref() == Some("unknown") { "uncertain" } else { "failed" };
                        runs.end_output(&id, status, failure.as_deref(), js::now_ms())
                    }
                })
                .await;
            if let Err(failure) = ended {
                tracing::warn!(step_id = %step.id, cause = %failure.message, "A workflow output end was not kept.");
            }
            if posted {
                this.settle_logged(&step, StepEnd::done(step.input.clone())).await;
            } else {
                let reason = result["failure"].as_str();
                tracing::warn!(step_id = %step.id, failure = ?reason, "A workflow output was not posted.");
                this.settle_logged(&step, StepEnd::failed(output_error(reason))).await;
            }
            this.request_sweep();
        });
    }

    /// `addOutput` then `startPost` with the stored delivery.
    async fn add_and_post(self: &Arc<Self>, step: Step, connection_id: String, place_id: String, text: String, send: Outbound) -> Outcome<()> {
        let id = step.id.clone();
        let stored = self
            .blocking(move |_, db| {
                let runs = Self::runs(db);
                runs.add_output(&id, &connection_id, &place_id, &text, js::now_ms())?;
                runs.output(&id)
            })
            .await?;
        let Some(stored) = stored else { return Ok(()) };
        let send = match send {
            Outbound::Plain { .. } => {
                Outbound::Plain { connection_id: stored.connection_id, place_id: stored.place_id, text: stored.text }
            }
            other => other,
        };
        self.start_post(step, send);
        Ok(())
    }

    /// The File output: the text of the step goes to the file of the `path` field (`file_output`).
    async fn write_file(self: &Arc<Self>, step: Step, node: &Node) -> Outcome<()> {
        let workflow_id = step.workflow_id.clone();
        let title = self.blocking(move |this, db| Ok(this.title_of(db, &workflow_id))).await?;
        let place = match file_output::target_here(&field_text(node, "path"), self.user_data(), &title, &js::iso(js::now_ms())) {
            Ok(place) => place,
            Err(problem) => {
                self.settle_async(&step, StepEnd::failed(text(problem.key()))).await?;
                return Ok(());
            }
        };
        if js::trim(&step.input).is_empty() {
            self.settle_async(&step, StepEnd::done("")).await?;
            return Ok(());
        }
        let body = step.input.clone();
        let path = place.file.clone();
        let written = tokio::task::spawn_blocking(move || file_output::write(&place, &body)).await;
        let end = match written {
            Ok(Ok(_)) => StepEnd::done(step.input.clone()),
            Ok(Err(error)) => {
                tracing::warn!(step_id = %step.id, path = %path.display(), cause = %error, "A workflow file output could not be written.");
                StepEnd::failed(text("error.workflow.outputFileFailed"))
            }
            Err(error) => {
                tracing::warn!(step_id = %step.id, cause = %error, "A workflow file output did not finish.");
                StepEnd::failed(text("error.workflow.outputFileFailed"))
            }
        };
        self.settle_async(&step, end).await?;
        Ok(())
    }

    /// `sendOutput(step, node)`: a message to a connected place.
    async fn send_output(self: &Arc<Self>, step: Step, node: &Node) -> Outcome<()> {
        let connection_id = field_text(node, "connectionId");
        let place_id = field_text(node, "placeId");
        if connection_id.is_empty() || place_id.is_empty() {
            self.settle_async(&step, StepEnd::failed(text("error.workflow.outputPlaceMissing"))).await?;
            return Ok(());
        }
        if js::trim(&step.input).is_empty() {
            self.settle_async(&step, StepEnd::done("")).await?;
            return Ok(());
        }
        if !self.messaging().connection_on(&connection_id) {
            self.settle_async(&step, StepEnd::failed(output_error(Some("gone")))).await?;
            return Ok(());
        }
        let workflow_id = step.workflow_id.clone();
        let title = self.blocking(move |this, db| Ok(this.title_of(db, &workflow_id))).await?;
        let body = result_text(&title, &step.input);
        let send = Outbound::Plain { connection_id: connection_id.clone(), place_id: place_id.clone(), text: body.clone() };
        self.add_and_post(step, connection_id, place_id, body, send).await
    }

    /// `sendChannelNote(step, node)`: a note in an app channel.
    async fn send_channel_note(self: &Arc<Self>, step: Step, node: &Node) -> Outcome<()> {
        let channel_id = field_text(node, "channelId");
        if channel_id.is_empty() {
            self.settle_async(&step, StepEnd::failed(text("error.workflow.outputChannelMissing"))).await?;
            return Ok(());
        }
        if js::trim(&step.input).is_empty() {
            self.settle_async(&step, StepEnd::done("")).await?;
            return Ok(());
        }
        let workflow_id = step.workflow_id.clone();
        let title = self.blocking(move |this, db| Ok(this.title_of(db, &workflow_id))).await?;
        let note = json!({
            "operationId": step.id,
            "channelId": channel_id,
            "author": { "id": format!("workflow:{}", step.workflow_id), "name": js::slice(&title, 0, ACCOUNT_NAME_LIMIT) },
            "text": step.input,
        });
        let posted = match self.services.agents().post_workflow_channel_note(note).await {
            Ok(posted) => posted,
            Err(failure) => {
                tracing::warn!(cause = %failure.message, "A workflow output could not post into a channel.");
                "failed".to_owned()
            }
        };
        let end = match posted.as_str() {
            "posted" => StepEnd::done(step.input.clone()),
            "archived" => StepEnd::failed(text("error.backend.channelArchived")),
            "missing" => StepEnd::failed(text("error.backend.channelNotFound")),
            _ => StepEnd::failed(text("error.workflow.outputChannelFailed")),
        };
        self.settle_async(&step, end).await?;
        Ok(())
    }

    /// `discordPlan`, `telegramPlan` or `slackPlan` of an output step, with its send.
    fn chat_plan(step: &Step, node: &Node, run: Option<&Run>) -> (Result<ChatPlan, String>, fn(ChatPlan) -> Outbound) {
        let target = field_text(node, "target");
        // `run?.source === target ? <target>TriggerMessage(run.payload) : null`.
        let from_trigger = run.filter(|run| run.source == target);
        let payload = || from_trigger.and_then(|run| run.payload.as_deref());
        match target.as_str() {
            "discord" => {
                let trigger = from_trigger.and_then(|_| outputs::discord_trigger_message(payload()));
                (outputs::discord_output_plan(&node.fields, &step.input, trigger.as_ref()), Outbound::Discord)
            }
            "telegram" => {
                let trigger = from_trigger.and_then(|_| outputs::telegram_trigger_message(payload()));
                (outputs::telegram_output_plan(&node.fields, &step.input, trigger.as_ref()), Outbound::Telegram)
            }
            _ => {
                let trigger = from_trigger.and_then(|_| outputs::slack_trigger_message(payload()));
                (outputs::slack_output_plan(&node.fields, &step.input, trigger.as_ref()), Outbound::Slack)
            }
        }
    }

    /// `sendChat(step, plan, placeId, post)`.
    async fn send_chat(self: &Arc<Self>, step: Step, plan: Result<ChatPlan, String>, send: fn(ChatPlan) -> Outbound) -> Outcome<()> {
        let plan = match plan {
            Ok(plan) => plan,
            Err(error) => {
                self.settle_async(&step, StepEnd::failed(error)).await?;
                return Ok(());
            }
        };
        if plan.is_empty() {
            self.settle_async(&step, StepEnd::done("")).await?;
            return Ok(());
        }
        if !self.messaging().connection_on(&plan.connection_id) {
            self.settle_async(&step, StepEnd::failed(output_error(Some("gone")))).await?;
            return Ok(());
        }
        let (connection_id, place_id, body) = (plan.connection_id.clone(), plan.place_id.clone(), plan.delivery_text());
        self.add_and_post(step, connection_id, place_id, body, send(plan)).await
    }

    /// `resumeOutput(step, send?)`: true when the step ended.
    async fn resume_output(self: &Arc<Self>, step: Step, send: Option<Outbound>) -> Outcome<bool> {
        let id = step.id.clone();
        let Some(output) = self.blocking(move |_, db| Self::runs(db).output(&id)).await? else {
            return self.settle_async(&step, StepEnd::failed(text("error.workflow.interrupted"))).await;
        };
        match output.status.as_str() {
            "pending" => {
                let send = send.unwrap_or(Outbound::Plain {
                    connection_id: output.connection_id,
                    place_id: output.place_id,
                    text: output.text,
                });
                self.start_post(step, send);
                Ok(false)
            }
            "sent" => self.settle_async(&step, StepEnd::done(step.input.clone())).await,
            "failed" => self.settle_async(&step, StepEnd::failed(output_error(output.reason.as_deref()))).await,
            "sending" => {
                let id = step.id.clone();
                self.blocking(move |_, db| Self::runs(db).end_output(&id, "uncertain", Some("restart"), js::now_ms())).await?;
                self.settle_async(&step, StepEnd::failed(output_error(Some("uncertain")))).await
            }
            _ => self.settle_async(&step, StepEnd::failed(output_error(Some("uncertain")))).await,
        }
    }

    /// `resumeOutputStep(step)`: an output step that was running when the sweep looked.
    async fn resume_output_step(self: &Arc<Self>, step: Step) -> Outcome<bool> {
        let (run, node) = self.run_and_node(&step).await?;
        let target = node.as_ref().map(|node| field_text(node, "target")).unwrap_or_default();
        match (node, target.as_str()) {
            (Some(node), "discord" | "telegram" | "slack") => {
                let (plan, send) = Self::chat_plan(&step, &node, run.as_ref());
                match plan {
                    Err(error) => self.settle_async(&step, StepEnd::failed(error)).await,
                    Ok(plan) => self.resume_output(step, Some(send(plan))).await,
                }
            }
            (Some(node), "chat-channel") => {
                let id = step.id.clone();
                self.send_channel_note(step, &node).await?;
                self.step_ended(&id).await
            }
            (Some(node), "github") => {
                let id = step.id.clone();
                let context = self.context(&step, run.as_ref()).await?;
                self.send_github(step, &node, run.as_ref(), context.as_ref()).await?;
                self.step_ended(&id).await
            }
            _ => self.resume_output(step, None).await,
        }
    }

    // ----------------------------------------------------------------------------------------- GitHub output

    /// `githubActionKey(step)`.
    fn github_action_key(db: &CodeBotDb, step: &Step) -> Outcome<String> {
        let Some(run_id) = &step.run_id else { return Ok(format!("step:{}", step.id)) };
        let pass = Self::runs(db)
            .steps(run_id)?
            .iter()
            .filter(|other| other.node_id == step.node_id && other.status == "done" && other.id != step.id)
            .count();
        Ok(format!("{run_id}:{}:{pass}", step.node_id))
    }

    /// `sendGitHub(step, node, run)`.
    async fn send_github(self: &Arc<Self>, step: Step, node: &Node, run: Option<&Run>, context: Option<&Context>) -> Outcome<()> {
        if !self.github_side().api() {
            self.settle_async(&step, StepEnd::failed(text("error.workflow.githubNotConnected"))).await?;
            return Ok(());
        }
        let run_item = match &step.run_id {
            Some(run_id) => {
                let run_id = run_id.clone();
                self.blocking(move |_, db| github::run_item(db, &run_id)).await?
            }
            None => None,
        };
        let files = run.filter(|run| run.source == "discord").and_then(|run| outputs::discord_trigger_files(run.payload.as_deref()));
        let mut fill = |text: &str, reader: Reader| fill_in(context, text, &node.id, reader);
        let planned = outputs::github_output_plan(
            &node.fields,
            &step.input,
            run.map(|run| &run.graph),
            run.and_then(|run| run.trigger_node_id.as_deref()),
            run_item.as_ref(),
            files,
            &mut fill,
        );
        let (change, choose) = match planned {
            GitHubPlan::Failed(error) => {
                self.settle_async(&step, StepEnd::failed(error)).await?;
                return Ok(());
            }
            GitHubPlan::Quiet => {
                self.settle_async(&step, StepEnd::done("")).await?;
                return Ok(());
            }
            GitHubPlan::Change { change, choose } => (change, choose),
        };
        let probe = step.clone();
        let (key, record) = self
            .blocking(move |_, db| {
                let key = Self::github_action_key(db, &probe)?;
                let record = github::action(db, &key)?;
                Ok((key, record))
            })
            .await?;
        let repeatable = outputs::REPEATABLE_GITHUB_ACTIONS.contains(&change["action"].as_str().unwrap_or_default());
        if let Some(record) = record {
            if record.status == "done" {
                let mut done = change.clone();
                done["number"] = record.number.map_or(Value::Null, js_number_value);
                self.settle_async(&step, StepEnd::done(outputs::github_output_text(&done, None))).await?;
                return Ok(());
            }
            if record.status == "sending" && record.step_id == step.id && !repeatable {
                let dropped = key.clone();
                self.blocking(move |_, db| github::drop_action(db, &dropped)).await?;
                self.settle_async(&step, StepEnd::failed(text("error.workflow.githubUncertain"))).await?;
                return Ok(());
            }
        }
        self.start_github_change(step, change, choose, key, repeatable);
        Ok(())
    }

    /// `startGitHubChange(step, plan, api)`.
    fn start_github_change(self: &Arc<Self>, step: Step, change: Value, choose: outputs::GitHubChoice, key: String, repeatable: bool) {
        let this = Arc::clone(self);
        let step_id = step.id.clone();
        self.spawn_work(&step_id, async move {
            let result = this.github_change(&step, change, choose, &key, repeatable).await;
            let end = match result {
                Ok(output) => StepEnd::done(output),
                Err(message) => {
                    tracing::warn!(step_id = %step.id, "A workflow GitHub output failed.");
                    StepEnd::failed(message)
                }
            };
            this.settle_logged(&step, end).await;
            this.request_sweep();
        });
    }

    async fn github_change(
        self: &Arc<Self>,
        step: &Step,
        mut change: Value,
        choose: outputs::GitHubChoice,
        key: &str,
        repeatable: bool,
    ) -> Result<String, String> {
        let github = self.github_side();
        if choose.labels || choose.person {
            let repository = change["repository"].as_str().unwrap_or_default().to_owned();
            let options = github.options(&repository).await.map_err(|failure| failure.message)?;
            let answer = self
                .generate_text(json!({
                    "provider": null, "model": null, "effort": null,
                    "prompt": outputs::github_choice_prompt(&step.input, &options, choose), "images": [],
                }))
                .await?;
            let (labels, people) = outputs::github_choices(&answer, &options, choose)
                .ok_or_else(|| text("error.workflow.githubChoseNothing"))?;
            if choose.labels {
                change["labels"] = json!(labels);
            }
            if choose.person {
                change["people"] = json!(people);
            }
        }
        let change = github.attach_files(change).await;
        let action = json!({
            "actionKey": key, "workflowId": step.workflow_id, "runId": step.run_id, "stepId": step.id,
            "repository": change["repository"], "number": change["number"], "action": change["action"],
        });
        let keys = outputs::github_change_keys(&change);
        let started = self.blocking(move |_, db| github::start_action(db, &action, &keys, &js::iso(js::now_ms()))).await;
        started.map_err(|failure| failure.message)?;
        let result = match github.change(change.clone()).await {
            Ok(result) => result,
            Err(failure) => {
                let dropped = key.to_owned();
                if let Err(error) = self.blocking(move |_, db| github::drop_action(db, &dropped)).await {
                    tracing::warn!(cause = %error.message, "A workflow GitHub action was not dropped.");
                }
                return Err(if failure.code == "unreachable" && !repeatable {
                    text("error.workflow.githubUncertain")
                } else {
                    failure.message
                });
            }
        };
        let number = (result["created"]["kind"] == "issue").then(|| result["created"]["number"].as_f64()).flatten();
        let keys = outputs::github_result_keys(&change, &result);
        let finished = key.to_owned();
        let at = js::iso(js::now_ms());
        self.blocking(move |_, db| github::finish_action(db, &finished, number, &keys, &at))
            .await
            .map_err(|failure| failure.message)?;
        Ok(outputs::github_output_text(&change, Some(&result)))
    }

    // ------------------------------------------------------------------------------------------- run starts

    /// `begin(detail, from, origin, record, recordWrites)`: `(run, created)`, the first pass done for a new run.
    async fn begin(self: &Arc<Self>, detail: Value, from: Option<Value>, origin: Origin, writes: RecordWrites) -> Outcome<(Run, bool)> {
        let (run, created) = self.blocking(move |this, db| this.begin_in(db, &detail, from.as_ref(), &origin, &writes)).await?;
        if !created {
            return Ok((run, false));
        }
        self.changed(&run.workflow_id, None);
        self.advance(&run.id).await?;
        let id = run.id.clone();
        let current = self.blocking(move |_, db| Self::runs(db).run(&id)).await?.unwrap_or(run);
        Ok((current, true))
    }

    fn begin_in(&self, db: &CodeBotDb, detail: &Value, from: Option<&Value>, origin: &Origin, writes: &RecordWrites) -> Outcome<(Run, bool)> {
        let from_kind = from.map(|node| node["kind"].as_str().unwrap_or_default());
        let from_id = from.map(|node| node["id"].as_str().unwrap_or_default().to_owned());
        let trigger_node_id = from_id.clone().filter(|_| from_kind == Some("trigger"));
        let from_node_id = from_id.filter(|_| from_kind != Some("trigger"));
        if detail["needsNewerApp"] == Value::Bool(true) {
            return Err(refused_error("error.workflow.newerSteps"));
        }
        let workflow_id = detail["summary"]["id"].as_str().unwrap_or_default().to_owned();
        let graph_value = &detail["graph"];
        let graph = Graph::from_value(graph_value);
        let runs = Self::runs(db);
        let done = runs.latest_done(&workflow_id)?;
        // `answerGraphs()`: the graph each done step ran with, unless it is a retry of a failed attempt.
        let mut run_reads: HashMap<String, Option<(Graph, Vec<Step>)>> = HashMap::new();
        let mut ran_with: HashMap<String, Option<Graph>> = HashMap::new();
        for step in &done {
            let Some(run_id) = &step.run_id else {
                ran_with.insert(step.id.clone(), None);
                continue;
            };
            if !run_reads.contains_key(run_id) {
                let read = runs.run(run_id)?.map(|run| -> Outcome<_> { Ok((Graph::from_value(&run.graph), runs.steps(&run.id)?)) });
                run_reads.insert(run_id.clone(), read.transpose()?);
            }
            let graph = run_reads[run_id].as_ref().and_then(|(graph, steps)| {
                let retry = steps.iter().any(|earlier| {
                    earlier.node_id == step.node_id
                        && earlier.attempt == step.attempt - 1.0
                        && (earlier.status == "failed" || earlier.status == "stopped")
                });
                (!retry).then(|| graph.clone())
            });
            ran_with.insert(step.id.clone(), graph);
        }
        let answered_walk: Vec<walk::Step> = done.iter().map(walk_step).collect();
        let ran = |step: &walk::Step| ran_with.get(&step.id).cloned().flatten();
        let current: Vec<String> = walk::current_answers(&graph, &answered_walk, &ran);
        let answered: HashMap<String, Step> = done
            .into_iter()
            .filter(|step| current.contains(&step.node_id))
            .map(|step| (step.node_id.clone(), step))
            .collect();
        let start = RunStart { trigger_node_id: trigger_node_id.clone(), from_node_id: from_node_id.clone() };
        let answered_ids: HashSet<String> = answered.keys().cloned().collect();
        let (scope, reused) = walk::run_scope(&graph, &start, &answered_ids);
        if graph.nodes.iter().any(|node| scope.contains(&node.id) && walk::unsupported_node(node)) {
            return Err(refused_error("error.workflow.nodeUnsupported"));
        }
        let zone = || self.zone();
        let problem = |key: &str| self.has_schedule_problem(key);
        let store = self.store(db, &zone, &problem);
        let revision = detail["revision"].clone();
        let follow = |run_id: &str, started_at: &str| -> Vec<Value> {
            let at = js::now_ms();
            let mut list = vec![store.run_version_write(&workflow_id, &revision, graph_value, at)];
            for node_id in &reused {
                let Some(earlier) = answered.get(node_id) else { continue };
                let step = NewStep {
                    workflow_id: workflow_id.clone(),
                    run_id: Some(run_id.to_owned()),
                    node_id: node_id.clone(),
                    kind: earlier.kind.clone(),
                    request_id: format!("{run_id}:{node_id}:reused"),
                    agent_id: earlier.agent_id.clone(),
                    status: "done".into(),
                    input: earlier.input.clone(),
                    settings: earlier.settings.clone(),
                    sources: earlier.sources.clone(),
                    output: earlier.output.clone(),
                    branch: earlier.branch.clone(),
                    error: None,
                };
                list.push(runs.step_write(&step, at));
            }
            list.extend(writes(run_id, started_at));
            list
        };
        runs.start_run(
            &workflow_id,
            trigger_node_id.as_deref(),
            from_node_id.as_deref(),
            origin.source,
            origin.scheduled_for.as_deref(),
            &origin.idempotency_key,
            &revision,
            graph_value,
            origin.payload.as_deref(),
            js::now_ms(),
            &follow,
        )
    }

    /// `startRun({ workflowId, fromNodeId?, requestId }, runInput?)`.
    pub async fn start_run(self: &Arc<Self>, input: Value, run_input: Option<String>) -> Outcome<Value> {
        let _turn = self.lock.lock().await;
        let workflow_id = input["workflowId"].as_str().unwrap_or_default().to_owned();
        let detail = self.blocking(move |this, db| this.with_store(db, |store| store.require_detail(&workflow_id))).await?;
        let from = match input["fromNodeId"].as_str() {
            Some(from_id) => Some(find_node(&detail["graph"], from_id).ok_or_else(|| missing_error("error.workflow.nodeMissing"))?),
            None => None,
        };
        if let Some(given) = run_input.as_deref().filter(|given| !js::trim(given).is_empty()) {
            let triggers: Vec<Value> = match &from {
                Some(from) => vec![from.clone()],
                None => detail["graph"]["nodes"].as_array().cloned().unwrap_or_default(),
            };
            let mut problems = Vec::new();
            for node in triggers.iter().filter(|node| node["kind"] == "trigger").filter_map(node_of) {
                problems.extend(run_input_problems(&node, given));
            }
            if !problems.is_empty() {
                let names = answer_problem_names(&problems);
                return Err(store_error("refused", text_with("error.workflow.runInputInvalid", &[("fields", names.as_str())])));
            }
        }
        let origin = Origin {
            source: "manual",
            scheduled_for: None,
            idempotency_key: format!("manual:{}", input["requestId"].as_str().unwrap_or_default()),
            payload: run_input,
        };
        let (run, _) = self.begin(detail, from, origin, Box::new(|_, _| Vec::new())).await?;
        self.run_detail_of(&run.id).await
    }

    /// `startScheduled({ workflowId, nodeId, scheduledFor })`: a due schedule trigger starts its run. Nothing starts
    /// when the trigger is gone or no longer a schedule trigger, the workflow is paused, or a run of it is open.
    pub async fn start_scheduled(self: &Arc<Self>, workflow_id: String, node_id: String, scheduled_for: String) -> Outcome<()> {
        let _turn = self.lock.lock().await;
        let id = workflow_id.clone();
        let Some(detail) = self.blocking(move |this, db| this.with_store(db, |store| store.detail(&id))).await? else {
            return Ok(());
        };
        let Some(trigger) = find_node(&detail["graph"], &node_id) else { return Ok(()) };
        if trigger["kind"] != "trigger" || trigger["fields"]["trigger"] != "schedule" {
            return Ok(());
        }
        if detail["summary"]["paused"] == Value::Bool(true) {
            return Ok(());
        }
        let id = workflow_id.clone();
        let open = self.blocking(move |_, db| Ok(Self::runs(db).open_runs()?.iter().any(|run| run.workflow_id == id))).await?;
        if open {
            return Ok(());
        }
        let origin = Origin {
            source: "schedule",
            scheduled_for: Some(scheduled_for.clone()),
            idempotency_key: format!("workflow:{node_id}:{scheduled_for}"),
            payload: None,
        };
        self.begin(detail, Some(trigger), origin, Box::new(|_, _| Vec::new())).await?;
        Ok(())
    }

    /// A message came to an agent or a channel (the event of the agent host, `message-received`): each workflow with a
    /// Message trigger for that agent or channel, and with the words of the trigger in the text, starts a run. The run
    /// has the text of the message as its payload. Nothing starts for a paused workflow or one with a run that is open.
    pub async fn start_message(self: &Arc<Self>, message: &Value) {
        let agent_ids: Vec<&str> = message["agentIds"].as_array().into_iter().flatten().filter_map(Value::as_str).collect();
        let channel_id = message["channelId"].as_str().filter(|id| !id.is_empty());
        let message_id = message["messageId"].as_str().unwrap_or_default();
        let body: String = message["text"].as_str().unwrap_or_default().chars().take(MESSAGE_TRIGGER_TEXT_LIMIT).collect();
        // A message that a workflow run made (an agent of the run wrote it) has an origin; a person's message has none.
        let lineage = self.engine.message_lineage(&message["origin"]);
        let lower = js::lower(&body);
        let listed = match self.list_with_graphs().await {
            Ok(listed) => listed,
            Err(failure) => {
                tracing::warn!(cause = %failure.message, "The workflows could not be read for a new message.");
                return;
            }
        };
        let mut starts = Vec::new();
        for item in &listed {
            if item["needsNewerApp"] == Value::Bool(true) || item["summary"]["paused"] == Value::Bool(true) {
                continue;
            }
            for node in item["graph"]["nodes"].as_array().into_iter().flatten() {
                let fields = &node["fields"];
                if node["kind"] != "trigger" || fields["trigger"] != "message" {
                    continue;
                }
                let field = |name: &str| fields[name].as_str().map(js::trim).filter(|value| !value.is_empty());
                let listens = match (channel_id, field("channelId"), field("agentId")) {
                    (Some(channel), Some(chosen), _) => chosen == channel,
                    (None, _, Some(agent)) => agent_ids.contains(&agent),
                    _ => false,
                };
                let words_match = field("text").is_none_or(|words| lower.contains(&js::lower(words)));
                if listens && words_match {
                    starts.push((item["summary"]["id"].as_str().unwrap_or_default().to_owned(), node["id"].as_str().unwrap_or_default().to_owned()));
                }
            }
        }
        for (workflow_id, node_id) in starts {
            if let Err(failure) = self.start_from_message(&workflow_id, &node_id, message_id, &body, &lineage).await {
                tracing::warn!(workflow_id = %workflow_id, node_id = %node_id, cause = %failure.message, "A message did not start a workflow run.");
            }
        }
    }

    async fn start_from_message(
        self: &Arc<Self>,
        workflow_id: &str,
        node_id: &str,
        message_id: &str,
        body: &str,
        lineage: &[String],
    ) -> Outcome<()> {
        // A workflow never starts from a message that its own runs made, also through other workflows.
        if lineage.iter().any(|id| id == workflow_id) {
            tracing::info!(workflow_id = %workflow_id, "A message made by a run of this workflow did not start it again (loop guard).");
            return Ok(());
        }
        if lineage.len() >= MESSAGE_ORIGIN_DEPTH {
            tracing::warn!(workflow_id = %workflow_id, depth = lineage.len(), "A message passed through too many workflows; it did not start a run (loop guard).");
            return Ok(());
        }
        let _turn = self.lock.lock().await;
        let id = workflow_id.to_owned();
        let Some(detail) = self.blocking(move |this, db| this.with_store(db, |store| store.detail(&id))).await? else {
            return Ok(());
        };
        let Some(trigger) = find_node(&detail["graph"], node_id) else { return Ok(()) };
        if trigger["kind"] != "trigger" || trigger["fields"]["trigger"] != "message" || detail["summary"]["paused"] == Value::Bool(true) {
            return Ok(());
        }
        let id = workflow_id.to_owned();
        let open = self.blocking(move |_, db| Ok(Self::runs(db).open_runs()?.iter().any(|run| run.workflow_id == id))).await?;
        if open {
            return Ok(());
        }
        if self.engine.message_chain_too_long(workflow_id, js::now_ms()) {
            tracing::warn!(workflow_id = %workflow_id, "A Message trigger started too often; the message was skipped (safety limit).");
            let title = {
                let id = workflow_id.to_owned();
                self.blocking(move |this, db| Ok(this.title_of(db, &id))).await?
            };
            self.notify(json!({
                "kind": "output", "workflowId": workflow_id, "workflowTitle": title,
                "text": format!(
                    "A message did not start this workflow: it already started {MESSAGE_CHAIN_RUNS} times in 10 minutes from messages. \
                     Check that it does not message itself."
                ),
            }));
            return Ok(());
        }
        let origin = Origin {
            // The run table has no source for a message; a person can start the run again by hand, so it is `manual`.
            source: "manual",
            scheduled_for: None,
            idempotency_key: format!("message:{node_id}:{message_id}"),
            payload: Some(body.to_owned()),
        };
        let (run, created) = self.begin(detail, Some(trigger), origin, Box::new(|_, _| Vec::new())).await?;
        if created && !lineage.is_empty() {
            self.engine.remember_lineage(&run.id, lineage.to_vec());
        }
        Ok(())
    }

    /// `chainTooLong(item)`.
    fn chain_too_long(db: &CodeBotDb, item: &Value) -> Outcome<bool> {
        let since = js::iso(js::now_ms() - GITHUB_CHAIN_WINDOW_MS);
        Ok(github::bot_runs_since(db, item, &since)? >= GITHUB_CHAIN_RUNS)
    }

    /// `startWaiting(workflowId)`: the waiting GitHub deliveries of a workflow start, or end skipped.
    async fn start_waiting(self: &Arc<Self>, workflow_id: &str) -> Outcome<()> {
        let id = workflow_id.to_owned();
        let (detail, waiting) = self
            .blocking(move |this, db| Ok((this.with_store(db, |store| store.detail(&id))?, github::waiting(db, &id)?)))
            .await?;
        for delivery in waiting {
            let (probe, id) = (delivery.clone(), workflow_id.to_owned());
            if self.blocking(move |_, db| github::run_open(db, &id, &probe["item"])).await? {
                continue;
            }
            let repository = js::lower(delivery["item"]["repository"].as_str().unwrap_or_default());
            let trigger = detail.as_ref().and_then(|detail| {
                detail["graph"]["nodes"].as_array()?.iter().find(|node| {
                    node["id"] == delivery["nodeId"]
                        && codebot_workflows::github::trigger_repositories(node).iter().any(|name| js::lower(name) == repository)
                }).cloned()
            });
            let paused = detail.as_ref().is_some_and(|detail| detail["summary"]["paused"] == Value::Bool(true));
            let ended = delivery.clone();
            let skip = |reason: &'static str| {
                let delivery = ended.clone();
                move |_: &Workflows, db: &CodeBotDb| github::end_waiting(db, &delivery, None, Some(reason))
            };
            match (&detail, trigger) {
                (Some(detail), Some(trigger)) if !paused => {
                    let item = delivery["item"].clone();
                    let chain = delivery["causedByBot"] == Value::Bool(true)
                        && self.blocking(move |_, db| Self::chain_too_long(db, &item)).await?;
                    if chain {
                        self.blocking(skip("chain")).await?;
                    } else if !self.begin_github(detail.clone(), trigger, &delivery).await? {
                        self.blocking(skip("refused")).await?;
                    }
                }
                _ => self.blocking(skip("refused")).await?,
            }
            self.changed(workflow_id, None);
        }
        Ok(())
    }

    /// `beginGitHub(detail, trigger, delivery, ...)`: false when the store refused the start.
    async fn begin_github(self: &Arc<Self>, detail: Value, trigger: Value, delivery: &Value) -> Outcome<bool> {
        let workflow_id = detail["summary"]["id"].as_str().unwrap_or_default().to_owned();
        let node_id = trigger["id"].as_str().unwrap_or_default().to_owned();
        let delivery_id = delivery["deliveryId"].as_str().unwrap_or_default().to_owned();
        let origin = Origin {
            source: "github",
            scheduled_for: None,
            idempotency_key: format!("github:{node_id}:{delivery_id}"),
            payload: delivery["payload"].as_str().map(str::to_owned),
        };
        let delivery = delivery.clone();
        let (writes_workflow, writes_node) = (workflow_id.clone(), node_id.clone());
        let writes: RecordWrites = Box::new(move |run_id, started_at| {
            vec![
                github::run_write(&json!({
                    "runId": run_id, "workflowId": writes_workflow, "nodeId": writes_node,
                    "deliveryId": delivery["deliveryId"], "item": delivery["item"],
                    "causedByBot": delivery["causedByBot"], "startedAt": started_at,
                })),
                github::end_waiting_write(&delivery, Some(run_id), None),
            ]
        });
        match self.begin(detail, Some(trigger), origin, writes).await {
            Ok(_) => Ok(true),
            Err(failure) if store_failure(&failure) => {
                tracing::warn!(workflow_id = %workflow_id, node_id = %node_id, cause = %failure.message, "A GitHub event did not start a workflow run.");
                Ok(false)
            }
            Err(failure) => Err(failure),
        }
    }

    /// `githubLastEvent({ workflowId, nodeId, requestId })`: a run started on the trigger's last matching event.
    pub async fn github_last_event(self: &Arc<Self>, input: Value) -> Outcome<Value> {
        let github_side = self.github_side();
        if !github_side.api() {
            return Err(refused_error("error.workflow.githubNotConnected"));
        }
        let workflow_id = input["workflowId"].as_str().unwrap_or_default().to_owned();
        let node_id = input["nodeId"].as_str().unwrap_or_default().to_owned();
        let request_id = input["requestId"].as_str().unwrap_or_default().to_owned();
        let id = workflow_id.clone();
        let detail = self.blocking(move |this, db| this.with_store(db, |store| store.require_detail(&id))).await?;
        let trigger = find_node(&detail["graph"], &node_id);
        let repositories = trigger.as_ref().map(codebot_workflows::github::trigger_repositories).unwrap_or_default();
        let event = trigger.as_ref().and_then(|trigger| trigger["fields"]["event"].as_str().map(str::to_owned));
        let (Some(trigger), Some(event)) = (trigger, event.filter(|event| github::EVENTS.contains(&event.as_str()))) else {
            return Err(missing_error("error.workflow.nodeMissing"));
        };
        if repositories.is_empty() {
            return Err(missing_error("error.workflow.nodeMissing"));
        }
        let bot = github_side.app_slug();
        let fields = trigger["fields"].as_object().cloned().unwrap_or_default();
        let mut facts = None;
        let mut failure: Option<String> = None;
        for repository in &repositories {
            let recent = match github_side.recent_events(repository, &event).await {
                Ok(recent) => recent,
                Err(error) => {
                    failure = Some(error.message);
                    Vec::new()
                }
            };
            facts = recent.iter().find_map(|candidate| {
                let found =
                    codebot_workflows::github::event_facts(candidate["event"].as_str().unwrap_or_default(), &candidate["body"], bot.as_deref())?;
                (codebot_workflows::github::trigger_matches(&trigger, &found)
                    && !codebot_workflows::github::filter_refuses(&fields, &found))
                .then_some(found)
            });
            if facts.is_some() {
                break;
            }
        }
        let Some(found) = facts else {
            return Err(store_error("refused", failure.unwrap_or_else(|| text("error.workflow.githubNoEvent"))));
        };
        let repository = js::lower(&found.repository);
        let _turn = self.lock.lock().await;
        let id = workflow_id.clone();
        let current = self.blocking(move |this, db| this.with_store(db, |store| store.require_detail(&id))).await?;
        let node = find_node(&current["graph"], &node_id).filter(|node| {
            codebot_workflows::github::trigger_repositories(node).iter().any(|name| js::lower(name) == repository)
        });
        let Some(node) = node else { return Err(missing_error("error.workflow.nodeMissing")) };
        let delivery_id = format!("last:{request_id}");
        let payload =
            codebot_workflows::github::workflow_payload(&node_id, &delivery_id, &event, &found, &js::iso(js::now_ms()));
        let origin = Origin {
            source: "manual",
            scheduled_for: None,
            idempotency_key: format!("manual:{request_id}"),
            payload: Some(payload),
        };
        let item = found.to_value()["item"].clone();
        let (writes_workflow, writes_node) = (workflow_id.clone(), node_id.clone());
        let writes: RecordWrites = Box::new(move |run_id, started_at| {
            vec![github::run_write(&json!({
                "runId": run_id, "workflowId": writes_workflow, "nodeId": writes_node, "deliveryId": null,
                "item": item, "causedByBot": false, "startedAt": started_at,
            }))]
        });
        let (run, _) = self.begin(current, Some(node), origin, writes).await?;
        self.run_detail_of(&run.id).await
    }

    // ----------------------------------------------------------------------------------------- step channels

    /// `runStep({ workflowId, nodeId, requestId })`: one step alone, on the latest answers.
    pub async fn run_step(self: &Arc<Self>, input: Value) -> Outcome<Value> {
        let _turn = self.lock.lock().await;
        let prepared = self
            .blocking(move |this, db| {
                let workflow_id = input["workflowId"].as_str().unwrap_or_default();
                let node_id = input["nodeId"].as_str().unwrap_or_default();
                let detail = this.with_store(db, |store| store.require_detail(workflow_id))?;
                if detail["needsNewerApp"] == Value::Bool(true) {
                    return Err(refused_error("error.workflow.newerSteps"));
                }
                let graph = Graph::from_value(&detail["graph"]);
                let node = graph.nodes.iter().find(|node| node.id == node_id).cloned();
                let Some(node) = node else { return Err(missing_error("error.workflow.nodeMissing")) };
                if walk::unsupported_node(&node) {
                    return Err(refused_error("error.workflow.nodeUnsupported"));
                }
                let runs = Self::runs(db);
                let settled = by_node(runs.latest_settled(workflow_id)?);
                let mut source_ids: Vec<String> =
                    graph.edges.iter().filter(|edge| edge.to == node.id).map(|edge| edge.from.clone()).collect();
                source_ids.extend(answer_sources(&graph, &node.id).iter().map(|source| source.node.id.clone()));
                let ended = |id: &String| settled.get(id).is_some_and(|step| step.status == "failed" || step.status == "stopped");
                if source_ids.iter().any(ended) {
                    return Err(refused_error("error.workflow.sourceNotDone"));
                }
                let answered = walk_map(&by_node(runs.latest_done(workflow_id)?));
                let inputs = walk::solo_inputs(&graph, &node.id, &answered, &identity);
                let title = this.title_of(db, workflow_id);
                let new = NewStep {
                    workflow_id: workflow_id.to_owned(),
                    run_id: None,
                    node_id: node.id.clone(),
                    kind: node.kind.clone(),
                    request_id: input["requestId"].as_str().unwrap_or_default().to_owned(),
                    agent_id: node_agent_id(&node),
                    status: "running".into(),
                    input: plan::step_input(&graph, &title, &node, &inputs, &answered),
                    ..NewStep::default()
                };
                let step = runs.add_step(&with_record(new, &graph, &node, &answered), js::now_ms())?;
                this.changed(workflow_id, None);
                Ok((step, node))
            })
            .await?;
        let (step, node) = prepared;
        if step.status == "running" && step.delivery_id.is_none() && !self.is_working(&step.id) {
            self.execute(step.clone(), node, None).await?;
        }
        self.shown_step(step).await
    }

    /// `stopStep(stepId)`.
    pub async fn stop_step(self: &Arc<Self>, step_id: String) -> Outcome<Value> {
        let _turn = self.lock.lock().await;
        let step = self.blocking(move |_, db| Self::runs(db).step(&step_id)).await?;
        let step = step.ok_or_else(|| missing_error("error.workflow.stepMissing"))?;
        if !step.is_open() {
            return Ok(Value::Null);
        }
        let run_id = step.run_id.clone();
        self.stop_now(step).await?;
        if let Some(run_id) = run_id {
            self.advance(&run_id).await?;
        }
        Ok(Value::Null)
    }

    /// `stopRunNow(run)`.
    async fn stop_run_now(self: &Arc<Self>, run: Run) -> Outcome<()> {
        let probe = run.clone();
        let open = self
            .blocking(move |this, db| {
                let runs = Self::runs(db);
                if !runs.set_run_status(&probe.id, "stopping", None, js::now_ms())? {
                    return Ok(None);
                }
                this.changed(&probe.workflow_id, None);
                Ok(Some(runs.steps(&probe.id)?.into_iter().filter(Step::is_open).collect::<Vec<_>>()))
            })
            .await?;
        let Some(open) = open else { return Ok(()) };
        for step in open {
            self.stop_now(step).await?;
        }
        self.advance(&run.id).await
    }

    /// `stopRun(runId)`.
    pub async fn stop_run(self: &Arc<Self>, run_id: String) -> Outcome<Value> {
        let _turn = self.lock.lock().await;
        let run = self.run_of(Some(&run_id)).await?.ok_or_else(|| missing_error("error.workflow.runMissing"))?;
        self.stop_run_now(run).await?;
        Ok(Value::Null)
    }

    /// `retryStep({ stepId, requestId })`: a failed or stopped step again, as a new attempt.
    pub async fn retry_step(self: &Arc<Self>, input: Value) -> Outcome<Value> {
        let _turn = self.lock.lock().await;
        let prepared = self
            .blocking(move |this, db| {
                let runs = Self::runs(db);
                let step_id = input["stepId"].as_str().unwrap_or_default();
                let failed = runs.step(step_id)?.ok_or_else(|| missing_error("error.workflow.stepMissing"))?;
                if failed.status != "failed" && failed.status != "stopped" {
                    return Err(refused_error("error.workflow.notRetryable"));
                }
                if runs.retried_by_another(step_id, input["requestId"].as_str().unwrap_or_default())? {
                    return Err(refused_error("error.workflow.notRetryable"));
                }
                let run = match &failed.run_id {
                    Some(run_id) => runs.run(run_id)?,
                    None => None,
                };
                let current = this.with_store(db, |store| store.require_detail(&failed.workflow_id))?["graph"].clone();
                let ran_node = run.as_ref().and_then(|run| find_node(&run.graph, &failed.node_id)).and_then(|node| node_of(&node));
                let current_node = find_node(&current, &failed.node_id)
                    .filter(|node| node["kind"] == failed.kind.as_str())
                    .and_then(|node| node_of(&node));
                let node = match current_node {
                    Some(current_node) => Some(with_run_answer_spec(&current_node, ran_node.as_ref())),
                    None => ran_node,
                };
                let Some(node) = node else { return Err(missing_error("error.workflow.nodeMissing")) };
                if let Some(run) = &run
                    && runs.reopen_run(&run.id, js::now_ms())?
                {
                    this.changed(&run.workflow_id, None);
                }
                let graph_value = run.as_ref().map_or(current, |run| run.graph.clone());
                let graph = Graph::from_value(&graph_value);
                let latest = match &run {
                    Some(run) => latest_steps(runs.steps(&run.id)?),
                    None => by_node(runs.latest_done(&failed.workflow_id)?),
                };
                let latest = walk_map(&latest);
                let step_input = if node.kind == "agent" {
                    let inputs = walk::solo_inputs(&graph, &failed.node_id, &latest, &identity);
                    plan::step_input(&graph, &this.title_of(db, &failed.workflow_id), &node, &inputs, &latest)
                } else {
                    failed.input.clone()
                };
                let new = NewStep {
                    workflow_id: failed.workflow_id.clone(),
                    run_id: failed.run_id.clone(),
                    node_id: failed.node_id.clone(),
                    kind: failed.kind.clone(),
                    request_id: input["requestId"].as_str().unwrap_or_default().to_owned(),
                    agent_id: node_agent_id(&node),
                    status: "running".into(),
                    input: step_input,
                    ..NewStep::default()
                };
                let step = runs.add_step(&with_record(new, &graph, &node, &latest), js::now_ms())?;
                this.changed(&failed.workflow_id, None);
                Ok((step, node, run))
            })
            .await?;
        let (step, node, run) = prepared;
        if step.status == "running" && step.delivery_id.is_none() && !self.is_working(&step.id) {
            self.execute(step.clone(), node, run.clone()).await?;
        }
        if let Some(run) = &run {
            self.advance(&run.id).await?;
        }
        self.shown_step(step).await
    }

    /// `decide({ stepId, approved })`: the answer to an approval step.
    pub async fn decide(self: &Arc<Self>, input: Value) -> Outcome<Value> {
        let _turn = self.lock.lock().await;
        let approved = input["approved"] == Value::Bool(true);
        let run = self
            .blocking(move |this, db| {
                let runs = Self::runs(db);
                let step_id = input["stepId"].as_str().unwrap_or_default();
                let step = runs.step(step_id)?.ok_or_else(|| missing_error("error.workflow.stepMissing"))?;
                if step.status != "approval" {
                    return Err(refused_error("error.workflow.noDecision"));
                }
                let end = if approved { StepEnd::done(step.input.clone()) } else { StepEnd::stopped() };
                this.settle(db, &step, &end)?;
                match &step.run_id {
                    Some(run_id) => runs.run(run_id),
                    None => Ok(None),
                }
            })
            .await?;
        if let Some(run) = run {
            if approved {
                self.advance(&run.id).await?;
            } else {
                self.stop_run_now(run).await?;
            }
        }
        Ok(Value::Null)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn step(node: &str, attempt: f64, status: &str) -> Step {
        Step {
            id: format!("{node}-{attempt}"),
            workflow_id: "w".into(),
            run_id: Some("r".into()),
            node_id: node.into(),
            attempt,
            kind: "agent".into(),
            agent_id: None,
            status: status.into(),
            delivery_id: None,
            turn_id: None,
            input: String::new(),
            settings: None,
            sources: None,
            output: None,
            branch: None,
            error: None,
            started_at: None,
            ended_at: None,
            created_at: "2026-01-01T00:00:00.000Z".into(),
            sequence: attempt,
        }
    }

    #[test]
    fn message_chain_stops_only_far_above_a_persons_rate() {
        let engine = Engine::default();
        for at in 0..MESSAGE_CHAIN_RUNS as i64 {
            assert!(!engine.message_chain_too_long("w", at));
        }
        assert!(engine.message_chain_too_long("w", 100));
        assert!(!engine.message_chain_too_long("other", 3));
        assert!(!engine.message_chain_too_long("w", GITHUB_CHAIN_WINDOW_MS + 10));
    }

    #[test]
    fn the_next_step_reads_an_error_without_secrets() {
        let engine = Engine::default();
        let _ = engine.redact.set(Box::new(|text| text.replace("s3cret", "[REDACTED]")));
        let failed = Step { error: Some(" The key s3cret is wrong. ".into()), ..step("a", 1.0, "failed") };
        assert_eq!(engine.plan_step(&failed)["error"], "The key [REDACTED] is wrong.");
        assert_eq!(engine.plan_step(&step("a", 1.0, "done"))["error"], Value::Null);
    }

    #[test]
    fn a_message_lineage_follows_the_runs_it_came_through() {
        let engine = Engine::default();
        assert!(engine.message_lineage(&Value::Null).is_empty());
        assert_eq!(engine.message_lineage(&json!({ "workflowId": "a", "runId": "r1" })), vec!["a"]);
        engine.remember_lineage("r2", vec!["a".into()]);
        assert_eq!(engine.message_lineage(&json!({ "workflowId": "b", "runId": "r2" })), vec!["b", "a"]);
    }

    #[test]
    fn the_latest_attempt_of_each_node_wins() {
        let latest = latest_steps(vec![step("a", 1.0, "failed"), step("a", 2.0, "done"), step("b", 1.0, "done")]);
        assert_eq!(latest["a"].attempt, 2.0);
        assert_eq!(latest.len(), 2);
        let found = step_of_request(&[step("a", 2.0, "running")], "r:a:2").expect("the step");
        assert_eq!(found.id, "a-2");
        assert!(step_of_request(&[step("a", 2.0, "running")], "r:a:1").is_none());
    }

    #[test]
    fn output_errors_and_picture_types_follow_typescript() {
        assert_eq!(output_error(Some("gone")), text("error.workflow.outputConnectionOff"));
        assert_eq!(output_error(None), text("error.workflow.outputUncertain"));
        assert_eq!(picture_type("/a/B.JPG"), Some("image/jpeg"));
        assert_eq!(picture_type("C:\\x\\shot.webp"), Some("image/webp"));
        assert_eq!(picture_type("notes.txt"), None);
        assert_eq!(picture_type("noext"), None);
    }

    #[test]
    fn a_plan_step_input_becomes_a_new_step() {
        let input = json!({ "workflowId": "w", "runId": "r", "nodeId": "n", "kind": "llm", "requestId": "r:n:1",
            "agentId": null, "status": "running", "input": "hi", "settings": {}, "sources": [] });
        let step = new_step_of(&input);
        assert_eq!((step.run_id.as_deref(), step.status.as_str(), step.input.as_str()), (Some("r"), "running", "hi"));
        assert_eq!(step.settings, Some(json!({})));
        let end = step_end_of(&json!({ "status": "done", "output": "x", "branch": "yes" }));
        assert_eq!((end.output.as_deref(), end.branch.as_deref()), (Some("x"), Some("yes")));
    }
}
