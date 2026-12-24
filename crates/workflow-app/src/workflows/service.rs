//! `Workflows` (src/backend/workflows/workflows.ts, made by `createWorkflows` in application-services.ts) as the
//! `workflows` channels use it, and the workflow folders (`WorkflowFoldersService`, src/main/workflow-folders-service.ts).
//!
//! The other services come from `AppServices` at each call: the agent service (`changed`, `rearm`, the media
//! accounts, the mailbox's drafts and deliveries) and the host's events (`rotateWorkflowSecret`). Two dependencies are
//! late-bound here because the shared services have no slot for them: the app's time zone
//! ([`Workflows::set_timezone`], `serverTimezone.effective()`) and the GitHub side ([`Workflows::set_github`]).
use super::engine::{Engine, GitHubFailure};
use super::folders::{Action, FolderStore};
use super::runs::{Run, Runs, Step, StepEnd};
use super::store::{Store, StoreOptions, missing, missing_error, node_timezone, refused_error};
use super::text::text;
use crate::db::Database;
use crate::fail::{Failure, Outcome};
use crate::{Emit, js};
use async_trait::async_trait;
use codebot_app_services::{AppServices, ServiceError};
use codebot_db::store::CodeBotDb;
use codebot_workflows::github::{trigger_repositories, without_stale_repositories};
use codebot_workflows::schedule::{normalize_schedule, validate_schedule};
use serde_json::{Value, json};
use std::collections::HashSet;
use std::path::Path;
use std::sync::{Arc, Mutex, PoisonError, RwLock};

/// `WORKFLOW_PICTURE_TYPES`.
pub const PICTURE_TYPES: &[&str] = &["image/png", "image/jpeg", "image/webp"];

/// The app's time zone now (`serverTimezone.effective()`).
pub type Timezone = Arc<dyn Fn() -> String + Send + Sync>;

/// The GitHub side of the workflows that other services give (application-services.ts): the connector's catalog
/// (`githubConnector.workflowCatalog()`), the repository options of the GitHub REST client
/// (`workflowGitHubDirectory(...).options`, a failure as a `WorkflowStoreError` "refused") and the relay's list of
/// watched repositories (`githubRelay.setRepositories`). Not bound: the calls fail as a not-ready app, nothing is
/// watched.
#[async_trait]
#[allow(unused_variables)]
pub trait WorkflowGitHub: Send + Sync {
    /// `github.catalog()`: `WorkflowGitHubCatalog`.
    async fn catalog(&self) -> Outcome<Value> {
        Err(ServiceError::not_ready().into())
    }

    /// `github.options(repository)`: `WorkflowGitHubRepositoryOptions`.
    async fn options(&self, repository: &str) -> Outcome<Value> {
        Err(ServiceError::not_ready().into())
    }

    /// `watchGitHub(repositories)`.
    fn watch(&self, repositories: Vec<String>) {}

    /// `dependencies.githubApi` is bound (the GitHub REST client of the connector).
    fn api(&self) -> bool {
        false
    }

    /// `githubApp()`: the GitHub app's slug (`githubAppConfig()?.slug ?? null`).
    fn app_slug(&self) -> Option<String> {
        None
    }

    /// `githubApi.attachFiles(change)`: the change with its files uploaded (never fails).
    async fn attach_files(&self, change: Value) -> Value {
        change
    }

    /// `githubApi.change(change)`: `WorkflowGitHubChangeResult`.
    async fn change(&self, change: Value) -> Result<Value, GitHubFailure> {
        Err(GitHubFailure::not_connected())
    }

    /// `githubApi.recentEvents(repository, event)`: `WorkflowGitHubRecentEvent[]` (`{ event, body }`).
    async fn recent_events(&self, repository: &str, event: &str) -> Result<Vec<Value>, GitHubFailure> {
        Err(GitHubFailure::not_connected())
    }
}

struct NoGitHub;

impl WorkflowGitHub for NoGitHub {}

/// `localTimezone()`: the system zone, else UTC (`Intl.DateTimeFormat().resolvedOptions().timeZone || "UTC"`).
pub fn system_timezone() -> String {
    jiff::tz::TimeZone::system()
        .iana_name()
        .and_then(codebot_workflows::zone::resolved_name)
        .unwrap_or_else(|| "UTC".to_owned())
}

