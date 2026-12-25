//! The other-server branch of the `workflows` channels (`remote`, `remoteGitHub`, `remoteFolders`,
//! `serviceProviders`, `serviceCredits` and `serviceCatalog` of src/main/ipc/workflow-handlers.ts) and the answer
//! decoders of packages/team-client/src/workflow-decoding.ts.
//!
//! The server must have the capability of the channel (else `error.workflow.serverTooOld`), then the input is POSTed
//! to the route of the channel and the answer must pass the decoder (else `error.remote.unsafeData`, from
//! [`RemoteServers::request_decoded`]). `workflows:export-file` gets its source here ([`export_source`]); the save is
//! file_export.rs.
use super::contract::{
    self, BRANCHES, NODE_KINDS, PORT_TYPES, RUN_SOURCES, RUN_STATUSES, STEP_STATUSES, TRIGGER_TYPES, VERSION_KINDS,
    integer_in_range, is_fields, is_identifier, is_revision, is_workflow_graph, number, one_of,
};
use crate::fail::{Failure, Outcome};
use crate::js;
use super::text::text;
use codebot_app_services::{Decoder, RemoteRequestInit, RemoteServers};
use serde_json::{Map, Value, json};

/// `WORKFLOWS_CAPABILITY`.
pub const WORKFLOWS_CAPABILITY: &str = "workflows-v1";
/// `WORKFLOWS_PAUSE_CAPABILITY`.
pub const WORKFLOWS_PAUSE_CAPABILITY: &str = "workflows-pause-v1";
/// `WORKFLOWS_STEP_SETTINGS_CAPABILITY`.
pub const WORKFLOWS_STEP_SETTINGS_CAPABILITY: &str = "workflows-step-settings-v1";
/// `WORKFLOWS_GITHUB_CAPABILITY`.
pub const WORKFLOWS_GITHUB_CAPABILITY: &str = "workflows-github-v1";
/// `WORKFLOWS_MEDIA_CAPABILITY`.
pub const WORKFLOWS_MEDIA_CAPABILITY: &str = "workflows-media-v1";
/// `WORKFLOWS_MEDIA_SERVICE_ACCOUNT_CAPABILITY`.
pub const WORKFLOWS_MEDIA_SERVICE_ACCOUNT_CAPABILITY: &str = "workflows-media-service-account-v1";
/// `WORKFLOWS_SUNRA_CAPABILITY`.
pub const WORKFLOWS_SUNRA_CAPABILITY: &str = "workflows-sunra-v1";
/// `WORKFLOWS_HIGGSFIELD_CAPABILITY`.
pub const WORKFLOWS_HIGGSFIELD_CAPABILITY: &str = "workflows-higgsfield-v1";
/// `WORKFLOWS_MEDIA_CATALOG_CAPABILITY`.
pub const WORKFLOWS_MEDIA_CATALOG_CAPABILITY: &str = "workflows-media-catalog-v1";
/// `WORKFLOWS_MEDIA_CATALOG_V2_CAPABILITY`.
pub const WORKFLOWS_MEDIA_CATALOG_V2_CAPABILITY: &str = "workflows-media-catalog-v2";
/// `WORKFLOWS_PORTABLE_CAPABILITY`.
pub const WORKFLOWS_PORTABLE_CAPABILITY: &str = "workflows-portable-v1";
/// `WORKFLOW_FOLDERS_CAPABILITY`.
pub const WORKFLOW_FOLDERS_CAPABILITY: &str = "workflow-folders-v1";

/// The channels with an other-server branch (every `workflows` channel; `export-file` goes through
/// `Workflows::export_remote_file`, not [`call`]).
pub const REMOTE: &[&str] = &[
    "workflows:list",
    "workflows:get",
    "workflows:create",
    "workflows:rename",
    "workflows:setPaused",
    "workflows:export-file",
    "workflows:delete",
    "workflows:save-graph",
    "workflows:versions",
    "workflows:version-graph",
    "workflows:restore-version",
    "workflows:start-run",
    "workflows:run-step",
    "workflows:stop-step",
    "workflows:stop-run",
    "workflows:retry-step",
    "workflows:decide",
    "workflows:runs",
    "workflows:run",
    "workflows:step-settings",
    "workflows:rotate-webhook-secret",
    "workflows:github-catalog",
    "workflows:github-options",
    "workflows:github-history",
    "workflows:github-run-last-event",
    "workflows:keep-picture",
    "workflows:media-providers",
    "workflows:media-credits",
    "workflows:media-catalog",
    "workflows:media-price",
    "workflows:folders",
    "workflows:folder-action",
];

const WORKFLOW_GITHUB_EVENTS: &[&str] = &codebot_workflows::github::GITHUB_EVENTS;
const GITHUB_OUTCOMES: &[&str] = &["started", "waiting", "skipped"];
const GITHUB_SKIP_REASONS: &[&str] = &["filter", "self", "chain", "offline", "refused"];
const CATALOG_PROVIDERS: &[&str] = &["sunra", "higgsfield"];
const CATALOG_SOURCES: &[&str] = &["sunra", "higgsfield", "codebot"];
const MEDIA_KINDS: &[&str] = &["image", "video"];
const MEDIA_ASPECTS: &[&str] = &["1:1", "4:3", "16:9", "9:16", "4:5", "5:4", "21:9", "3:4"];
const MEDIA_INPUTS: &[&str] = &["frames", "references", "videos", "audios"];
/// `WORKFLOW_FORMAT`.
const WORKFLOW_FORMAT: f64 = 3.0;
/// `WORKFLOW_MEDIA_CATALOG_MAX`.
const CATALOG_MAX: usize = 1_000;
/// `WORKFLOW_MEDIA_SERVICE_ACCOUNT_MAX`.
const ACCOUNT_MAX: usize = 32;
/// `WORKFLOW_MEDIA_PRICE_MAX`.
const PRICE_MAX: f64 = 1_000_000_000.0;
/// `Number.MAX_SAFE_INTEGER`.
const MAX_SAFE: f64 = 9_007_199_254_740_991.0;

