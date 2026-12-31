//! `routeWorkflows` of `team-api/route-workflows.ts` (owner SRV2): the workflow routes of a peer, over the app's
//! workflows ([`TeamWorkflows`]) and the agent view of the request ([`AgentView`], `workflow-visibility.ts`).
//!
//! Without the port every workflow path answers 400 `error.workflow.serverTooOld`, as a TS host without
//! `options.workflows`. The checks run in the TS order: the capability gates, then the body, then the visibility.
use std::collections::HashMap;
use std::sync::Arc;

use async_trait::async_trait;
use codebot_team::error::HttpError;
use codebot_team::framing::MAX_JSON_FRAME_BYTES;
use codebot_team::host::string_field;
use codebot_team::js::{stringify, utf16_len};
use serde_json::{Map, Value, json};

use super::agent_view::{AgentView, is_peer_hidden_provider, require_admin};
use super::{RouteAnswer, RouteRequest, js_slice, service_error};
use crate::texts::text;

pub const WORKFLOWS: &str = "workflows-v1";
pub const GITHUB: &str = "workflows-github-v1";
pub const MEDIA: &str = "workflows-media-v1";
pub const SUNRA: &str = "workflows-sunra-v1";
pub const HIGGSFIELD: &str = "workflows-higgsfield-v1";
pub const MEDIA_CATALOG: &str = "workflows-media-catalog-v1";
pub const MEDIA_CATALOG_V2: &str = "workflows-media-catalog-v2";
pub const MEDIA_ACCOUNT: &str = "workflows-media-service-account-v1";
pub const STEP_SETTINGS: &str = "workflows-step-settings-v1";
pub const PAUSE: &str = "workflows-pause-v1";
pub const PORTABLE: &str = "workflows-portable-v1";
/// The messages of a chat platform as a start of a workflow: it also needs the places of the routine results.
pub const CHATS: &str = "workflows-chats-v1";
pub const FOLDERS: &str = "workflow-folders-v1";
/// Graph features a peer may use once the host has workflows (no routes of their own).
const CHANNELS: &str = "workflows-channels-v1";
const AGENT_FILES: &str = "workflows-agent-files-v1";
const ANSWERS: &str = "workflows-answers-v1";
const MEDIA_STEP_ACCOUNT: &str = "workflows-media-account-v1";
const MEDIA_TRANSPARENT: &str = "workflows-media-transparent-v1";
const MEDIA_SIZE: &str = "workflows-media-size-v1";

/// `WORKFLOWS_ROUTES`.
const ROUTES: &[&str] = &[
    "/v1/workflows/list",
    "/v1/workflows/get",
    "/v1/workflows/create",
    "/v1/workflows/rename",
    "/v1/workflows/delete",
    "/v1/workflows/save-graph",
    "/v1/workflows/versions",
    "/v1/workflows/version-graph",
    "/v1/workflows/restore-version",
    "/v1/workflows/start-run",
    "/v1/workflows/run-step",
    "/v1/workflows/stop-step",
    "/v1/workflows/stop-run",
    "/v1/workflows/retry-step",
    "/v1/workflows/decide",
    "/v1/workflows/runs",
    "/v1/workflows/run",
    "/v1/workflows/rotate-webhook-secret",
];
const GITHUB_ROUTES: &[&str] = &[
    "/v1/workflows/github/catalog",
    "/v1/workflows/github/options",
    "/v1/workflows/github/history",
    "/v1/workflows/github/run-last-event",
];
const MEDIA_ROUTES: &[&str] = &["/v1/workflows/media/keep-picture"];
const SUNRA_ROUTES: &[&str] = &["/v1/workflows/media/providers", "/v1/workflows/media/credits"];
const HIGGSFIELD_ROUTES: &[&str] =
    &["/v1/workflows/media/higgsfield/providers", "/v1/workflows/media/higgsfield/credits"];
const MEDIA_CATALOG_ROUTES: &[&str] = &["/v1/workflows/media/catalog", "/v1/workflows/media/price"];
const MEDIA_CATALOG_V2_ROUTES: &[&str] = &["/v1/workflows/media/v2/catalog", "/v1/workflows/media/v2/price"];
const MEDIA_ACCOUNT_ROUTES: &[&str] = &["/v1/workflows/media/service-accounts", "/v1/workflows/media/service-credits"];
const STEP_SETTINGS_ROUTES: &[&str] = &["/v1/workflows/step-settings"];
const PAUSE_ROUTES: &[&str] = &["/v1/workflows/pause"];
const PORTABLE_ROUTES: &[&str] = &["/v1/workflows/export"];

