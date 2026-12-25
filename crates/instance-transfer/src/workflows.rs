use std::collections::HashMap;

use codebot_app_catalog::agent_text::{source_text, text};
use codebot_app_catalog::error::ChannelError;
use codebot_app_catalog::import::archive::error_text;
use codebot_app_catalog::js::js_len;
use codebot_workflow_app::workflows::contract::{graph_format, is_workflow_graph, parse_create};
use codebot_workflow_app::workflows::remote::{format_is_newer, graph_placeholders};
use codebot_workflow_app::workflows::text::text as workflow_text;
use codebot_workflows::nodes::{IdKind, id_fields, id_follows_trigger};
use serde_json::{Map, Value, json};

use crate::manifest::TRANSFER_WORKFLOWS;
use crate::parts::WorkflowsPort;
use crate::service::service_error;

const TITLE_LIMIT: usize = 160;
const UNLINKED: &str = "unlinked";

pub type WorkflowIds = HashMap<String, String>;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Newer {
    Steps,
    Settings,
}

struct TransferWorkflow {
    title: String,
    graph: Value,
    newer: Option<Newer>,
    relink: bool,
}

fn skipped(title: &str, reason: &str) -> String {
    source_text("error.import.transferSettingSkipped", &[("name", title), ("reason", reason)])
}

fn filled(value: Option<&Value>) -> Option<&str> {
    value.and_then(Value::as_str).filter(|value| !value.is_empty())
}

fn own_id(kind: IdKind, value: Option<&Value>) -> Option<&str> {
    let id = filled(value)?;
    (!value.is_some_and(|value| id_follows_trigger(kind, value))).then_some(id)
}

fn has_connection(node: &Value) -> bool {
    id_fields(node["kind"].as_str().unwrap_or_default())
        .into_iter()
        .any(|(name, kind)| kind == IdKind::Connection && own_id(kind, node["fields"].get(name)).is_some_and(|id| id != UNLINKED))
}

fn needs_link(graph: &Value) -> bool {
    graph["nodes"].as_array().into_iter().flatten().any(|node| {
        id_fields(node["kind"].as_str().unwrap_or_default())
            .into_iter()
            .any(|(name, kind)| kind == IdKind::Connection && own_id(kind, node["fields"].get(name)).is_some())
    })
}

fn unlink(node_kind: &str, fields: &mut Map<String, Value>) {
    for (name, kind) in id_fields(node_kind) {
        let value = fields.get(name);
        if kind == IdKind::Connection && own_id(kind, value).is_some_and(|id| id != UNLINKED) {
            fields.insert(name.to_owned(), json!(UNLINKED));
        } else if kind == IdKind::Place && !value.is_some_and(|value| id_follows_trigger(kind, value)) {
            fields.insert(name.to_owned(), json!(""));
        }
    }
    if fields.contains_key("roles") {
        fields.insert("roles".to_owned(), json!(""));
    }
}

fn remap(graph: &Value, agents: &WorkflowIds, channels: &WorkflowIds, export: bool) -> Value {
    let mut graph = graph.clone();
    for node in graph["nodes"].as_array_mut().into_iter().flatten() {
        let node_kind = node["kind"].as_str().unwrap_or_default().to_owned();
        let linked = export && has_connection(node);
        let Some(fields) = node["fields"].as_object_mut() else { continue };
        for (name, kind) in id_fields(&node_kind) {
            let Some(id) = own_id(kind, fields.get(name)) else { continue };
            let next = match kind {
                IdKind::Agent => agents.get(id).cloned().unwrap_or_default(),
                IdKind::Channel => channels.get(id).cloned().unwrap_or_default(),
                IdKind::Account if export => continue,
                IdKind::File | IdKind::Account => String::new(),
                IdKind::Connection | IdKind::Place => continue,
            };
            fields.insert(name.to_owned(), json!(next));
        }
        if linked {
            unlink(&node_kind, fields);
        }
    }
    graph
}