/// The `exportFile` source of another server: `workflows-portable-v1`, then `workflows-v1`, then
/// `/v1/workflows/export` with `decodeRemoteWorkflowFileExport`.
pub async fn export_source(servers: &dyn RemoteServers, server_id: &str, workflow_id: &str) -> Outcome<Value> {
    for capability in [WORKFLOWS_PORTABLE_CAPABILITY, WORKFLOWS_CAPABILITY] {
        if !servers.supports_capability(server_id, capability).await {
            return Err(Failure::text(text("error.workflow.serverTooOld")));
        }
    }
    let body = json!({ "workflowId": workflow_id });
    servers
        .request_decoded(server_id, "/v1/workflows/export", RemoteRequestInit::post(body), decode_file_export)
        .await
        .map_err(Failure::from)
}

fn decode_file_export(value: &Value) -> Result<Value, String> {
    if super::file_export::is_host_export(value) {
        Ok(value.clone())
    } else {
        invalid("remote workflow file")
    }
}

/// Runs a checked request on another server. `input` is the parsed payload (an id is `Value::String`).
pub async fn call(servers: &dyn RemoteServers, server_id: &str, channel: &str, input: Value) -> Outcome<Value> {
    let id = |name: &str| json!({ name: input.clone() });
    let has = |capability: &'static str| servers.supports_capability(server_id, capability);
    let post = |path: &'static str, decoder: Decoder, body: Value| async move {
        servers
            .request_decoded(server_id, path, RemoteRequestInit::post(body), decoder)
            .await
            .map_err(Failure::from)
    };
    let need = |found: bool| if found { Ok(()) } else { Err(Failure::text(text("error.workflow.serverTooOld"))) };
    // `remote(...)`: every channel needs `workflows-v1`; GitHub, folders, media and the step settings need theirs too.
    let extra = match channel {
        "workflows:github-catalog"
        | "workflows:github-options"
        | "workflows:github-history"
        | "workflows:github-run-last-event" => Some(WORKFLOWS_GITHUB_CAPABILITY),
        "workflows:folders" | "workflows:folder-action" => Some(WORKFLOW_FOLDERS_CAPABILITY),
        "workflows:setPaused" => Some(WORKFLOWS_PAUSE_CAPABILITY),
        "workflows:step-settings" => Some(WORKFLOWS_STEP_SETTINGS_CAPABILITY),
        "workflows:keep-picture" => Some(WORKFLOWS_MEDIA_CAPABILITY),
        _ => None,
    };
    let services = matches!(channel, "workflows:media-providers" | "workflows:media-credits" | "workflows:media-catalog");
    if let Some(extra) = extra {
        if extra == WORKFLOW_FOLDERS_CAPABILITY && !has(extra).await {
            // `remoteFolders`.
            return Err(Failure::text(text("error.team.workflowFoldersUnsupported")));
        }
        need(has(extra).await)?;
    }
    if channel == "workflows:media-price" {
        return if has(WORKFLOWS_MEDIA_CATALOG_V2_CAPABILITY).await {
            need(has(WORKFLOWS_CAPABILITY).await)?;
            post("/v1/workflows/media/v2/price", decode_price, input).await
        } else if has(WORKFLOWS_MEDIA_CATALOG_CAPABILITY).await {
            need(has(WORKFLOWS_CAPABILITY).await)?;
            post("/v1/workflows/media/price", decode_price, input).await
        } else {
            Ok(json!({ "credits": null }))
        };
    }
    if !services {
        need(has(WORKFLOWS_CAPABILITY).await)?;
    }
    match channel {
        "workflows:list" => post("/v1/workflows/list", decode_list, json!({})).await,
        "workflows:get" => post("/v1/workflows/get", decode_detail, id("workflowId")).await,
        "workflows:create" => {
            let mut body = input.as_object().cloned().unwrap_or_default();
            let paused = body.remove("paused");
            if paused == Some(Value::Bool(true)) && has(WORKFLOWS_PAUSE_CAPABILITY).await {
                body.insert("paused".into(), Value::Bool(true));
            }
            post("/v1/workflows/create", decode_detail, Value::Object(body)).await
        }
        "workflows:rename" => post("/v1/workflows/rename", decode_summary, input).await,
        "workflows:setPaused" => post("/v1/workflows/pause", decode_summary, input).await,
        "workflows:delete" => post("/v1/workflows/delete", accept_empty, id("workflowId")).await.map(|_| Value::Null),
        "workflows:save-graph" => post("/v1/workflows/save-graph", decode_save_result, input).await,
        "workflows:versions" => post("/v1/workflows/versions", decode_versions, id("workflowId")).await,
        "workflows:version-graph" => post("/v1/workflows/version-graph", decode_version_graph, input).await,
        "workflows:restore-version" => post("/v1/workflows/restore-version", decode_detail, input).await,
        "workflows:start-run" => post("/v1/workflows/start-run", decode_run_detail, input).await,
        "workflows:run-step" => post("/v1/workflows/run-step", decode_step, input).await,
        "workflows:stop-step" => post("/v1/workflows/stop-step", accept_empty, id("stepId")).await.map(|_| Value::Null),
        "workflows:stop-run" => post("/v1/workflows/stop-run", accept_empty, id("runId")).await.map(|_| Value::Null),
        "workflows:retry-step" => post("/v1/workflows/retry-step", decode_step, input).await,
        "workflows:decide" => post("/v1/workflows/decide", accept_empty, input).await.map(|_| Value::Null),
        "workflows:runs" => post("/v1/workflows/runs", decode_run_page, input).await,
        "workflows:run" => post("/v1/workflows/run", decode_run_detail, id("runId")).await,
        "workflows:step-settings" => post("/v1/workflows/step-settings", decode_step_settings, id("stepId")).await,
        "workflows:rotate-webhook-secret" => post("/v1/workflows/rotate-webhook-secret", decode_secret, input).await,
        "workflows:github-catalog" => post("/v1/workflows/github/catalog", decode_github_catalog, json!({})).await,
        "workflows:github-options" => post("/v1/workflows/github/options", decode_github_options, input).await,
        "workflows:github-history" => {
            post("/v1/workflows/github/history", decode_github_history, id("workflowId")).await
        }
        "workflows:github-run-last-event" => {
            post("/v1/workflows/github/run-last-event", decode_run_detail, input).await
        }
        "workflows:keep-picture" => post("/v1/workflows/media/keep-picture", decode_picture, id("draftId")).await,
        "workflows:folders" => post("/v1/workflow-folders", decode_folders, json!({})).await,
        "workflows:folder-action" => post("/v1/workflow-folders/actions", decode_folders, input).await,
        "workflows:media-providers" => {
            if has(WORKFLOWS_MEDIA_SERVICE_ACCOUNT_CAPABILITY).await {
                need(has(WORKFLOWS_CAPABILITY).await)?;
                let accounts = post("/v1/workflows/media/service-accounts", decode_service_accounts, json!({})).await?;
                return Ok(providers_of(accounts));
            }
            let sunra = if has(WORKFLOWS_SUNRA_CAPABILITY).await {
                need(has(WORKFLOWS_CAPABILITY).await)?;
                post("/v1/workflows/media/providers", decode_sunra_providers, json!({})).await?
            } else {
                json!({ "sunra": false })
            };
            let higgsfield = if has(WORKFLOWS_HIGGSFIELD_CAPABILITY).await {
                need(has(WORKFLOWS_CAPABILITY).await)?;
                post("/v1/workflows/media/higgsfield/providers", decode_higgsfield_providers, json!({})).await?
            } else {
                json!({ "higgsfield": false })
            };
            Ok(json!({ "sunra": sunra["sunra"], "higgsfield": higgsfield["higgsfield"], "accounts": null }))
        }
        "workflows:media-credits" => {
            if has(WORKFLOWS_MEDIA_SERVICE_ACCOUNT_CAPABILITY).await {
                need(has(WORKFLOWS_CAPABILITY).await)?;
                let accounts = post("/v1/workflows/media/service-credits", decode_service_credits, json!({})).await?;
                return Ok(credits_of(accounts));
            }
            let sunra = if has(WORKFLOWS_SUNRA_CAPABILITY).await {
                need(has(WORKFLOWS_CAPABILITY).await)?;
                post("/v1/workflows/media/credits", decode_sunra_credits, json!({})).await?
            } else {
                json!({ "sunra": null })
            };
            let higgsfield = if has(WORKFLOWS_HIGGSFIELD_CAPABILITY).await {
                need(has(WORKFLOWS_CAPABILITY).await)?;
                post("/v1/workflows/media/higgsfield/credits", decode_higgsfield_credits, json!({})).await?
            } else {
                json!({ "higgsfield": null })
            };
            Ok(json!({ "sunra": sunra["sunra"], "higgsfield": higgsfield["higgsfield"], "accounts": null }))
        }
        "workflows:media-catalog" => {
            let path = if has(WORKFLOWS_MEDIA_CATALOG_V2_CAPABILITY).await {
                "/v1/workflows/media/v2/catalog"
            } else if has(WORKFLOWS_MEDIA_CATALOG_CAPABILITY).await {
                "/v1/workflows/media/catalog"
            } else {
                return Ok(json!({ "models": [] }));
            };
            need(has(WORKFLOWS_CAPABILITY).await)?;
            let mut catalog = post(path, decode_media_catalog, json!({})).await?;
            if let Some(models) = catalog["models"].as_array_mut() {
                models.truncate(CATALOG_MAX);
            }
            Ok(catalog)
        }
        other => Err(Failure::text(format!("Unknown workflow channel {other}."))),
    }
}