/// `WORKFLOW_STEP_TEXT_LIMIT`.
const STEP_TEXT_LIMIT: usize = 32_000;
/// `WORKFLOW_RUN_STEP_LIMIT`.
const RUN_STEP_LIMIT: usize = 2_000;
/// `WEBRTC_FRAME_BODY_BUDGET`: three quarters of a v2 JSON frame.
const BODY_BUDGET: usize = MAX_JSON_FRAME_BYTES * 3 / 4;
/// `WORKFLOW_MEDIA_CATALOG_V1_ASPECTS`.
const CATALOG_V1_ASPECTS: &[&str] = &["1:1", "4:3", "16:9", "9:16", "4:5", "5:4"];
/// `WORKFLOW_GROUP_FIELDS` and `WORKFLOW_STEP_NAME_FIELD`: the fields that only change how a node is shown.
const DISPLAY_FIELDS: &[&str] = &["group", "groupName", "groupFolded", "stepName"];

/// A failed call of the workflows: a refused input (`parse(...)`), or a failure of the service with the reference
/// the Rust service gives (`code/missing`, `code/refused` for a `WorkflowStoreError`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WorkflowFailure {
    Input(String),
    Failed { message: String, reference: Option<String> },
}

impl WorkflowFailure {
    /// `runWorkflowEffect` (a store error: 404 when missing, else 400), then the catch of `#handle` (a [`service_error`]).
    pub fn into_http(self) -> HttpError {
        match self {
            Self::Input(message) => HttpError::new(400, message),
            Self::Failed { message, reference } => match reference.as_deref() {
                Some("code/missing") => HttpError::new(404, message),
                Some("code/refused") => HttpError::new(400, message),
                _ => service_error(500, message),
            },
        }
    }
}

type Done<T> = Result<T, HttpError>;

/// `options.workflows` (`TeamApiWorkflows`): the app's workflows by their channel names, plus the three methods
/// that are no channel.
#[async_trait]
pub trait TeamWorkflows: Send + Sync {
    /// The decoder of the app channel `channel` alone (`parseCreateWorkflow`, ...): the decoded input, or
    /// [`WorkflowFailure::Input`] with the decoder's text.
    fn parse(&self, channel: &str, payload: &Value) -> Result<Value, WorkflowFailure>;
    /// The app channel `channel` (`workflows:get`, ...) with the payload the renderer sends.
    async fn call(&self, channel: &str, payload: Value) -> Result<Value, WorkflowFailure>;
    /// `listWithGraphs()`: `[{ summary, graph, needsNewerApp? }]`.
    async fn list_with_graphs(&self) -> Result<Vec<Value>, WorkflowFailure>;
    /// `workflowOf({ runId } | { stepId })`: `{ workflowId, agentIds } | null`.
    async fn workflow_of(&self, run_id: Option<&str>, step_id: Option<&str>) -> Result<Option<Value>, WorkflowFailure>;
    /// `workflows.github` is set.
    fn has_github(&self) -> bool;
    /// `workflows.files` is set: the file of a workflow can go to another computer.
    fn has_files(&self) -> bool {
        false
    }
    /// `workflows.files.source(detail)`; `None` without `workflows.files`.
    async fn export_source(&self, detail: &Value) -> Option<Result<Value, WorkflowFailure>>;
}

/// The capabilities `#servedCapabilities` gives with `options.workflows` (and `options.workflowFolders`, which the
/// Rust workflows always have).
pub fn capabilities(workflows: &dyn TeamWorkflows) -> Vec<&'static str> {
    let mut served = vec![
        WORKFLOWS,
        FOLDERS,
        MEDIA,
        SUNRA,
        HIGGSFIELD,
        MEDIA_CATALOG,
        MEDIA_CATALOG_V2,
        MEDIA_ACCOUNT,
        STEP_SETTINGS,
        PAUSE,
        CHANNELS,
        AGENT_FILES,
        ANSWERS,
        MEDIA_STEP_ACCOUNT,
        MEDIA_TRANSPARENT,
        MEDIA_SIZE,
    ];
    if workflows.has_github() {
        served.push(GITHUB);
    }
    if workflows.has_files() {
        served.push(PORTABLE);
    }
    served
}

/// `graphAgentIds(graph)`.
pub fn graph_agent_ids(graph: &Value) -> Vec<String> {
    nodes(graph)
        .filter(|node| node["kind"] == "agent")
        .filter_map(|node| node["fields"]["agentId"].as_str().filter(|id| !id.is_empty()).map(str::to_string))
        .collect()
}

fn nodes(graph: &Value) -> impl Iterator<Item = &Value> {
    graph["nodes"].as_array().into_iter().flatten()
}

/// `placeOutputs(graph)`.
fn place_outputs(graph: &Value) -> HashMap<String, Value> {
    nodes(graph)
        .filter(|node| node["kind"] == "output" && node["fields"]["target"] == "channel")
        .map(|node| {
            let field = |name: &str| node["fields"].get(name).cloned().unwrap_or(Value::Null);
            (node["id"].as_str().unwrap_or_default().to_string(), json!([field("connectionId"), field("placeId")]))
        })
        .collect()
}