/// Ids in the order they are made, for the parity tests (see [`set_test_ids`]); `0` is off.
static TEST_IDS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Tests only: the store ids count up (`00000000-0000-4000-8000-000000000001`, ...) so that rows made in the same
/// millisecond are read back in the order they were made, as in the TypeScript recording.
pub fn set_test_ids(on: bool) {
    TEST_IDS.store(u64::from(on), std::sync::atomic::Ordering::SeqCst);
}

pub(super) fn new_id() -> String {
    match TEST_IDS.fetch_update(std::sync::atomic::Ordering::SeqCst, std::sync::atomic::Ordering::SeqCst, |n| {
        (n > 0).then_some(n + 1)
    }) {
        Ok(n) => format!("00000000-0000-4000-8000-{n:012x}"),
        Err(_) => uuid::Uuid::new_v4().to_string(),
    }
}

fn read<T: Clone>(slot: &RwLock<T>) -> T {
    slot.read().unwrap_or_else(PoisonError::into_inner).clone()
}

pub struct WorkflowsConfig {
    pub db: Database,
    pub services: AppServices,
    /// Sends an app event to the windows (the `agent:event` of a change when the agent service has no renderer).
    pub emit: Emit,
}

pub struct Workflows {
    pub(super) db: Database,
    pub(super) services: AppServices,
    pub(super) emit: Emit,
    pub(super) folders: FolderStore,
    pub(super) timezone: RwLock<Timezone>,
    pub(super) github: RwLock<Arc<dyn WorkflowGitHub>>,
    /// `queuedSteps`: agent steps shown as waiting in their agent's queue.
    pub(super) queued_steps: Mutex<HashSet<String>>,
    /// Schedule triggers (`workflowId/nodeId`) whose next time could not be computed; the pass retries them later.
    pub(super) schedule_problems: Mutex<HashSet<String>>,
    /// `lock`: one engine change at a time (`locked`).
    pub(super) lock: tokio::sync::Mutex<()>,
    /// The run engine's own state (engine.rs).
    pub(super) engine: Engine,
    /// The app's version and the secret check of `workflows:export-file` (file_export.rs).
    pub(super) export_side: RwLock<Option<super::file_export::ExportSide>>,
}

impl Workflows {
    pub fn new(config: WorkflowsConfig) -> Arc<Self> {
        let folders = FolderStore::new(config.db.user_data());
        Arc::new(Self {
            db: config.db,
            services: config.services,
            emit: config.emit,
            folders,
            timezone: RwLock::new(Arc::new(system_timezone)),
            github: RwLock::new(Arc::new(NoGitHub)),
            queued_steps: Mutex::default(),
            schedule_problems: Mutex::default(),
            lock: tokio::sync::Mutex::new(()),
            engine: Engine::default(),
            export_side: RwLock::new(None),
        })
    }

    /// Binds `serverTimezone.effective()` (the host settings' chosen zone, else the system zone).
    pub fn set_timezone(&self, timezone: Timezone) {
        *self.timezone.write().unwrap_or_else(PoisonError::into_inner) = timezone;
    }

    /// Binds the GitHub side (connector catalog, repository options, relay watch list).
    pub fn set_github(&self, github: Arc<dyn WorkflowGitHub>) {
        *self.github.write().unwrap_or_else(PoisonError::into_inner) = github;
    }

    pub fn user_data(&self) -> &Path {
        self.db.user_data()
    }

    /// The bound GitHub side.
    pub(super) fn github_side(&self) -> Arc<dyn WorkflowGitHub> {
        read(&self.github)
    }

    pub(super) fn zone(&self) -> String {
        read(&self.timezone)()
    }