// ------------------------------------------------------------------------------------------------ helpers

fn invalid(label: &str) -> Result<Value, String> {
    Err(format!("Invalid {label}."))
}

fn guarded(value: &Value, guard: fn(&Value) -> bool, label: &str) -> Result<Value, String> {
    if guard(value) { Ok(value.clone()) } else { invalid(label) }
}

/// `acceptEmpty`.
fn accept_empty(_: &Value) -> Result<Value, String> {
    Ok(Value::Null)
}

/// `isString(value) && !isOneOf(choices, value)`.
fn is_unknown_name(choices: &[&str], value: &Value) -> bool {
    value.as_str().is_some_and(|name| !choices.contains(&name))
}

/// `withKnown(record, key, choices, fallback)`.
fn with_known(record: &mut Map<String, Value>, key: &str, choices: &[&str], fallback: &str) {
    if record.get(key).is_some_and(|value| is_unknown_name(choices, value)) {
        record.insert(key.to_owned(), json!(fallback));
    }
}

/// `onRecord(map)`.
fn on_record(value: &Value, map: impl FnOnce(&mut Map<String, Value>)) -> Value {
    match value {
        Value::Object(record) => {
            let mut record = record.clone();
            map(&mut record);
            Value::Object(record)
        }
        other => other.clone(),
    }
}

/// `mapList(record, key, map)`.
fn map_list(record: &mut Map<String, Value>, key: &str, map: fn(&Value) -> Value) {
    if let Some(Value::Array(items)) = record.get_mut(key) {
        for item in items.iter_mut() {
            *item = map(item);
        }
    }
}

fn is_nullable_string(value: &Value) -> bool {
    value.is_null() || value.is_string()
}

fn bounded(value: &Value, max: usize) -> bool {
    js::bounded(value, max)
}

fn is_credit_count(value: &Value) -> bool {
    integer_in_range(value, 0.0, MAX_SAFE)
}

fn list_of(value: &Value, max: usize, item: impl Fn(&Value) -> bool) -> bool {
    value.as_array().is_some_and(|items| items.len() <= max && items.iter().all(item))
}

// ----------------------------------------------------------------------------------------------- the maps

fn run_status(record: &mut Map<String, Value>) {
    with_known(record, "status", RUN_STATUSES, "stopped");
}