/// `adminNodes(graph)`.
fn admin_nodes(graph: &Value) -> HashMap<String, Value> {
    let empty = Map::new();
    nodes(graph)
        .filter(|node| {
            codebot_workflows::nodes::needs_admin(
                node["kind"].as_str().unwrap_or_default(),
                node["fields"].as_object().unwrap_or(&empty),
            )
        })
        .map(|node| {
            let fields = node["fields"].as_object().unwrap_or(&empty);
            let mut keys: Vec<&String> = fields.keys().filter(|key| !DISPLAY_FIELDS.contains(&key.as_str())).collect();
            keys.sort();
            let pairs: Vec<Value> = keys.into_iter().map(|key| json!([key, fields[key]])).collect();
            (node["id"].as_str().unwrap_or_default().to_string(), json!([node["kind"], pairs]))
        })
        .collect()
}

/// `Buffer.byteLength(JSON.stringify(value))`.
fn bytes_of(value: &Value) -> usize {
    stringify(value).len()
}

/// `fitted(value)`.
fn fitted(value: Value) -> Done<Value> {
    if bytes_of(&value) > BODY_BUDGET {
        return Err(HttpError::new(413, text("error.workflow.tooLargeToSend")));
    }
    Ok(value)
}

/// `clip(text)`.
fn clip(value: &Value) -> Value {
    match value.as_str() {
        Some(text) if utf16_len(text) > STEP_TEXT_LIMIT => Value::String(js_slice(text, STEP_TEXT_LIMIT)),
        _ => value.clone(),
    }
}

/// `memberStep(step)`.
fn member_step(step: &Value) -> Value {
    let mut step = step.clone();
    if let Some(map) = step.as_object_mut() {
        for key in ["output", "error"] {
            if let Some(value) = map.get(key).map(clip) {
                map.insert(key.into(), value);
            }
        }
    }
    step
}

/// `memberRun(detail)`.
fn member_run(detail: &Value) -> Value {
    let mut run = detail["run"].clone();
    if let Some(map) = run.as_object_mut()
        && let Some(error) = map.get("error").map(clip)
    {
        map.insert("error".into(), error);
    }
    let steps = detail["steps"].as_array().cloned().unwrap_or_default();
    let kept = &steps[steps.len().saturating_sub(RUN_STEP_LIMIT)..];
    json!({ "run": run, "steps": kept.iter().map(member_step).collect::<Vec<_>>() })
}

/// `trimmed(whole, lists)`: blanks the output and error of steps, list by list, until the answer fits.
/// `lists` are JSON pointers to the step arrays, in the order to blank.
fn trimmed(mut whole: Value, lists: &[String]) -> Done<Value> {
    let mut bytes = bytes_of(&whole);
    for pointer in lists {
        let count = whole.pointer(pointer).and_then(Value::as_array).map_or(0, Vec::len);
        for index in 0..count {
            if bytes <= BODY_BUDGET {
                return Ok(whole);
            }
            let Some(step) = whole.pointer_mut(&format!("{pointer}/{index}")) else { continue };
            let before = bytes_of(step);
            if let Some(map) = step.as_object_mut() {
                map.insert("output".into(), Value::Null);
                map.insert("error".into(), Value::Null);
            }
            bytes -= before - bytes_of(step);
        }
    }
    fitted(whole)
}

/// `fittedRun(detail)`.
fn fitted_run(detail: &Value) -> Done<Value> {
    trimmed(member_run(detail), &["/steps".to_string()])
}

/// `memberPage(page)`.
fn member_page(page: &Value) -> Done<Value> {
    let runs: Vec<Value> = page["runs"].as_array().into_iter().flatten().map(member_run).collect();
    let solo: Vec<Value> = page["soloSteps"].as_array().into_iter().flatten().map(member_step).collect();
    let count = runs.len();
    let result = json!({ "runs": runs, "soloSteps": solo, "nextBefore": page["nextBefore"] });
    let mut lists: Vec<String> = (0..count).rev().map(|index| format!("/runs/{index}/steps")).collect();
    lists.push("/soloSteps".into());
    trimmed(result, &lists)
}

/// `serviceCatalog(catalog)`.
fn service_catalog(catalog: &Value) -> Value {
    let models: Vec<Value> =
        catalog["models"].as_array().into_iter().flatten().filter(|model| model["provider"] != "codebot").cloned().collect();
    json!({ "models": models })
}

/// `catalogV1(catalog)`.
fn catalog_v1(catalog: &Value) -> Value {
    let models: Vec<Value> = service_catalog(catalog)["models"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|model| {
            let mut model = model.as_object()?.clone();
            for key in ["options", "inputs", "modes"] {
                model.remove(key);
            }
            let aspects: Vec<Value> = model
                .get("aspects")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter(|aspect| aspect.as_str().is_some_and(|aspect| CATALOG_V1_ASPECTS.contains(&aspect)))
                .cloned()
                .collect();
            if aspects.is_empty() {
                return None;
            }
            model.insert("aspects".into(), Value::Array(aspects));
            Some(Value::Object(model))
        })
        .collect();
    json!({ "models": models })
}