    /// Runs `work` on the database, on a blocking thread.
    pub(super) async fn blocking<T: Send + 'static>(
        self: &Arc<Self>,
        work: impl FnOnce(&Workflows, &CodeBotDb) -> Outcome<T> + Send + 'static,
    ) -> Outcome<T> {
        let this = Arc::clone(self);
        tokio::task::spawn_blocking(move || this.db.run(|db| work(&this, db)))
            .await
            .unwrap_or_else(|_| Err(Failure::text(text("error.app.notReady"))))
    }

    pub(super) fn store<'a>(
        &'a self,
        db: &'a CodeBotDb,
        zone: &'a dyn Fn() -> String,
        problem: &'a dyn Fn(&str) -> bool,
    ) -> Store<'a> {
        Store::new(db, StoreOptions { create_id: &new_id, timezone: zone, schedule_problem: problem })
    }

    /// Marks or clears the problem of a schedule trigger (`workflowId/nodeId`).
    pub(super) fn set_schedule_problem(&self, key: &str, problem: bool) {
        let mut set = self.schedule_problems.lock().unwrap_or_else(PoisonError::into_inner);
        if problem {
            set.insert(key.to_owned());
        } else {
            set.remove(key);
        }
    }

    pub(super) fn has_schedule_problem(&self, key: &str) -> bool {
        self.schedule_problems.lock().unwrap_or_else(PoisonError::into_inner).contains(key)
    }

    pub(super) fn with_store<T>(&self, db: &CodeBotDb, work: impl FnOnce(&Store<'_>) -> Outcome<T>) -> Outcome<T> {
        let zone = || self.zone();
        let problem = |key: &str| self.has_schedule_problem(key);
        work(&self.store(db, &zone, &problem))
    }

    /// `workflowStore.workflowsOfAgent(agentId)` (blocking).
    pub fn workflows_of_agent(&self, agent_id: &str) -> Outcome<Vec<String>> {
        self.db.run(|db| self.with_store(db, |store| store.workflows_of_agent(agent_id)))
    }

    pub(super) fn runs<'a>(db: &'a CodeBotDb) -> Runs<'a> {
        Runs::new(db, &new_id)
    }

    // ---------------------------------------------------------------------------------------------------- effects

    /// `changed(workflowId, agentId?)`: `notifyWorkflowsChanged`.
    pub fn changed(&self, workflow_id: &str, agent_id: Option<&str>) {
        let mut event = json!({ "type": "workflows-changed", "workflowId": workflow_id });
        if let Some(agent_id) = agent_id {
            event["agentId"] = json!(agent_id);
        }
        self.agent_event(event);
    }

    pub(super) fn agent_event(&self, event: Value) {
        if !self.services.agents().emit_event(event.clone(), None) {
            (self.emit)("agent:event", json!({ "serverId": "local", "event": event }));
        }
    }

    /// `rearm()`: `armRoutines()`.
    pub(super) fn rearm(&self) {
        self.services.agents().arm_routines();
    }

    /// `watchedRepositories()`: the repositories of the GitHub triggers of the running workflows, once each.
    pub fn watched_repositories(&self, db: &CodeBotDb) -> Outcome<Vec<String>> {
        let listed = self.with_store(db, |store| store.list_with_graphs())?;
        let mut repositories: Vec<String> = Vec::new();
        for item in &listed {
            if item["summary"]["paused"] == Value::Bool(true) || item["needsNewerApp"] == Value::Bool(true) {
                continue;
            }
            for node in item["graph"]["nodes"].as_array().into_iter().flatten() {
                let found = trigger_repositories(node);
                let event = &node["fields"]["event"];
                if found.is_empty() || !super::contract::one_of(super::github::EVENTS, event) {
                    continue;
                }
                for repository in found {
                    if !repositories.contains(&repository) {
                        repositories.push(repository);
                    }
                }
            }
        }
        Ok(repositories)
    }

    /// `watchGitHub()`: a failed read is logged.
    pub(super) fn watch_github(&self, db: &CodeBotDb) {
        let github = read(&self.github);
        match self.watched_repositories(db) {
            Ok(repositories) => github.watch(repositories),
            Err(error) => tracing::warn!(cause = %error.message, "The GitHub triggers could not be read for the GitHub route."),
        }
    }

    /// `watchGitHub()` at the start: the relay watches the triggers that are there already.
    pub async fn watch_github_now(self: &Arc<Self>) {
        let watched = self.blocking(|this, db| {
            this.watch_github(db);
            Ok(())
        });
        if let Err(failure) = watched.await {
            tracing::warn!(cause = %failure.message, "The GitHub triggers were not read.");
        }
    }

    /// `changed`, `rearm()` and `watchGitHub()` after a change of a workflow's triggers.
    pub(super) fn announce(&self, db: &CodeBotDb, workflow_id: &str, agent_id: Option<&str>) {
        self.changed(workflow_id, agent_id);
        self.rearm();
        self.watch_github(db);
    }

    /// `prepareGraph(graph)`: the schedules normalized and checked (`prepareWorkflowSchedules`), then the GitHub
    /// repositories that are no longer chosen dropped (`withoutStaleGitHubRepositories`).
    pub(super) fn prepare_graph(&self, graph: &Value, now_ms: i64) -> Outcome<Value> {
        let timezone = self.zone();
        let mut graph = graph.clone();
        let scheduled = |node: &Value| node.get("schedule").is_some_and(|schedule| !schedule.is_null());
        if let Some(nodes) = graph.get_mut("nodes").and_then(Value::as_array_mut)
            && nodes.iter().any(scheduled)
        {
            for node in nodes.iter_mut().filter(|node| scheduled(node)) {
                let zone = node_timezone(node).unwrap_or_else(|| timezone.clone());
                let schedule = normalize_schedule(&node["schedule"], now_ms);
                validate_schedule(&schedule, &zone).map_err(|error| Failure::text(error.message()))?;
                node["schedule"] = schedule;
            }
        }
        Ok(without_stale_repositories(&graph))
    }

    /// `settle(step, end)`: true when an open step ended.
    pub(super) fn settle(&self, db: &CodeBotDb, step: &Step, end: &StepEnd) -> Outcome<bool> {
        self.queued_steps.lock().unwrap_or_else(PoisonError::into_inner).remove(&step.id);
        let ended = Self::runs(db).settle_step(&step.id, end, js::now_ms())?;
        if ended {
            self.changed(&step.workflow_id, None);
        }
        Ok(ended)
    }

    /// `stopNow(step)`: the step's delivery stopped (a failure is logged), the step stopped.
    pub(super) async fn stop_now(self: &Arc<Self>, step: Step) -> Outcome<()> {
        if let (Some(delivery_id), Some(agent_id)) = (&step.delivery_id, &step.agent_id)
            && let Err(failure) = self.services.agents().stop_workflow_delivery(agent_id, delivery_id).await
        {
            tracing::warn!(step_id = %step.id, cause = %failure.message, "A workflow step's delivery did not stop.");
        }
        self.abort_work(&step.id);
        self.blocking(move |this, db| this.settle(db, &step, &StepEnd::stopped()).map(|_| ())).await
    }

    /// The ids of the steps that `shownStep` shows as waiting: agent steps whose delivery is still queued.
    pub(super) async fn queued_ids<'a>(&self, steps: impl Iterator<Item = &'a Step>) -> HashSet<String> {
        let agents = self.services.agents();
        let mut queued = HashSet::new();
        for step in steps {
            if step.kind != "agent" || step.status != "running" {
                continue;
            }
            let Some(delivery_id) = &step.delivery_id else { continue };
            if agents.workflow_delivery(delivery_id).await.is_some_and(|delivery| delivery["status"] == "queued") {
                queued.insert(step.id.clone());
            }
        }
        queued
    }

    /// `shownStep(step)`.
    pub(super) fn shown(&self, step: &Step, queued: &HashSet<String>) -> Value {
        let mut shown = step.public();
        if queued.contains(&step.id) {
            self.queued_steps.lock().unwrap_or_else(PoisonError::into_inner).insert(step.id.clone());
            shown["waiting"] = Value::Bool(true);
        }
        shown
    }

    /// `runDetail(run)` from the run and its steps.
    pub(super) async fn run_detail(&self, run: &Run, steps: &[Step]) -> Value {
        let queued = self.queued_ids(steps.iter()).await;
        let steps: Vec<Value> = steps.iter().map(|step| self.shown(step, &queued)).collect();
        json!({ "run": run.public(), "steps": steps })
    }

    // ---------------------------------------------------------------------------------------------------- the channels

    /// `list()`.
    pub async fn list(self: &Arc<Self>) -> Outcome<Value> {
        self.blocking(|this, db| Ok(Value::Array(this.with_store(db, |store| store.list())?))).await
    }

    /// `get(workflowId)`.
    pub async fn get(self: &Arc<Self>, workflow_id: String) -> Outcome<Value> {
        self.blocking(move |this, db| this.with_store(db, |store| store.require_detail(&workflow_id))).await
    }

    /// `create(input)`: `{ title, graph?, paused? }`.
    pub async fn create(self: &Arc<Self>, input: Value) -> Outcome<Value> {
        self.create_with(input, true).await
    }

    pub async fn create_copy(self: &Arc<Self>, input: Value) -> Outcome<Value> {
        self.create_with(input, false).await
    }

    async fn create_with(self: &Arc<Self>, input: Value, new_values: bool) -> Outcome<Value> {
        self.blocking(move |this, db| {
            let graph = match input.get("graph") {
                Some(graph) => Some(this.prepare_graph(graph, js::now_ms())?),
                None => None,
            };
            let title = input["title"].as_str().unwrap_or_default();
            let paused = input.get("paused") == Some(&Value::Bool(true));
            let detail = this.with_store(db, |store| store.create(title, graph.as_ref(), paused, js::now_ms(), new_values))?;
            let workflow_id = detail["summary"]["id"].as_str().unwrap_or_default().to_owned();
            this.announce(db, &workflow_id, None);
            Ok(detail)
        })
        .await
    }

    /// `rename({ workflowId, title })`.
    pub async fn rename(self: &Arc<Self>, input: Value) -> Outcome<Value> {
        self.blocking(move |this, db| {
            let workflow_id = input["workflowId"].as_str().unwrap_or_default();
            let title = input["title"].as_str().unwrap_or_default();
            let summary = this.with_store(db, |store| store.rename(workflow_id, title, js::now_ms()))?;
            this.changed(summary["id"].as_str().unwrap_or_default(), None);
            Ok(summary)
        })
        .await
    }

    /// `setPaused({ workflowId, paused })`.
    pub async fn set_paused(self: &Arc<Self>, input: Value) -> Outcome<Value> {
        self.blocking(move |this, db| {
            let workflow_id = input["workflowId"].as_str().unwrap_or_default();
            let paused = input["paused"] == Value::Bool(true);
            let summary = this.with_store(db, |store| store.set_paused(workflow_id, paused, js::now_ms()))?;
            this.announce(db, summary["id"].as_str().unwrap_or_default(), None);
            Ok(summary)
        })
        .await
    }

    /// `remove(workflowId)`: its open steps stopped, then the workflow removed.
    pub async fn remove(self: &Arc<Self>, workflow_id: String) -> Outcome<Value> {
        let _turn = self.lock.lock().await;
        let id = workflow_id.clone();
        let open = self.blocking(move |_, db| Self::runs(db).open_steps()).await?;
        for step in open.into_iter().filter(|step| step.workflow_id == id) {
            let _ = self.stop_now(step).await;
        }
        self.blocking(move |this, db| {
            if this.with_store(db, |store| store.remove(&workflow_id, js::now_ms()))? {
                this.announce(db, &workflow_id, None);
            }
            Ok(Value::Null)
        })
        .await
    }

    /// `saveGraph({ workflowId, baseRevision, graph })`.
    pub async fn save_graph(self: &Arc<Self>, input: Value) -> Outcome<Value> {
        self.blocking(move |this, db| {
            let workflow_id = input["workflowId"].as_str().unwrap_or_default();
            let base_revision = input["baseRevision"].as_f64().unwrap_or_default();
            let graph = this.prepare_graph(&input["graph"], js::now_ms())?;
            let result = this.with_store(db, |store| store.save_graph(workflow_id, base_revision, &graph, js::now_ms()))?;
            if result["ok"] == Value::Bool(true) {
                this.announce(db, workflow_id, None);
            }
            Ok(result)
        })
        .await
    }

    /// `versions(workflowId)`.
    pub async fn versions(self: &Arc<Self>, workflow_id: String) -> Outcome<Value> {
        self.blocking(move |this, db| {
            this.with_store(db, |store| {
                store.require_detail(&workflow_id)?;
                Ok(Value::Array(store.versions(&workflow_id)?))
            })
        })
        .await
    }

    /// `versionGraph({ workflowId, versionId })`.
    pub async fn version_graph(self: &Arc<Self>, input: Value) -> Outcome<Value> {
        self.blocking(move |this, db| {
            let workflow_id = input["workflowId"].as_str().unwrap_or_default();
            let version_id = input["versionId"].as_str().unwrap_or_default();
            this.with_store(db, |store| store.version_graph(workflow_id, version_id))?
                .ok_or_else(|| missing_error("error.workflow.versionMissing"))
        })
        .await
    }

    /// `restoreVersion({ workflowId, versionId })`.
    pub async fn restore_version(self: &Arc<Self>, input: Value) -> Outcome<Value> {
        self.blocking(move |this, db| {
            let workflow_id = input["workflowId"].as_str().unwrap_or_default();
            let version_id = input["versionId"].as_str().unwrap_or_default();
            let detail = this.with_store(db, |store| store.restore_version(workflow_id, version_id, js::now_ms()))?;
            this.announce(db, workflow_id, None);
            Ok(detail)
        })
        .await
    }

    /// `runs({ workflowId, before?, limit })`.
    pub async fn runs_page(self: &Arc<Self>, input: Value) -> Outcome<Value> {
        let page = self
            .blocking(move |this, db| {
                let workflow_id = input["workflowId"].as_str().unwrap_or_default();
                this.with_store(db, |store| store.require_detail(workflow_id))?;
                let limit = input["limit"].as_f64().unwrap_or_default() as i64;
                Self::runs(db).page(workflow_id, input.get("before").and_then(Value::as_str), limit)
            })
            .await?;
        let queued = self.queued_ids(page.steps()).await;
        Ok(page.render(&mut |step| self.shown(step, &queued)))
    }

    /// `run(runId)`.
    pub async fn run(self: &Arc<Self>, run_id: String) -> Outcome<Value> {
        let found = self
            .blocking(move |_, db| {
                let runs = Self::runs(db);
                let Some(run) = runs.run(&run_id)? else {
                    return Err(missing_error("error.workflow.runMissing"));
                };
                let steps = runs.steps(&run.id)?;
                Ok((run, steps))
            })
            .await?;
        Ok(self.run_detail(&found.0, &found.1).await)
    }

    /// `stepSettings(stepId)`: `{ settings, sources }`.
    pub async fn step_settings(self: &Arc<Self>, step_id: String) -> Outcome<Value> {
        self.blocking(move |_, db| {
            let step = Self::runs(db).step(&step_id)?.ok_or_else(|| missing_error("error.workflow.stepMissing"))?;
            Ok(json!({ "settings": step.settings, "sources": step.sources }))
        })
        .await
    }

    /// `workflowOf({ runId } | { stepId })` (for the Team API routes): `{ workflowId, agentIds }` of the run (the
    /// step's run for a step): `graphAgentIds(run.graph)` plus the step's agent; `None` when neither is found.
    pub async fn workflow_of(self: &Arc<Self>, run_id: Option<&str>, step_id: Option<&str>) -> Outcome<Option<Value>> {
        let (run_id, step_id) = (run_id.map(str::to_owned), step_id.map(str::to_owned));
        self.blocking(move |_, db| {
            let runs = Self::runs(db);
            let step = match &step_id {
                Some(step_id) => runs.step(step_id)?,
                None => None,
            };
            let run_id = run_id.or_else(|| step.as_ref().and_then(|step| step.run_id.clone()));
            let run = match &run_id {
                Some(run_id) => runs.run(run_id)?,
                None => None,
            };
            let Some(workflow_id) =
                step.as_ref().map(|step| step.workflow_id.clone()).or_else(|| run.as_ref().map(|run| run.workflow_id.clone()))
            else {
                return Ok(None);
            };
            let nodes = run.as_ref().and_then(|run| run.graph["nodes"].as_array().cloned()).unwrap_or_default();
            let mut agent_ids: Vec<String> = Vec::new();
            for agent_id in nodes.iter().filter_map(super::contract::node_agent_id).chain(step.and_then(|step| step.agent_id)) {
                if !agent_ids.contains(&agent_id) {
                    agent_ids.push(agent_id);
                }
            }
            Ok(Some(json!({ "workflowId": workflow_id, "agentIds": agent_ids })))
        })
        .await
    }

    /// `listWithGraphs()` (for the Team API routes): `[{ summary, graph, needsNewerApp? }]`.
    pub async fn list_with_graphs(self: &Arc<Self>) -> Outcome<Vec<Value>> {
        self.blocking(|this, db| this.with_store(db, |store| store.list_with_graphs())).await
    }

    /// `githubHistory(workflowId)`.
    pub async fn github_history(self: &Arc<Self>, workflow_id: String) -> Outcome<Value> {
        self.blocking(move |this, db| {
            this.with_store(db, |store| store.require_detail(&workflow_id))?;
            super::github::history(db, &workflow_id)
        })
        .await
    }

    /// `keepPicture(draftId)`: the kept picture's attachment id.
    pub async fn keep_picture(&self, draft_id: String) -> Outcome<Value> {
        let kept = self.services.agents().keep_workflow_picture(&draft_id, PICTURE_TYPES).await?;
        match kept.as_str() {
            "missing" => Err(missing_error("error.workflow.pictureMissing")),
            "type" => Err(refused_error("error.workflow.pictureType")),
            _ => Ok(Value::String(kept)),
        }
    }

    /// `mediaProviders()`.
    pub async fn media_providers(&self) -> Outcome<Value> {
        Ok(self.services.agents().workflow_media_providers().await)
    }

    /// `mediaCredits()`.
    pub async fn media_credits(&self) -> Outcome<Value> {
        Ok(self.services.agents().workflow_media_credits(None).await?)
    }

    /// `mediaCatalog()`.
    pub async fn media_catalog(&self) -> Outcome<Value> {
        Ok(self.services.agents().workflow_media_catalog(None).await?)
    }

    /// `mediaPrice(request)`.
    pub async fn media_price(&self, request: Value) -> Outcome<Value> {
        Ok(self.services.agents().workflow_media_price(request).await?)
    }

    /// The host events' `rotateWorkflowSecret({ workflowId, nodeId })`.
    pub async fn rotate_webhook_secret(&self, input: Value) -> Outcome<Value> {
        let workflow_id = input["workflowId"].as_str().unwrap_or_default();
        let node_id = input["nodeId"].as_str().unwrap_or_default();
        Ok(self.services.host().rotate_workflow_secret(workflow_id, node_id).await?)
    }

    /// `github.catalog()`.
    pub async fn github_catalog(&self) -> Outcome<Value> {
        read(&self.github).catalog().await
    }

    /// `github.options(repository)`.
    pub async fn github_options(&self, input: Value) -> Outcome<Value> {
        read(&self.github).options(input["repository"].as_str().unwrap_or_default()).await
    }

    fn workflow_ids(&self, db: &CodeBotDb) -> Outcome<HashSet<String>> {
        let listed = self.with_store(db, |store| store.list())?;
        Ok(listed.iter().filter_map(|summary| summary["id"].as_str().map(str::to_owned)).collect())
    }

    /// `workflowFolders.read()`.
    pub async fn folders(self: &Arc<Self>) -> Outcome<Value> {
        let ids = self.blocking(|this, db| this.workflow_ids(db)).await?;
        let this = Arc::clone(self);
        tokio::task::spawn_blocking(move || this.folders.snapshot(&ids))
            .await
            .unwrap_or_else(|_| Err(Failure::text(text("error.app.notReady"))))
    }

    /// `workflowFolders.change(action)`: the change listener emits `workflow-folders-changed`.
    pub async fn folder_action(self: &Arc<Self>, action: Action) -> Outcome<Value> {
        let ids = self.blocking(|this, db| this.workflow_ids(db)).await?;
        let this = Arc::clone(self);
        let (snapshot, changed) = tokio::task::spawn_blocking(move || this.folders.mutate(&action, &ids))
            .await
            .unwrap_or_else(|_| Err(Failure::text(text("error.app.notReady"))))?;
        if changed {
            self.agent_event(json!({ "type": "workflow-folders-changed" }));
        }
        Ok(snapshot)
    }

    /// `workflowFolders.getSnapshot({ workflowIds })` for the storage scan's file owners (`workflowFiles`).
    pub fn folder_snapshot(&self, workflow_ids: &HashSet<String>) -> Outcome<Value> {
        self.folders.snapshot(workflow_ids)
    }

    /// A missing workflow's error (`detailOf`), for the callers of other groups.
    pub fn missing_workflow() -> Failure {
        missing()
    }
}