fn map_summary(value: &Value) -> Value {
    on_record(value, |record| {
        if let Some(Value::Object(last)) = record.get_mut("lastRun") {
            run_status(last);
        }
    })
}

fn map_run(value: &Value) -> Value {
    on_record(value, |record| {
        with_known(record, "source", RUN_SOURCES, "manual");
        run_status(record);
    })
}

fn map_step(value: &Value) -> Value {
    on_record(value, |record| with_known(record, "status", STEP_STATUSES, "stopped"))
}

fn map_run_detail(value: &Value) -> Value {
    on_record(value, |record| {
        let run = map_run(record.get("run").unwrap_or(&Value::Null));
        record.insert("run".into(), run);
        map_list(record, "steps", map_step);
    })
}

fn map_version(value: &Value) -> Value {
    on_record(value, |record| with_known(record, "kind", VERSION_KINDS, "auto"))
}

fn map_trigger(value: &Value) -> Value {
    on_record(value, |record| with_known(record, "type", TRIGGER_TYPES, "manual"))
}

fn has_only(value: &Value, keys: &[&str]) -> bool {
    value.as_object().is_none_or(|record| record.keys().all(|key| keys.contains(&key.as_str())))
}

fn list_has_only(value: &Value, keys: &[&str], each: impl Fn(&Value) -> bool) -> bool {
    value.as_array().is_none_or(|items| items.iter().all(|item| has_only(item, keys) && each(item)))
}

/// `workflowGraphHasUnknownKey`.
fn graph_has_unknown_key(graph: &Value) -> bool {
    if !graph.is_object() {
        return false;
    }
    !(has_only(graph, &["nodes", "edges", "strokes"])
        && list_has_only(&graph["nodes"], &["id", "kind", "at", "size", "locked", "fields", "schedule"], |node| {
            !node.is_object() || has_only(&node["size"], &["width", "height", "font"])
        })
        && list_has_only(&graph["edges"], &["id", "from", "to", "type", "branch"], |_| true)
        && list_has_only(&graph["strokes"], &["id", "brush", "color", "width", "points"], |_| true))
}

/// `workflowGraphPlaceholders(graph)`: the nodes of a newer app as locked notes, and their edges dropped.
pub fn graph_placeholders(graph: &Map<String, Value>, nodes: &[Value], edges: &[Value]) -> (Vec<Value>, Vec<Value>, usize, bool) {
    let mut placeholders: Vec<Value> = Vec::new();
    let mapped: Vec<Value> = nodes
        .iter()
        .map(|node| match node.as_object() {
            Some(record) if !record.get("kind").is_some_and(|kind| one_of(NODE_KINDS, kind)) => {
                placeholders.push(record.get("id").cloned().unwrap_or(Value::Null));
                let mut rest = record.clone();
                rest.remove("schedule");
                rest.insert("kind".into(), json!("note"));
                rest.insert("locked".into(), json!(true));
                Value::Object(rest)
            }
            _ => node.clone(),
        })
        .collect();
    let kept: Vec<Value> = edges
        .iter()
        .filter(|edge| {
            !edge.is_object()
                || (one_of(PORT_TYPES, &edge["type"])
                    && edge.get("branch").is_none_or(|branch| one_of(BRANCHES, branch))
                    && !placeholders.contains(edge.get("from").unwrap_or(&Value::Null))
                    && !placeholders.contains(edge.get("to").unwrap_or(&Value::Null)))
        })
        .cloned()
        .collect();
    let newer_settings = kept.len() < edges.len()
        || graph_has_unknown_key(&Value::Object(graph.clone()))
        || nodes.iter().any(codebot_workflows::nodes::node_has_unknown_value);
    (mapped, kept, placeholders.len(), newer_settings)
}

/// `workflowFormatIsNewer`.
pub fn format_is_newer(format: Option<&Value>) -> bool {
    format.is_some_and(|format| integer_in_range(format, 1.0, MAX_SAFE) && number(format).is_some_and(|n| n > WORKFLOW_FORMAT))
}

fn map_detail(value: &Value) -> Value {
    on_record(value, |record| {
        let summary = map_summary(record.get("summary").unwrap_or(&Value::Null));
        record.insert("summary".into(), summary);
        map_list(record, "triggers", map_trigger);
        let Some(Value::Object(graph)) = record.get("graph").cloned() else { return };
        let (Some(nodes), Some(edges)) = (graph.get("nodes").and_then(Value::as_array), graph.get("edges").and_then(Value::as_array))
        else {
            return;
        };
        let (nodes, edges, placeholders, newer_settings) = graph_placeholders(&graph, nodes, edges);
        let newer = format_is_newer(record.get("format")) || newer_settings || placeholders > 0;
        let mut graph = graph.clone();
        graph.insert("nodes".into(), Value::Array(nodes));
        graph.insert("edges".into(), Value::Array(edges));
        record.insert("graph".into(), Value::Object(graph));
        if newer {
            record.insert("needsNewerApp".into(), json!(true));
        }
    })
}

// ---------------------------------------------------------------------------------------------- the guards

fn is_title(value: &Value) -> bool {
    bounded(value, contract::limits::TITLE) && value.as_str().is_some_and(|title| !js::trim(title).is_empty())
}

/// `isWorkflowSummary`.
fn is_summary(value: &Value) -> bool {
    value.is_object()
        && is_identifier(&value["id"])
        && is_title(&value["title"])
        && is_revision(&value["steps"])
        && value["updatedAt"].is_string()
        && (value["lastRun"].is_null()
            || (value["lastRun"].is_object()
                && one_of(RUN_STATUSES, &value["lastRun"]["status"])
                && value["lastRun"]["at"].is_string()))
        && value.get("paused").is_none_or(|paused| paused == &Value::Bool(true))
}

fn is_format(value: Option<&Value>) -> bool {
    value.is_none_or(|format| integer_in_range(format, 1.0, MAX_SAFE))
}