fn too_old() -> HttpError {
    HttpError::new(400, text("error.workflow.serverTooOld"))
}

/// `workflowMissing()`.
fn missing() -> HttpError {
    HttpError::new(404, text("error.workflow.missing"))
}

/// The visibility helpers of one request (`workflowVisibility(context, workflows, agents, hiddenAgentIds)`).
pub struct Visibility<'a> {
    pub workflows: &'a dyn TeamWorkflows,
    pub view: &'a AgentView,
    pub protocol: i64,
}

impl Visibility<'_> {
    /// `visibleAgents(agentIds, known)`.
    pub fn agents_visible(&self, agent_ids: &[String]) -> bool {
        agent_ids.iter().all(|id| !self.view.hidden.contains(id) && (self.view.admin || self.view.listed.contains(id)))
    }

    /// `visibleGraph(graph, known)`.
    pub fn graph_visible(&self, graph: &Value) -> bool {
        self.agents_visible(&graph_agent_ids(graph))
            && nodes(graph).all(|node| !is_peer_hidden_provider(node["fields"].get("provider"), self.protocol))
    }

    /// `requireUsable(graph, level)`.
    pub fn require_usable(&self, graph: &Value, level: &str) -> Done<()> {
        if !self.graph_visible(graph) {
            return Err(missing());
        }
        for agent_id in graph_agent_ids(graph) {
            self.view.require_level(&agent_id, level)?;
        }
        Ok(())
    }

    async fn call(&self, channel: &str, payload: Value) -> Done<Value> {
        self.workflows.call(channel, payload).await.map_err(WorkflowFailure::into_http)
    }

    /// `visibleDetail(workflowId)`.
    pub async fn visible_detail(&self, workflow_id: &str) -> Done<Value> {
        let detail = self.call("workflows:get", json!(workflow_id)).await?;
        if detail["needsNewerApp"] == Value::Bool(true) || !self.graph_visible(&detail["graph"]) {
            return Err(missing());
        }
        Ok(detail)
    }

    /// `usableDetail(workflowId, level)`.
    pub async fn usable_detail(&self, workflow_id: &str, level: &str) -> Done<Value> {
        let detail = self.visible_detail(workflow_id).await?;
        self.require_usable(&detail["graph"], level)?;
        Ok(detail)
    }

    fn step_visible(&self, step: &Value) -> bool {
        self.view.admin || step["agentId"].as_str().is_none_or(|agent| self.agents_visible(&[agent.to_string()]))
    }

    async fn run_visible(&self, detail: &Value) -> Done<bool> {
        if self.view.admin {
            return Ok(true);
        }
        let run_id = detail["run"]["id"].as_str();
        let scope = self.workflows.workflow_of(run_id, None).await.map_err(WorkflowFailure::into_http)?;
        let steps = detail["steps"].as_array().map_or(&[][..], Vec::as_slice);
        Ok(scope.is_some_and(|scope| self.agents_visible(&agent_ids(&scope))) && steps.iter().all(|step| self.step_visible(step)))
    }

    async fn visible_page(&self, mut page: Value) -> Done<Value> {
        if let Some(runs) = page.get_mut("runs").and_then(Value::as_array_mut) {
            let mut shown = Vec::with_capacity(runs.len());
            for run in std::mem::take(runs) {
                if self.run_visible(&run).await? {
                    shown.push(run);
                }
            }
            *runs = shown;
        }
        if let Some(steps) = page.get_mut("soloSteps").and_then(Value::as_array_mut) {
            steps.retain(|step| self.step_visible(step));
        }
        Ok(page)
    }

    /// The ids of the workflows the peer sees (`visibleWorkflowIds`) with every graph (`routeWorkflowFolders`).
    pub async fn listed(&self) -> Done<Vec<(Value, bool)>> {
        let all = self.workflows.list_with_graphs().await.map_err(WorkflowFailure::into_http)?;
        Ok(all
            .into_iter()
            .map(|item| {
                let shown = item["needsNewerApp"] != Value::Bool(true) && self.graph_visible(&item["graph"]);
                (item, shown)
            })
            .collect())
    }
}

/// `requireChange(before, after)`.
fn require_change(request: &RouteRequest<'_>, visibility: &Visibility<'_>, before: &Value, after: &Value) -> Done<()> {
    visibility.require_usable(before, "manage")?;
    visibility.require_usable(after, "manage")?;
    let old = place_outputs(before);
    for (node, place) in place_outputs(after) {
        if old.get(&node) != Some(&place) {
            require_admin(request)?;
        }
    }
    let old = admin_nodes(before);
    for (node, settings) in admin_nodes(after) {
        if old.get(&node) != Some(&settings) {
            require_admin(request)?;
        }
    }
    Ok(())
}

/// `parse(decode, body)` through the app channel's decoder: the refusal is 400 with its text.
fn parse(visibility: &Visibility<'_>, channel: &str, body: &Map<String, Value>) -> Done<Value> {
    visibility.workflows.parse(channel, &Value::Object(body.clone())).map_err(WorkflowFailure::into_http)
}