pub fn export_workflows(workflows: &[Value], agent_keys: &WorkflowIds, channel_keys: &WorkflowIds, warnings: &mut Vec<String>) -> Vec<Value> {
    let mut out = Vec::new();
    for workflow in workflows.iter().take(TRANSFER_WORKFLOWS) {
        let title = workflow["summary"]["title"].as_str().unwrap_or_default();
        if workflow["needsNewerApp"] == Value::Bool(true) {
            warnings.push(skipped(title, &workflow_text("error.workflow.newerSteps")));
            continue;
        }
        let graph = &workflow["graph"];
        let mut item = json!({
            "title": title,
            "graph": remap(graph, agent_keys, channel_keys, true),
            "format": graph_format(graph),
        });
        if needs_link(graph) {
            item["relink"] = json!(true);
        }
        out.push(item);
    }
    out
}

fn placeholder_text(node: &Value) -> String {
    [&node["fields"]["text"], &node["fields"]["stepName"], &node["kind"]]
        .into_iter()
        .filter_map(Value::as_str)
        .find(|value| !value.trim().is_empty())
        .unwrap_or_default()
        .to_owned()
}

fn with_placeholders(graph: &Value) -> (Value, Option<Newer>) {
    let (Some(record), Some(nodes), Some(edges)) = (graph.as_object(), graph["nodes"].as_array(), graph["edges"].as_array()) else {
        return (graph.clone(), None);
    };
    let (mut kept, edges, placeholders, newer_settings) = graph_placeholders(record, nodes, edges);
    for (node, source) in kept.iter_mut().zip(nodes) {
        if node["kind"] == source["kind"] || !source.is_object() {
            continue;
        }
        let mut fields = source["fields"].as_object().cloned().unwrap_or_default();
        fields.insert("text".to_owned(), json!(placeholder_text(source)));
        node["fields"] = Value::Object(fields);
    }
    let mut out = record.clone();
    out.insert("nodes".to_owned(), Value::Array(kept));
    out.insert("edges".to_owned(), Value::Array(edges));
    let newer = if placeholders > 0 {
        Some(Newer::Steps)
    } else {
        newer_settings.then_some(Newer::Settings)
    };
    (Value::Object(out), newer)
}

fn decode(value: &Value) -> Option<TransferWorkflow> {
    let title = value["title"].as_str().filter(|title| !title.trim().is_empty() && js_len(title) <= TITLE_LIMIT)?.to_owned();
    let (graph, newer) = with_placeholders(&value["graph"]);
    if !is_workflow_graph(&graph) {
        return None;
    }
    let newer = newer.or_else(|| format_is_newer(value.get("format")).then_some(Newer::Settings));
    Some(TransferWorkflow { title, graph, newer, relink: value["relink"] == Value::Bool(true) })
}

fn starts_from_webhook(graph: &Value) -> bool {
    graph["nodes"].as_array().into_iter().flatten().any(|node| node["kind"] == "trigger" && node["fields"]["trigger"] == "webhook")
}

pub async fn import_workflows(
    values: &[Value],
    port: &dyn WorkflowsPort,
    agent_ids: &WorkflowIds,
    channel_ids: &WorkflowIds,
    warnings: &mut Vec<String>,
) {
    let mut created = false;
    for value in values.iter().take(TRANSFER_WORKFLOWS) {
        let Some(workflow) = decode(value) else {
            warnings.push(text("error.import.transferWorkflowInvalid"));
            continue;
        };
        let graph = remap(&workflow.graph, agent_ids, channel_ids, false);
        let webhook = starts_from_webhook(&graph);
        let made = match parse_create(&json!({ "title": workflow.title, "graph": graph, "paused": true })) {
            Ok(input) => port.create(input).await.map_err(|error| error_text(&service_error(error))),
            Err(failure) => Err(error_text(&ChannelError { message: failure.message, reference: failure.reference })),
        };
        if let Err(reason) = made {
            warnings.push(skipped(&workflow.title, &reason));
            continue;
        }
        created = true;
        let mut warn = |key: &str| warnings.push(source_text(key, &[("name", &workflow.title)]));
        match workflow.newer {
            Some(Newer::Steps) => warn("error.import.transferWorkflowNewer"),
            Some(Newer::Settings) => warn("error.import.transferWorkflowNewerSettings"),
            None => {}
        }
        if webhook {
            warn("error.import.transferWorkflowWebhook");
        }
        if workflow.relink {
            warn("error.import.transferWorkflowConnection");
        }
    }
    if created {
        warnings.push(text("error.import.transferWorkflowPaused"));
    }
}