fn is_trigger_state(value: &Value) -> bool {
    value.is_object()
        && is_identifier(&value["nodeId"])
        && one_of(TRIGGER_TYPES, &value["type"])
        && is_nullable_string(&value["nextDueAt"])
        && is_nullable_string(&value["webhookUrl"])
}

/// `isWorkflowDetail`.
fn is_detail(value: &Value) -> bool {
    value.is_object()
        && is_summary(&value["summary"])
        && is_workflow_graph(&value["graph"])
        && is_revision(&value["revision"])
        && value["triggers"].as_array().is_some_and(|triggers| triggers.iter().all(is_trigger_state))
        && value.get("needsNewerApp").is_none_or(|newer| newer == &Value::Bool(true))
        && is_format(value.get("format"))
        && is_format(value.get("hostFormat"))
}

/// `isWorkflowRun`.
fn is_run(value: &Value) -> bool {
    value.is_object()
        && is_identifier(&value["id"])
        && is_identifier(&value["workflowId"])
        && integer_in_range(&value["number"], 1.0, MAX_SAFE)
        && (value["triggerNodeId"].is_null() || is_identifier(&value["triggerNodeId"]))
        && one_of(RUN_SOURCES, &value["source"])
        && one_of(RUN_STATUSES, &value["status"])
        && is_nullable_string(&value["error"])
        && value["startedAt"].is_string()
        && is_nullable_string(&value["endedAt"])
}

/// `isWorkflowStep`.
fn is_step(value: &Value) -> bool {
    value.is_object()
        && is_identifier(&value["id"])
        && is_identifier(&value["workflowId"])
        && (value["runId"].is_null() || is_identifier(&value["runId"]))
        && is_identifier(&value["nodeId"])
        && integer_in_range(&value["attempt"], 1.0, MAX_SAFE)
        && (value["agentId"].is_null() || is_identifier(&value["agentId"]))
        && one_of(STEP_STATUSES, &value["status"])
        && is_nullable_string(&value["output"])
        && (value["branch"].is_null() || one_of(BRANCHES, &value["branch"]))
        && is_nullable_string(&value["error"])
        && is_nullable_string(&value["startedAt"])
        && is_nullable_string(&value["endedAt"])
        && value.get("waiting").is_none_or(Value::is_boolean)
}

/// `isWorkflowRunDetail`.
fn is_run_detail(value: &Value) -> bool {
    value.is_object() && is_run(&value["run"]) && value["steps"].as_array().is_some_and(|steps| steps.iter().all(is_step))
}

/// `isWorkflowVersion`.
fn is_version(value: &Value) -> bool {
    value.is_object()
        && is_identifier(&value["id"])
        && value["at"].is_string()
        && one_of(VERSION_KINDS, &value["kind"])
        && is_revision(&value["revision"])
}

/// `isWorkflowStepSource`.
fn is_step_source(value: &Value) -> bool {
    value.is_object()
        && is_identifier(&value["from"])
        && one_of(PORT_TYPES, &value["type"])
        && (value["stepId"].is_null() || is_identifier(&value["stepId"]))
        && (value["attachmentId"].is_null() || is_identifier(&value["attachmentId"]))
}

fn is_github_item(value: &Value) -> bool {
    value.is_object()
        && codebot_workflows::github::is_repository_name(value.get("repository"))
        && integer_in_range(&value["number"], 1.0, MAX_SAFE)
        && value["pullRequest"].is_boolean()
        && bounded(&value["title"], 1_024)
}

fn is_github_delivery(value: &Value) -> bool {
    value.is_object()
        && is_identifier(&value["id"])
        && is_identifier(&value["nodeId"])
        && one_of(WORKFLOW_GITHUB_EVENTS, &value["event"])
        && (value["item"].is_null() || is_github_item(&value["item"]))
        && value["receivedAt"].is_string()
        && one_of(GITHUB_OUTCOMES, &value["outcome"])
        && (value["reason"].is_null() || one_of(GITHUB_SKIP_REASONS, &value["reason"]))
        && (value["runId"].is_null() || is_identifier(&value["runId"]))
}

/// `isWorkflowGitHubHistory`.
fn is_github_history(value: &Value) -> bool {
    value.is_object()
        && value["deliveries"].as_array().is_some_and(|items| items.iter().all(is_github_delivery))
        && value["runs"]
            .as_array()
            .is_some_and(|runs| runs.iter().all(|run| run.is_object() && is_identifier(&run["runId"]) && is_github_item(&run["item"])))
}

/// `isWorkflowGitHubCatalog`.
fn is_github_catalog(value: &Value) -> bool {
    value.is_object()
        && value["connected"].is_boolean()
        && value["repositories"].as_array().is_some_and(|repositories| {
            repositories.iter().all(|repository| {
                repository.is_object()
                    && codebot_workflows::github::is_repository_name(repository.get("fullName"))
                    && repository["private"].is_boolean()
                    && repository["canWrite"].is_boolean()
                    && repository["events"].is_boolean()
            })
        })
}

/// `isWorkflowGitHubRepositoryOptions`.
fn is_github_options(value: &Value) -> bool {
    let is_color = |color: &Value| color.as_str().is_some_and(|color| color.len() == 6 && color.bytes().all(|byte| byte.is_ascii_hexdigit()));
    value.is_object()
        && list_of(&value["labels"], 500, |label| label.is_object() && bounded(&label["name"], 100) && is_color(&label["color"]))
        && list_of(&value["people"], 500, |login| bounded(login, 39) && login.as_str().is_some_and(|login| !login.is_empty()))
}

fn is_service_account(value: &Value) -> bool {
    value.is_object()
        && one_of(CATALOG_PROVIDERS, &value["provider"])
        && is_identifier(&value["id"])
        && (value["name"].is_null() || bounded(&value["name"], 80))
}

fn is_credit_balance(value: &Value) -> bool {
    value.is_object() && is_credit_count(&value["available"]) && (value["quota"].is_null() || is_credit_count(&value["quota"]))
}