/// The decoded input's `workflowId` / `stepId`.
fn field(input: &Value, name: &str) -> String {
    input[name].as_str().unwrap_or_default().to_string()
}

/// `routeWorkflows(context, workflows, agents, hiddenAgentIds)`.
pub async fn route_workflows(
    request: &RouteRequest<'_>,
    workflows: Option<&Arc<dyn TeamWorkflows>>,
    view: &AgentView,
) -> Result<Option<RouteAnswer>, HttpError> {
    let path = request.path;
    let on = |routes: &[&str]| routes.contains(&path);
    let (github, media, sunra, higgsfield, catalog, catalog_v2, account, settings, pause, portable) = (
        on(GITHUB_ROUTES),
        on(MEDIA_ROUTES),
        on(SUNRA_ROUTES),
        on(HIGGSFIELD_ROUTES),
        on(MEDIA_CATALOG_ROUTES),
        on(MEDIA_CATALOG_V2_ROUTES),
        on(MEDIA_ACCOUNT_ROUTES),
        on(STEP_SETTINGS_ROUTES),
        on(PAUSE_ROUTES),
        on(PORTABLE_ROUTES),
    );
    let any = github || media || sunra || higgsfield || catalog || catalog_v2 || account || settings || pause || portable;
    if request.method != "POST" || !(any || on(ROUTES)) {
        return Ok(None);
    }
    let Some(workflows) = workflows.filter(|_| request.has(WORKFLOWS)) else { return Err(too_old()) };
    let gates = [
        (github, GITHUB, workflows.has_github()),
        (media, MEDIA, true),
        (sunra, SUNRA, true),
        (higgsfield, HIGGSFIELD, true),
        (catalog, MEDIA_CATALOG, true),
        (catalog_v2, MEDIA_CATALOG_V2, true),
        (account, MEDIA_ACCOUNT, true),
        (settings, STEP_SETTINGS, true),
        (pause, PAUSE, true),
        (portable, PORTABLE, workflows.has_files()),
    ];
    for (asked, capability, present) in gates {
        if asked && (!present || !request.has(capability)) {
            return Err(too_old());
        }
    }
    let body = request.body()?;
    let visibility = Visibility { workflows: workflows.as_ref(), view, protocol: request.protocol };
    let id = |field: &str| string_field(&body, field, false, codebot_team::host::IDENTIFIER_LIMIT);
    let json = |value: Value| Ok(Some(RouteAnswer::Json(200, value)));
    let member_detail = |detail: Value| -> Done<Value> {
        let mut detail = detail;
        if !view.admin
            && let Some(triggers) = detail.get_mut("triggers").and_then(Value::as_array_mut)
        {
            for trigger in triggers {
                if let Some(map) = trigger.as_object_mut() {
                    map.insert("webhookUrl".into(), Value::Null);
                }
            }
        }
        fitted(detail)
    };
    let sole_step = |step: Value| -> Done<Value> {
        if step["agentId"].as_str().is_some_and(|agent| view.hidden.contains(agent)) {
            return Err(HttpError::new(404, text("error.workflow.stepMissing")));
        }
        Ok(member_step(&step))
    };
    // `usableRunOf(ref)`.
    let usable_run_of = |run_id: Option<String>, step_id: Option<String>| {
        let visibility = &visibility;
        async move {
            let gone = || {
                HttpError::new(404, text(if run_id.is_some() { "error.workflow.runMissing" } else { "error.workflow.stepMissing" }))
            };
            let scope = workflows
                .workflow_of(run_id.as_deref(), step_id.as_deref())
                .await
                .map_err(WorkflowFailure::into_http)?
                .ok_or_else(gone)?;
            visibility.usable_detail(scope["workflowId"].as_str().unwrap_or_default(), "chat").await?;
            let agent_ids = agent_ids(&scope);
            if !visibility.agents_visible(&agent_ids) {
                return Err(gone());
            }
            for agent_id in &agent_ids {
                view.require_level(agent_id, "chat")?;
            }
            Ok::<(), HttpError>(())
        }
    };
    match path {
        "/v1/workflows/list" => {
            let summaries: Vec<Value> =
                visibility.listed().await?.into_iter().filter(|(_, shown)| *shown).map(|(item, _)| item["summary"].clone()).collect();
            return json(json!({ "workflows": summaries }));
        }
        "/v1/workflows/get" => return json(member_detail(visibility.visible_detail(&id("workflowId")?).await?)?),
        "/v1/workflows/create" => {
            let input = parse(&visibility, "workflows:create", &body)?;
            if let Some(graph) = input.get("graph").filter(|graph| !graph.is_null()) {
                let empty = json!({ "nodes": [], "edges": [], "strokes": [] });
                require_change(request, &visibility, &empty, graph)?;
            }
            return json(member_detail(visibility.call("workflows:create", Value::Object(body.clone())).await?)?);
        }
        "/v1/workflows/rename" => {
            let input = parse(&visibility, "workflows:rename", &body)?;
            let workflow_id = field(&input, "workflowId");
            visibility.usable_detail(&workflow_id, "manage").await?;
            return json(visibility.call("workflows:rename", Value::Object(body.clone())).await?);
        }
        "/v1/workflows/delete" => {
            let workflow_id = id("workflowId")?;
            visibility.usable_detail(&workflow_id, "manage").await?;
            visibility.call("workflows:delete", json!(workflow_id)).await?;
            return json(json!({}));
        }
        "/v1/workflows/save-graph" => {
            let input = parse(&visibility, "workflows:save-graph", &body)?;
            let workflow_id = field(&input, "workflowId");
            let current = visibility.visible_detail(&workflow_id).await?;
            require_change(request, &visibility, &current["graph"], &input["graph"])?;
            let result = visibility.call("workflows:save-graph", Value::Object(body.clone())).await?;
            if result["ok"] == Value::Bool(true) {
                return json(result);
            }
            if !visibility.graph_visible(&result["conflict"]["graph"]) {
                return Err(missing());
            }
            return json(json!({ "ok": false, "conflict": member_detail(result["conflict"].clone())? }));
        }
        "/v1/workflows/versions" => {
            let workflow_id = id("workflowId")?;
            visibility.visible_detail(&workflow_id).await?;
            let versions = visibility.call("workflows:versions", json!(workflow_id)).await?;
            return json(json!({ "versions": versions }));
        }
        "/v1/workflows/version-graph" => {
            let input = parse(&visibility, "workflows:version-graph", &body)?;
            let workflow_id = field(&input, "workflowId");
            visibility.visible_detail(&workflow_id).await?;
            let graph = visibility.call("workflows:version-graph", Value::Object(body.clone())).await?;
            if !visibility.graph_visible(&graph) {
                return Err(HttpError::new(404, text("error.workflow.versionMissing")));
            }
            return json(fitted(json!({ "graph": graph }))?);
        }
        "/v1/workflows/restore-version" => {
            let input = parse(&visibility, "workflows:restore-version", &body)?;
            let workflow_id = field(&input, "workflowId");
            let current = visibility.visible_detail(&workflow_id).await?;
            let graph = visibility.call("workflows:version-graph", Value::Object(body.clone())).await?;
            require_change(request, &visibility, &current["graph"], &graph)?;
            return json(member_detail(visibility.call("workflows:restore-version", Value::Object(body.clone())).await?)?);
        }
        "/v1/workflows/start-run" => {
            let input = parse(&visibility, "workflows:start-run", &body)?;
            let workflow_id = field(&input, "workflowId");
            visibility.usable_detail(&workflow_id, "chat").await?;
            return json(fitted_run(&visibility.call("workflows:start-run", Value::Object(body.clone())).await?)?);
        }
        "/v1/workflows/run-step" => {
            let input = parse(&visibility, "workflows:run-step", &body)?;
            let workflow_id = field(&input, "workflowId");
            visibility.usable_detail(&workflow_id, "chat").await?;
            return json(sole_step(visibility.call("workflows:run-step", Value::Object(body.clone())).await?)?);
        }
        "/v1/workflows/stop-step" => {
            let step_id = id("stepId")?;
            usable_run_of(None, Some(step_id.clone())).await?;
            visibility.call("workflows:stop-step", json!(step_id)).await?;
            return json(json!({}));
        }
        "/v1/workflows/stop-run" => {
            let run_id = id("runId")?;
            usable_run_of(Some(run_id.clone()), None).await?;
            visibility.call("workflows:stop-run", json!(run_id)).await?;
            return json(json!({}));
        }
        "/v1/workflows/retry-step" => {
            let input = parse(&visibility, "workflows:retry-step", &body)?;
            let step_id = field(&input, "stepId");
            usable_run_of(None, Some(step_id)).await?;
            return json(sole_step(visibility.call("workflows:retry-step", Value::Object(body.clone())).await?)?);
        }
        "/v1/workflows/decide" => {
            let input = parse(&visibility, "workflows:decide", &body)?;
            let step_id = field(&input, "stepId");
            usable_run_of(None, Some(step_id)).await?;
            visibility.call("workflows:decide", Value::Object(body.clone())).await?;
            return json(json!({}));
        }
        "/v1/workflows/runs" => {
            let input = parse(&visibility, "workflows:runs", &body)?;
            let workflow_id = field(&input, "workflowId");
            visibility.visible_detail(&workflow_id).await?;
            let page = visibility.call("workflows:runs", Value::Object(body.clone())).await?;
            return json(member_page(&visibility.visible_page(page).await?)?);
        }
        "/v1/workflows/run" => {
            let run_id = id("runId")?;
            let scope = workflows.workflow_of(Some(&run_id), None).await.map_err(WorkflowFailure::into_http)?;
            let Some(workflow_id) = scope.as_ref().and_then(|scope| scope["workflowId"].as_str()).filter(|id| !id.is_empty())
            else {
                return Err(HttpError::new(404, text("error.workflow.runMissing")));
            };
            visibility.visible_detail(workflow_id).await?;
            let run = visibility.call("workflows:run", json!(run_id)).await?;
            if !visibility.run_visible(&run).await? {
                return Err(HttpError::new(404, text("error.workflow.runMissing")));
            }
            return json(fitted_run(&run)?);
        }
        "/v1/workflows/rotate-webhook-secret" => {
            require_admin(request)?;
            let input = parse(&visibility, "workflows:rotate-webhook-secret", &body)?;
            let workflow_id = field(&input, "workflowId");
            visibility.usable_detail(&workflow_id, "manage").await?;
            return json(visibility.call("workflows:rotate-webhook-secret", Value::Object(body.clone())).await?);
        }
        _ => {}
    }
    match path {
        "/v1/workflows/media/keep-picture" => {
            let draft_id = id("draftId")?;
            let file_id = visibility.call("workflows:keep-picture", json!(draft_id)).await?;
            json(json!({ "fileId": file_id }))
        }
        "/v1/workflows/media/providers" | "/v1/workflows/media/higgsfield/providers" => {
            let key = if path.contains("higgsfield") { "higgsfield" } else { "sunra" };
            let providers = visibility.call("workflows:media-providers", Value::Null).await?;
            json(json!({ key: providers[key] }))
        }
        "/v1/workflows/media/credits" | "/v1/workflows/media/higgsfield/credits" => {
            let key = if path.contains("higgsfield") { "higgsfield" } else { "sunra" };
            let credits = visibility.call("workflows:media-credits", json!({ "only": key })).await?;
            json(json!({ key: credits[key] }))
        }
        "/v1/workflows/media/service-accounts" => {
            let providers = visibility.call("workflows:media-providers", Value::Null).await?;
            json(json!({ "accounts": providers.get("accounts").filter(|value| !value.is_null()).cloned().unwrap_or(json!([])) }))
        }
        "/v1/workflows/media/service-credits" => {
            let credits = visibility.call("workflows:media-credits", Value::Null).await?;
            json(json!({ "accounts": credits.get("accounts").filter(|value| !value.is_null()).cloned().unwrap_or(json!([])) }))
        }
        "/v1/workflows/pause" => {
            let input = parse(&visibility, "workflows:setPaused", &body)?;
            let workflow_id = field(&input, "workflowId");
            visibility.usable_detail(&workflow_id, "manage").await?;
            json(visibility.call("workflows:setPaused", Value::Object(body.clone())).await?)
        }
        "/v1/workflows/export" => {
            let detail = visibility.usable_detail(&id("workflowId")?, "manage").await?;
            match workflows.export_source(&detail).await {
                Some(source) => json(fitted(source.map_err(WorkflowFailure::into_http)?)?),
                None => Ok(None),
            }
        }
        "/v1/workflows/step-settings" => {
            let step_id = id("stepId")?;
            let gone = || HttpError::new(404, text("error.workflow.stepMissing"));
            let scope = workflows.workflow_of(None, Some(&step_id)).await.map_err(WorkflowFailure::into_http)?.ok_or_else(gone)?;
            visibility.visible_detail(scope["workflowId"].as_str().unwrap_or_default()).await?;
            if !visibility.agents_visible(&agent_ids(&scope)) {
                return Err(gone());
            }
            json(fitted(visibility.call("workflows:step-settings", json!(step_id)).await?)?)
        }
        "/v1/workflows/media/catalog" => json(catalog_v1(&visibility.call("workflows:media-catalog", Value::Null).await?)),
        "/v1/workflows/media/v2/catalog" => {
            json(service_catalog(&visibility.call("workflows:media-catalog", Value::Null).await?))
        }
        "/v1/workflows/media/price" | "/v1/workflows/media/v2/price" => {
            parse(&visibility, "workflows:media-price", &body)?;
            json(visibility.call("workflows:media-price", Value::Object(body.clone())).await?)
        }
        _ if !workflows.has_github() => Ok(None),
        "/v1/workflows/github/catalog" => {
            require_admin(request)?;
            json(fitted(visibility.call("workflows:github-catalog", Value::Null).await?)?)
        }
        "/v1/workflows/github/options" => {
            require_admin(request)?;
            parse(&visibility, "workflows:github-options", &body)?;
            json(fitted(visibility.call("workflows:github-options", Value::Object(body.clone())).await?)?)
        }
        "/v1/workflows/github/history" => {
            let workflow_id = id("workflowId")?;
            visibility.visible_detail(&workflow_id).await?;
            json(fitted(visibility.call("workflows:github-history", json!(workflow_id)).await?)?)
        }
        "/v1/workflows/github/run-last-event" => {
            let input = parse(&visibility, "workflows:github-run-last-event", &body)?;
            let workflow_id = field(&input, "workflowId");
            visibility.usable_detail(&workflow_id, "chat").await?;
            json(fitted_run(&visibility.call("workflows:github-run-last-event", Value::Object(body.clone())).await?)?)
        }
        _ => Ok(None),
    }
}