fn is_account_credits(value: &Value) -> bool {
    is_service_account(value) && (value["credits"].is_null() || is_credit_balance(&value["credits"]))
}

fn is_option_text(value: &Value) -> bool {
    bounded(value, 64) && value.as_str().is_some_and(|text| !text.is_empty())
}

fn is_media_option(value: &Value) -> bool {
    value.is_object()
        && is_identifier(&value["name"])
        && one_of(&["switch", "choice"], &value["kind"])
        && list_of(&value["values"], 16, is_option_text)
        && is_option_text(&value["default"])
}

fn is_media_mode(value: &Value) -> bool {
    value.is_object()
        && is_option_text(&value["value"])
        && list_of(&value["inputs"], MEDIA_INPUTS.len(), |input| one_of(MEDIA_INPUTS, input))
}

/// `isWorkflowMediaCatalogModel`.
fn is_catalog_model(value: &Value) -> bool {
    value.is_object()
        && is_identifier(&value["id"])
        && one_of(CATALOG_SOURCES, &value["provider"])
        && is_identifier(&value["providerModel"])
        && bounded(&value["name"], 160)
        && bounded(&value["maker"], 120)
        && list_of(&value["kinds"], 2, |kind| one_of(MEDIA_KINDS, kind))
        && list_of(&value["aspects"], MEDIA_ASPECTS.len(), |aspect| one_of(MEDIA_ASPECTS, aspect))
        && list_of(&value["durations"], 64, is_credit_count)
        && value.get("defaultDuration").is_none_or(is_credit_count)
        && value.get("frameCount").is_none_or(|count| is_credit_count(count) && number(count).is_some_and(|n| n <= 2.0))
        && list_of(&value["resolutions"], 16, |resolution| bounded(resolution, 16))
        && value["transparent"].is_boolean()
        && value.get("options").is_none_or(|options| list_of(options, 16, is_media_option))
        && value.get("inputs").is_none_or(|inputs| list_of(inputs, MEDIA_INPUTS.len(), |input| one_of(MEDIA_INPUTS, input)))
        && value.get("modes").is_none_or(|modes| list_of(modes, 16, is_media_mode))
}

// --------------------------------------------------------------------------------------------- the decoders

/// `decodeRemoteWorkflowSummary`.
fn decode_summary(value: &Value) -> Result<Value, String> {
    guarded(&map_summary(value), is_summary, "remote workflow")
}

/// `decodeRemoteWorkflowDetail`.
fn decode_detail(value: &Value) -> Result<Value, String> {
    guarded(&map_detail(value), is_detail, "remote workflow")
}

/// `decodeRemoteWorkflowVersionGraph`.
fn decode_version_graph(value: &Value) -> Result<Value, String> {
    if !value.is_object() {
        return invalid("remote workflow version");
    }
    let mapped = map_detail(&json!({ "graph": value["graph"] }));
    guarded(&mapped["graph"], is_workflow_graph, "remote workflow version")
}

/// `decodeRemoteWorkflowSaveResult`.
fn decode_save_result(value: &Value) -> Result<Value, String> {
    let mapped = on_record(value, |record| {
        if record.get("ok") == Some(&Value::Bool(false)) {
            let conflict = map_detail(record.get("conflict").unwrap_or(&Value::Null));
            record.insert("conflict".into(), conflict);
        }
    });
    let valid = mapped.is_object()
        && match mapped["ok"] {
            Value::Bool(true) => is_revision(&mapped["revision"]),
            Value::Bool(false) => is_detail(&mapped["conflict"]),
            _ => false,
        };
    if valid { Ok(mapped) } else { invalid("remote workflow save result") }
}

/// `decodeRemoteWorkflowRunDetail`.
fn decode_run_detail(value: &Value) -> Result<Value, String> {
    guarded(&map_run_detail(value), is_run_detail, "remote workflow run")
}

/// `decodeRemoteWorkflowRunPage`.
fn decode_run_page(value: &Value) -> Result<Value, String> {
    let mapped = on_record(value, |record| {
        map_list(record, "runs", map_run_detail);
        map_list(record, "soloSteps", map_step);
    });
    let valid = mapped.is_object()
        && mapped["runs"].as_array().is_some_and(|runs| runs.iter().all(is_run_detail))
        && mapped["soloSteps"].as_array().is_some_and(|steps| steps.iter().all(is_step))
        && is_nullable_string(&mapped["nextBefore"]);
    if valid { Ok(mapped) } else { invalid("remote workflow runs") }
}

/// `decodeRemoteWorkflowStep`.
fn decode_step(value: &Value) -> Result<Value, String> {
    guarded(&map_step(value), is_step, "remote workflow step")
}

/// `decodeRemoteWorkflowStepSettings`.
fn decode_step_settings(value: &Value) -> Result<Value, String> {
    let settings = &value["settings"];
    let sources = &value["sources"];
    if !value.is_object() || !(settings.is_null() || is_fields(settings)) || !(sources.is_null() || sources.is_array()) {
        return invalid("remote workflow step settings");
    }
    let sources = sources.as_array().map(|sources| {
        sources
            .iter()
            .filter(|source| is_step_source(source))
            .map(|source| {
                json!({
                    "from": source["from"], "type": source["type"],
                    "stepId": source["stepId"], "attachmentId": source["attachmentId"],
                })
            })
            .collect::<Vec<_>>()
    });
    Ok(json!({ "settings": settings, "sources": sources }))
}

/// `decodeRemoteWorkflowSecret`.
fn decode_secret(value: &Value) -> Result<Value, String> {
    let secret = &value["secret"];
    if value.is_object() && bounded(secret, contract::limits::IDENTIFIER) && secret.as_str().is_some_and(|s| !s.is_empty()) {
        Ok(value.clone())
    } else {
        invalid("remote workflow webhook secret")
    }
}

/// `decodeRemoteWorkflowPicture`: the kept file id.
fn decode_picture(value: &Value) -> Result<Value, String> {
    match value["fileId"].as_str() {
        Some(file_id) if value.is_object() && !file_id.is_empty() => Ok(json!(file_id)),
        _ => invalid("remote workflow picture"),
    }
}