fn agent_ids(scope: &Value) -> Vec<String> {
    scope["agentIds"].as_array().into_iter().flatten().filter_map(Value::as_str).map(str::to_string).collect()
}

/// `WORKFLOW_FOLDERS_ROUTES`.
const FOLDER_ROUTES: &[&str] = &["/v1/workflow-folders", "/v1/workflow-folders/actions"];

/// `shownFolders(snapshot, shown)`.
fn shown_folders(snapshot: Value, shown: &std::collections::HashSet<String>) -> Value {
    let placed = snapshot["placement"].as_object().cloned().unwrap_or_default();
    let filled: std::collections::HashSet<String> =
        placed.values().filter_map(Value::as_str).map(str::to_string).collect();
    let placement: Map<String, Value> = placed.into_iter().filter(|(workflow, _)| shown.contains(workflow)).collect();
    let kept: std::collections::HashSet<String> =
        placement.values().filter_map(Value::as_str).map(str::to_string).collect();
    let folders: Vec<Value> = snapshot["folders"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|folder| {
            let id = folder["id"].as_str().unwrap_or_default();
            !filled.contains(id) || kept.contains(id)
        })
        .cloned()
        .collect();
    let mut result = snapshot.as_object().cloned().unwrap_or_default();
    result.insert("folders".into(), Value::Array(folders));
    result.insert("placement".into(), Value::Object(placement));
    Value::Object(result)
}