/// `decodeRemoteWorkflowList`.
fn decode_list(value: &Value) -> Result<Value, String> {
    let Some(items) = value["workflows"].as_array().filter(|_| value.is_object()) else {
        return invalid("remote workflow list");
    };
    let mapped: Vec<Value> = items.iter().map(map_summary).collect();
    if mapped.iter().all(is_summary) { Ok(Value::Array(mapped)) } else { invalid("remote workflow list") }
}

/// `decodeRemoteWorkflowVersions`.
fn decode_versions(value: &Value) -> Result<Value, String> {
    let Some(items) = value["versions"].as_array().filter(|_| value.is_object()) else {
        return invalid("remote workflow versions");
    };
    let mapped: Vec<Value> = items.iter().map(map_version).collect();
    if mapped.iter().all(is_version) { Ok(Value::Array(mapped)) } else { invalid("remote workflow versions") }
}

/// `githubDelivery`: an unknown event is left out, an unknown outcome is `skipped`, an unknown reason `null`.
fn github_delivery(value: &Value) -> Option<Value> {
    let Some(record) = value.as_object() else { return Some(value.clone()) };
    if is_unknown_name(WORKFLOW_GITHUB_EVENTS, record.get("event").unwrap_or(&Value::Null)) {
        return None;
    }
    let mut record = record.clone();
    with_known(&mut record, "outcome", GITHUB_OUTCOMES, "skipped");
    if is_unknown_name(GITHUB_SKIP_REASONS, record.get("reason").unwrap_or(&Value::Null)) {
        record.insert("reason".into(), Value::Null);
    }
    Some(Value::Object(record))
}

/// `decodeRemoteWorkflowGitHubHistory`.
fn decode_github_history(value: &Value) -> Result<Value, String> {
    let mapped = on_record(value, |record| {
        if let Some(Value::Array(deliveries)) = record.get("deliveries") {
            let kept: Vec<Value> = deliveries.iter().filter_map(github_delivery).collect();
            record.insert("deliveries".into(), Value::Array(kept));
        }
    });
    guarded(&mapped, is_github_history, "remote workflow GitHub history")
}

/// `decodeRemoteWorkflowGitHubCatalog`.
fn decode_github_catalog(value: &Value) -> Result<Value, String> {
    guarded(value, is_github_catalog, "remote workflow GitHub catalog")
}

/// `decodeRemoteWorkflowGitHubOptions`.
fn decode_github_options(value: &Value) -> Result<Value, String> {
    guarded(value, is_github_options, "remote workflow GitHub options")
}

/// `decodeWorkflowFoldersSnapshotFromHost`.
fn decode_folders(value: &Value) -> Result<Value, String> {
    super::folders::decode(value).map(|snapshot| snapshot.to_value()).map_err(|failure| failure.message)
}

/// `decodeRemoteWorkflowMediaProviders`.
fn decode_sunra_providers(value: &Value) -> Result<Value, String> {
    match &value["sunra"] {
        Value::Bool(sunra) if value.is_object() => Ok(json!({ "sunra": sunra })),
        _ => invalid("remote workflow providers"),
    }
}

/// `decodeRemoteHiggsfieldProviders`.
fn decode_higgsfield_providers(value: &Value) -> Result<Value, String> {
    match &value["higgsfield"] {
        Value::Bool(higgsfield) if value.is_object() => Ok(json!({ "higgsfield": higgsfield })),
        _ => invalid("remote workflow providers"),
    }
}

/// `remoteCreditBalance`.
fn credit_balance(value: &Value) -> Result<Value, String> {
    if value.is_null() {
        return Ok(Value::Null);
    }
    if !is_credit_balance(value) {
        return invalid("remote workflow credits");
    }
    Ok(json!({ "available": value["available"], "quota": value["quota"] }))
}

/// `decodeRemoteWorkflowMediaCredits`.
fn decode_sunra_credits(value: &Value) -> Result<Value, String> {
    if !value.is_object() {
        return invalid("remote workflow credits");
    }
    Ok(json!({ "sunra": credit_balance(&value["sunra"])? }))
}

/// `decodeRemoteHiggsfieldCredits`.
fn decode_higgsfield_credits(value: &Value) -> Result<Value, String> {
    if !value.is_object() {
        return invalid("remote workflow credits");
    }
    Ok(json!({ "higgsfield": credit_balance(&value["higgsfield"])? }))
}

/// `remoteAccountList`.
fn account_list(value: &Value, item: fn(&Value) -> bool) -> Result<Vec<Value>, String> {
    match value["accounts"].as_array() {
        Some(accounts) if value.is_object() && accounts.len() <= ACCOUNT_MAX => {
            Ok(accounts.iter().filter(|account| item(account)).cloned().collect())
        }
        _ => Err("Invalid remote workflow accounts.".to_owned()),
    }
}

/// `decodeRemoteMediaServiceAccounts`.
fn decode_service_accounts(value: &Value) -> Result<Value, String> {
    let accounts = account_list(value, is_service_account)?;
    Ok(Value::Array(
        accounts
            .iter()
            .map(|account| json!({ "provider": account["provider"], "id": account["id"], "name": account["name"] }))
            .collect(),
    ))
}

/// `decodeRemoteMediaServiceCredits`.
fn decode_service_credits(value: &Value) -> Result<Value, String> {
    let accounts = account_list(value, is_account_credits)?;
    Ok(Value::Array(
        accounts
            .iter()
            .map(|account| {
                let credits = &account["credits"];
                let credits = if credits.is_null() {
                    Value::Null
                } else {
                    json!({ "available": credits["available"], "quota": credits["quota"] })
                };
                json!({ "provider": account["provider"], "id": account["id"], "name": account["name"], "credits": credits })
            })
            .collect(),
    ))
}