/// `WorkflowFolderChangeRefused` gives 404 for `unknown-folder` and `unknown-workflow`, else 400.
fn folder_failure(failure: WorkflowFailure) -> HttpError {
    match &failure {
        WorkflowFailure::Failed { message, reference }
            if reference.as_deref() == Some("error/WorkflowFolderChangeRefused") =>
        {
            let gone = *message == text("error.backend.libraryFolderGone") || *message == text("error.workflow.missing");
            HttpError::new(if gone { 404 } else { 400 }, message.clone())
        }
        _ => failure.into_http(),
    }
}

/// `routeWorkflowFolders(context, workflows, workflowFolders, agents, hiddenAgentIds)`.
pub async fn route_workflow_folders(
    request: &RouteRequest<'_>,
    workflows: Option<&Arc<dyn TeamWorkflows>>,
    view: &AgentView,
) -> Result<Option<RouteAnswer>, HttpError> {
    if request.method != "POST" || !FOLDER_ROUTES.contains(&request.path) {
        return Ok(None);
    }
    let Some(workflows) = workflows.filter(|_| request.has(WORKFLOWS)) else { return Err(too_old()) };
    if !request.has(FOLDERS) {
        return Err(HttpError::new(400, text("error.team.workflowFoldersUnsupported")));
    }
    let body = request.body()?;
    let visibility = Visibility { workflows: workflows.as_ref(), view, protocol: request.protocol };
    let mut graphs = HashMap::new();
    let mut shown = std::collections::HashSet::new();
    for (item, visible) in visibility.listed().await? {
        let id = item["summary"]["id"].as_str().unwrap_or_default().to_string();
        if visible {
            shown.insert(id.clone());
        }
        graphs.insert(id, item["graph"].clone());
    }
    let read = || async { visibility.workflows.call("workflows:folders", Value::Null).await.map_err(WorkflowFailure::into_http) };
    if request.path == FOLDER_ROUTES[0] {
        return Ok(Some(RouteAnswer::Json(200, shown_folders(read().await?, &shown))));
    }
    let action = Value::Object(body);
    workflows.parse("workflows:folder-action", &action).map_err(WorkflowFailure::into_http)?;
    let current = read().await?;
    // `workflowFolderActionWorkflowIds(action)` and `folderWorkflowIds(current, action)`.
    let kind = action["type"].as_str().unwrap_or_default();
    let mut touched: Vec<String> = match kind {
        "place" | "create" => action["workflowIds"].as_array().into_iter().flatten().filter_map(Value::as_str).map(str::to_string).collect(),
        _ => Vec::new(),
    };
    if kind == "rename" || kind == "delete" {
        let folder = action["folderId"].as_str().unwrap_or_default();
        for (workflow, placed) in current["placement"].as_object().into_iter().flatten() {
            if placed.as_str() == Some(folder) {
                touched.push(workflow.clone());
            }
        }
    }
    let mut seen = std::collections::HashSet::new();
    for workflow in touched.into_iter().filter(|id| seen.insert(id.clone())) {
        let graph = graphs.get(&workflow).filter(|_| shown.contains(&workflow)).ok_or_else(missing)?;
        visibility.require_usable(graph, "manage")?;
    }
    let changed = workflows.call("workflows:folder-action", action).await.map_err(folder_failure)?;
    Ok(Some(RouteAnswer::Json(200, shown_folders(changed, &shown))))
}