/// `workflowMediaProvidersOf(accounts)`.
fn providers_of(accounts: Value) -> Value {
    let list = accounts.as_array().cloned().unwrap_or_default();
    let any = |provider: &str| list.iter().any(|account| account["provider"] == provider);
    json!({ "sunra": any("sunra"), "higgsfield": any("higgsfield"), "accounts": accounts })
}

/// `workflowMediaCreditsOf(accounts)`.
fn credits_of(accounts: Value) -> Value {
    let list = accounts.as_array().cloned().unwrap_or_default();
    let first = |provider: &str| {
        list.iter().find(|account| account["provider"] == provider).map_or(Value::Null, |account| account["credits"].clone())
    };
    json!({ "sunra": first("sunra"), "higgsfield": first("higgsfield"), "accounts": accounts })
}

/// `decodeRemoteWorkflowMediaCatalog`: the known fields of each valid model.
fn decode_media_catalog(value: &Value) -> Result<Value, String> {
    let Some(models) = value["models"].as_array().filter(|models| value.is_object() && models.len() <= CATALOG_MAX) else {
        return invalid("remote workflow catalog");
    };
    let models: Vec<Value> = models
        .iter()
        .filter(|model| is_catalog_model(model))
        .map(|model| {
            let mut out = json!({
                "id": model["id"], "provider": model["provider"], "providerModel": model["providerModel"],
                "name": model["name"], "maker": model["maker"], "kinds": model["kinds"], "aspects": model["aspects"],
                "durations": model["durations"], "resolutions": model["resolutions"], "transparent": model["transparent"],
            });
            if let Some(options) = model.get("options").and_then(Value::as_array).filter(|options| !options.is_empty()) {
                out["options"] = Value::Array(
                    options
                        .iter()
                        .map(|option| {
                            json!({
                                "name": option["name"], "kind": option["kind"],
                                "values": option["values"], "default": option["default"],
                            })
                        })
                        .collect(),
                );
            }
            if let Some(inputs) = model.get("inputs") {
                out["inputs"] = inputs.clone();
            }
            if let Some(modes) = model.get("modes").and_then(Value::as_array).filter(|modes| !modes.is_empty()) {
                out["modes"] = Value::Array(
                    modes.iter().map(|mode| json!({ "value": mode["value"], "inputs": mode["inputs"] })).collect(),
                );
            }
            out
        })
        .collect();
    Ok(json!({ "models": models }))
}

/// `decodeRemoteWorkflowMediaPrice`.
fn decode_price(value: &Value) -> Result<Value, String> {
    let credits = &value["credits"];
    let valid = value.is_object()
        && (credits.is_null() || number(credits).is_some_and(|credits| (0.0..=PRICE_MAX).contains(&credits)));
    if valid { Ok(json!({ "credits": credits })) } else { invalid("remote workflow price") }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn step(status: &str) -> Value {
        json!({
            "id": "s1", "workflowId": "w1", "runId": null, "nodeId": "n1", "attempt": 1, "agentId": null,
            "status": status, "output": null, "branch": null, "error": null, "startedAt": null, "endedAt": null,
        })
    }

    #[test]
    fn unknown_names_fall_back() {
        assert_eq!(decode_step(&step("later")).expect("a step")["status"], "stopped");
        assert!(decode_step(&json!({ "id": 1 })).is_err());
        let run = json!({
            "run": {
                "id": "r1", "workflowId": "w1", "number": 1, "triggerNodeId": null, "source": "matrix",
                "status": "paused", "error": null, "startedAt": "x", "endedAt": null,
            },
            "steps": [step("done")],
        });
        let decoded = decode_run_detail(&run).expect("a run");
        assert_eq!(decoded["run"]["source"], "manual");
        assert_eq!(decoded["run"]["status"], "stopped");
    }

    #[test]
    fn newer_nodes_become_locked_notes() {
        let detail = json!({
            "summary": { "id": "w1", "title": "A", "steps": 2, "updatedAt": "x", "lastRun": null },
            "graph": {
                "nodes": [
                    { "id": "a", "kind": "prompt", "at": { "x": 0, "y": 0 }, "fields": {} },
                    { "id": "b", "kind": "hologram", "at": { "x": 0, "y": 0 }, "fields": {} },
                ],
                "edges": [{ "id": "e", "from": "a", "to": "b", "type": "text" }],
                "strokes": [],
            },
            "revision": 1,
            "triggers": [],
        });
        let decoded = decode_detail(&detail).expect("a detail");
        assert_eq!(decoded["graph"]["nodes"][1]["kind"], "note");
        assert_eq!(decoded["graph"]["nodes"][1]["locked"], true);
        assert_eq!(decoded["graph"]["edges"], json!([]));
        assert_eq!(decoded["needsNewerApp"], true);
    }

    #[test]
    fn github_history_drops_unknown_events() {
        let history = json!({
            "deliveries": [
                { "id": "d1", "nodeId": "n", "event": "push.later", "item": null, "receivedAt": "x",
                  "outcome": "started", "reason": null, "runId": null },
                { "id": "d2", "nodeId": "n", "event": "comment", "item": null, "receivedAt": "x",
                  "outcome": "queued", "reason": "why", "runId": null },
            ],
            "runs": [],
        });
        let decoded = decode_github_history(&history).expect("a history");
        assert_eq!(decoded["deliveries"].as_array().map(Vec::len), Some(1));
        assert_eq!(decoded["deliveries"][0]["outcome"], "skipped");
        assert_eq!(decoded["deliveries"][0]["reason"], Value::Null);
    }

    #[test]
    fn credits_and_prices() {
        assert_eq!(decode_price(&json!({ "credits": 3 })), Ok(json!({ "credits": 3 })));
        assert!(decode_price(&json!({ "credits": -1 })).is_err());
        let accounts = decode_service_accounts(&json!({ "accounts": [
            { "provider": "sunra", "id": "a1", "name": null, "extra": 1 },
            { "provider": "other", "id": "a2", "name": null },
        ] }))
        .expect("accounts");
        assert_eq!(providers_of(accounts)["sunra"], true);
    }
}
