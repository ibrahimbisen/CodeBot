//! `workflows:export-file`: the portable workflow file (`encodeWorkflowFile`, `workflowFileHostExport`,
//! `fillWorkflowFileText`, `workflowFileName` of packages/contracts/src/ipc-workflow-file.ts), its source on this
//! computer (`createWorkflowFileExporter` of src/main/workflow-file-export.ts) and `saveExport` of
//! src/main/ipc/workflow-handlers.ts.
//!
//! The file is written only to the path the person chose in the save dialog of the main side
//! (`ShellEffects::show_save_dialog`), as in Electron; a canceled dialog writes nothing.
use super::contract::{self, graph_format, limits};
use super::service::Workflows;
use super::text::text;
use crate::fail::{Failure, Outcome, node_error_code};
use crate::js;
use base64::Engine as _;
use codebot_workflows::answers::{js_keys, js_number_text};
use codebot_workflows::nodes::{IdKind, id_fields, id_follows_trigger};
use serde_json::{Map, Number, Value, json};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;

/// `WORKFLOW_FILE_FORMAT`.
pub const FILE_FORMAT: &str = "codebot.workflow";
/// `WORKFLOW_FILE_VERSION`.
pub const FILE_VERSION: i64 = 1;
/// `WORKFLOW_FILE_EXTENSION`.
pub const FILE_EXTENSION: &str = "codebot-workflow.json";
/// `ATTACHMENT_LIMITS.fileBytes`.
pub const ASSET_BYTES: u64 = 100 * 1024 * 1024;
/// `ATTACHMENT_LIMITS.totalBytes`.
pub const TOTAL_BYTES: u64 = 250 * 1024 * 1024;
/// `WORKFLOW_FILE_MAX_BYTES` (compared with the text's UTF-16 length, as TS does).
pub const FILE_MAX: usize = 2 * limits::GRAPH_BYTES + (TOTAL_BYTES as usize * 4).div_ceil(3) + 64 * 1024;
/// `NAME_LIMIT`.
const NAME_LIMIT: usize = 255;
/// `SECRET_FIELD_LIMIT`.
const SECRET_FIELD_LIMIT: usize = limits::NODES * 32;
/// `WORKFLOW_STEP_NAME_FIELD`.
const STEP_NAME_FIELD: &str = "stepName";
const FILE_NAME_LIMIT: usize = 80;
const UNSAFE_NAME_CHARACTERS: &str = "\\/:*?\"<>|";
const INVALID_HOST_FILE: &str = "The host sent a workflow file that is not valid.";

/// What the export needs from the rest of the app (application-services.ts): the app's version (`app.getVersion()`)
/// and `hasSecret` (`redactSecrets(text) !== text` with the process's secrets). Not bound: the export fails as a
/// not-ready app, so no file leaves without the secret check.
#[derive(Clone)]
pub struct ExportSide {
    pub app_version: String,
    pub has_secret: Arc<dyn Fn(&str) -> bool + Send + Sync>,
}

/// `WorkflowFileSourceAsset`.
#[derive(Debug, Clone, PartialEq)]
pub struct SourceAsset {
    pub name: String,
    pub mime_type: String,
    pub size: u64,
}

/// `WorkflowFileSource`.
pub struct Source<'a> {
    pub title: String,
    pub graph: Value,
    pub app_version: String,
    pub timezone: String,
    /// id -> (name, title)
    pub agents: HashMap<String, (String, Option<String>)>,
    /// id -> name
    pub channels: HashMap<String, String>,
    pub assets: HashMap<String, SourceAsset>,
    pub has_secret: &'a dyn Fn(&str) -> bool,
}

/// `WorkflowFileNeeds`.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Needs {
    pub agents: Vec<String>,
    pub channels: Vec<String>,
    pub files: Vec<String>,
}

fn string_field<'a>(fields: &'a Value, name: &str) -> &'a str {
    fields.get(name).and_then(Value::as_str).unwrap_or("")
}

fn nodes(graph: &Value) -> &[Value] {
    graph.get("nodes").and_then(Value::as_array).map_or(&[], Vec::as_slice)
}

fn kind_of(node: &Value) -> &str {
    node.get("kind").and_then(Value::as_str).unwrap_or("")
}

/// `workflowFileStepName`.
fn step_name(node: &Value) -> String {
    let name = js::trim(string_field(&node["fields"], STEP_NAME_FIELD));
    if name.is_empty() { kind_of(node).to_owned() } else { name.to_owned() }
}

fn id_values(graph: &Value, kind: IdKind) -> Vec<String> {
    let mut values: Vec<String> = Vec::new();
    for node in nodes(graph) {
        for (name, id) in id_fields(kind_of(node)) {
            let value = if id == kind { string_field(&node["fields"], name) } else { "" };
            if !value.is_empty() && !values.iter().any(|known| known == value) {
                values.push(value.to_owned());
            }
        }
    }
    values
}

/// The home folder has the name of the person's account: each path below it starts with `~` in the file. The folder of a
/// cloud sync app (`Library/CloudStorage/<app-address>`) names the account there, so such a File output has no path.
pub fn hide_home(graph: &mut Value, home: &str) {
    let home = home.trim_end_matches(['/', '\\']);
    if home.is_empty() {
        return;
    }
    for node in graph.get_mut("nodes").and_then(Value::as_array_mut).into_iter().flatten() {
        let file_output = node["kind"] == "output" && node["fields"]["target"] == "file";
        for (name, value) in node.get_mut("fields").and_then(Value::as_object_mut).into_iter().flatten() {
            let Some(text) = value.as_str() else { continue };
            let mut shown = text.replace(&format!("{home}/"), "~/").replace(&format!("{home}\\"), "~\\");
            if file_output && name == "path" && shown.replace('\\', "/").to_lowercase().contains("library/cloudstorage/") {
                shown.clear();
            }
            *value = Value::String(shown);
        }
    }
}

/// `workflowFileNeeds`.
pub fn needs(graph: &Value) -> Needs {
    Needs {
        agents: id_values(graph, IdKind::Agent),
        channels: id_values(graph, IdKind::Channel),
        files: id_values(graph, IdKind::File),
    }
}

/// `keyed(prefix)`: one key per id, in the order of first use.
struct Keyed {
    prefix: &'static str,
    ids: Vec<(String, String)>,
    values: Map<String, Value>,
}

impl Keyed {
    fn new(prefix: &'static str) -> Self {
        Self { prefix, ids: Vec::new(), values: Map::new() }
    }

    fn key(&mut self, id: &str, make: impl FnOnce() -> Value) -> String {
        if let Some((_, key)) = self.ids.iter().find(|(known, _)| known == id) {
            return key.clone();
        }
        let next = format!("{}{}", self.prefix, self.ids.len() + 1);
        self.ids.push((id.to_owned(), next.clone()));
        self.values.insert(next.clone(), make());
        next
    }
}

fn problem_at(kind: &str, node: &Value, step: String) -> Value {
    json!({ "kind": kind, "node": node["id"].as_str().unwrap_or(""), "step": step })
}

/// `encodeWorkflowFile` then `workflowFileHostExport`: `{ text, assets, problem }`.
pub fn encode(source: &Source<'_>) -> Value {
    let (mut agents, mut channels, mut assets) = (Keyed::new("agent-"), Keyed::new("channel-"), Keyed::new("file-"));
    let mut links: Vec<Value> = Vec::new();
    let mut uses: Vec<(String, String, String)> = Vec::new();
    let mut problems: Vec<Value> = Vec::new();
    let mut portable_nodes = Vec::new();
    for node in nodes(&source.graph) {
        let kind = kind_of(node);
        let mut fields = node.get("fields").and_then(Value::as_object).cloned().unwrap_or_default();
        // `resolvedTimezone`: a scheduled trigger without its own zone gets the zone of this computer.
        let scheduled = node.get("schedule").is_some_and(|schedule| !schedule.is_null() && schedule != &json!(false));
        if kind == "trigger" && scheduled && string_field(&node["fields"], "timezone").is_empty() {
            fields.insert("timezone".into(), json!(source.timezone));
        }
        let mut needs_link = false;
        for (name, id) in id_fields(kind) {
            let value = string_field(&node["fields"], name);
            if value.is_empty() || id_follows_trigger(id, &json!(value)) {
                continue;
            }
            needs_link |= matches!(id, IdKind::Connection | IdKind::Place);
            let portable = match id {
                IdKind::Agent => match source.agents.get(value) {
                    Some((agent, title)) => agents.key(value, || {
                        let mut reference = json!({ "kind": "agent", "name": agent });
                        if let Some(title) = title.as_deref().filter(|title| !title.is_empty()) {
                            reference["title"] = json!(title);
                        }
                        reference
                    }),
                    None => String::new(),
                },
                IdKind::Channel => match source.channels.get(value) {
                    Some(channel) => channels.key(value, || json!({ "kind": "channel", "name": channel })),
                    None => String::new(),
                },
                IdKind::File => {
                    let asset = source.assets.get(value);
                    let step = step_name(node);
                    match asset {
                        None => problems.push(problem_at("asset-missing", node, step.clone())),
                        Some(asset) if asset.size > ASSET_BYTES => {
                            problems.push(problem_at("asset-too-large", node, step.clone()));
                        }
                        Some(_) => {}
                    }
                    match asset.filter(|asset| asset.size <= ASSET_BYTES) {
                        Some(asset) => {
                            if !uses.iter().any(|(id, _, _)| id == value) {
                                uses.push((value.to_owned(), node["id"].as_str().unwrap_or("").to_owned(), step));
                            }
                            assets.key(value, || json!({ "name": asset.name, "type": asset.mime_type, "data": "" }))
                        }
                        None => String::new(),
                    }
                }
                IdKind::Connection | IdKind::Place | IdKind::Account => String::new(),
            };
            fields.insert(name.to_owned(), Value::String(portable));
        }
        let app_field = match kind {
            "trigger" => Some("trigger"),
            "output" => Some("target"),
            _ => None,
        };
        if let (true, Some(app_field)) = (needs_link, app_field) {
            links.push(json!({ "node": node["id"].clone(), "app": string_field(&node["fields"], app_field) }));
        }
        let mut portable = node.clone();
        portable["fields"] = Value::Object(fields);
        portable_nodes.push(portable);
    }
    if let Some(problem) = problems.into_iter().next() {
        return failed(problem);
    }
    let mut graph = source.graph.clone();
    if let Some(graph) = graph.as_object_mut() {
        graph.insert("nodes".into(), Value::Array(portable_nodes));
    }
    let declared: u64 = assets.ids.iter().filter_map(|(id, _)| source.assets.get(id)).map(|asset| asset.size).sum();
    if declared > TOTAL_BYTES || contract::stringify(&graph).len() > limits::GRAPH_BYTES {
        return failed(json!({ "kind": "too-large" }));
    }
    let secrets = secret_fields(source, &graph);
    if !secrets.is_empty() {
        return failed(json!({ "kind": "secret", "fields": secrets }));
    }
    let mut references = agents.values;
    references.extend(channels.values);
    let file = json!({
        "format": FILE_FORMAT,
        "version": FILE_VERSION,
        "graphFormat": graph_format(&graph),
        "minAppVersion": source.app_version,
        "title": source.title,
        "graph": graph,
        "references": references,
        "links": links,
        "assets": assets.values,
    });
    let sources: Vec<Value> = assets
        .ids
        .iter()
        .map(|(id, key)| {
            let (node, step) = uses
                .iter()
                .find(|(used, _, _)| used == id)
                .map_or((String::new(), String::new()), |(_, node, step)| (node.clone(), step.clone()));
            json!({ "key": key, "fileId": id, "node": node, "step": step })
        })
        .collect();
    json!({ "text": contract::stringify(&file), "assets": sources, "problem": null })
}

fn failed(problem: Value) -> Value {
    json!({ "text": null, "assets": [], "problem": problem })
}

/// `secretFields`: the title, the names of the agents, channels and files that go in the file, then every non-empty text field of every step (in `Object.entries` order).
fn secret_fields(source: &Source<'_>, graph: &Value) -> Vec<Value> {
    let mut found = Vec::new();
    if (source.has_secret)(&source.title) {
        found.push(json!({ "node": "", "step": "", "field": "title" }));
    }
    let wanted = needs(&source.graph);
    let agents = wanted.agents.iter().filter_map(|id| source.agents.get(id));
    let names = agents
        .flat_map(|(name, title)| [Some(name), title.as_ref()].into_iter().flatten())
        .chain(wanted.channels.iter().filter_map(|id| source.channels.get(id)))
        .chain(wanted.files.iter().filter_map(|id| source.assets.get(id)).map(|asset| &asset.name));
    for name in names {
        if (source.has_secret)(name) {
            found.push(json!({ "node": "", "step": "", "field": STEP_NAME_FIELD }));
        }
    }
    for node in nodes(graph) {
        let Some(fields) = node.get("fields").and_then(Value::as_object) else { continue };
        for field in js_keys(fields) {
            if let Some(value) = fields[field].as_str()
                && !value.is_empty()
                && (source.has_secret)(value)
            {
                found.push(json!({ "node": node["id"].clone(), "step": step_name(node), "field": field }));
            }
        }
    }
    found
}

/// `WorkflowFileFill`.
#[derive(Debug, Clone, PartialEq)]
pub enum Fill {
    Ok { text: String, name: String },
    Problem(Value),
}

/// `fillWorkflowFileText`: the assets' bytes go in as base64, then the file is `JSON.stringify(file, null, 2)` plus a
/// new line. A text that is not a workflow file throws, as in TS.
pub fn fill_text(text: &str, sources: &[Value], data: &HashMap<String, Vec<u8>>) -> Outcome<Fill> {
    let invalid = || Failure::text(INVALID_HOST_FILE);
    let mut value = match serde_json::from_str::<Value>(text) {
        Ok(Value::Object(value)) => value,
        _ => return Err(invalid()),
    };
    if value.get("format").and_then(Value::as_str) != Some(FILE_FORMAT) {
        return Err(invalid());
    }
    let Some(mut assets) = value.get("assets").and_then(Value::as_object).cloned() else { return Err(invalid()) };
    let mut total: u64 = 0;
    for source in sources {
        let key = source["key"].as_str().unwrap_or("");
        let Some(asset) = assets.get(key).and_then(Value::as_object).cloned() else { return Err(invalid()) };
        let where_ = |kind: &str| json!({ "kind": kind, "node": source["node"].clone(), "step": source["step"].clone() });
        let Some(bytes) = data.get(key) else { return Ok(Fill::Problem(where_("asset-missing"))) };
        if bytes.len() as u64 > ASSET_BYTES {
            return Ok(Fill::Problem(where_("asset-too-large")));
        }
        total += bytes.len() as u64;
        let mut filled = asset;
        filled.insert("data".into(), json!(base64::engine::general_purpose::STANDARD.encode(bytes)));
        assets.insert(key.to_owned(), Value::Object(filled));
    }
    if total > TOTAL_BYTES {
        return Ok(Fill::Problem(json!({ "kind": "too-large" })));
    }
    value.insert("assets".into(), Value::Object(assets));
    let filled = format!("{}\n", pretty(&Value::Object(value.clone())));
    if js::len(&filled) > FILE_MAX {
        return Ok(Fill::Problem(json!({ "kind": "too-large" })));
    }
    let title = value.get("title").and_then(Value::as_str).unwrap_or("");
    Ok(Fill::Ok { text: filled, name: file_name(title) })
}

/// `workflowFileName`: unsafe characters become `-`, at most 80 UTF-16 units, then the extension.
pub fn file_name(title: &str) -> String {
    let safe: String =
        title.chars().map(|c| if c < ' ' || UNSAFE_NAME_CHARACTERS.contains(c) { '-' } else { c }).collect();
    let cut = js::slice(js::trim(&safe), 0, FILE_NAME_LIMIT);
    let safe = js::trim(&cut);
    format!("{}.{FILE_EXTENSION}", if safe.is_empty() { "workflow" } else { safe })
}

/// `JSON.stringify(value, null, 2)`.
pub fn pretty(value: &Value) -> String {
    let mut out = String::new();
    write_pretty(value, 0, &mut out);
    out
}

fn number_text(number: &Number) -> String {
    match (number.as_u64(), number.as_i64()) {
        (Some(n), _) => js_number_text(n as f64),
        (_, Some(n)) => js_number_text(n as f64),
        _ => match number.as_f64().filter(|n| n.is_finite()) {
            Some(n) => js_number_text(n),
            None => "null".into(),
        },
    }
}

fn write_pretty(value: &Value, depth: usize, out: &mut String) {
    let indent = |depth: usize, out: &mut String| out.push_str(&"  ".repeat(depth));
    match value {
        Value::Null => out.push_str("null"),
        Value::Bool(flag) => out.push_str(if *flag { "true" } else { "false" }),
        Value::Number(number) => out.push_str(&number_text(number)),
        Value::String(text) => out.push_str(&serde_json::to_string(text).unwrap_or_default()),
        Value::Array(items) if items.is_empty() => out.push_str("[]"),
        Value::Array(items) => {
            out.push_str("[\n");
            for (index, item) in items.iter().enumerate() {
                if index > 0 {
                    out.push_str(",\n");
                }
                indent(depth + 1, out);
                write_pretty(item, depth + 1, out);
            }
            out.push('\n');
            indent(depth, out);
            out.push(']');
        }
        Value::Object(map) if map.is_empty() => out.push_str("{}"),
        Value::Object(map) => {
            out.push_str("{\n");
            for (index, key) in js_keys(map).into_iter().enumerate() {
                if index > 0 {
                    out.push_str(",\n");
                }
                indent(depth + 1, out);
                out.push_str(&serde_json::to_string(key).unwrap_or_default());
                out.push_str(": ");
                write_pretty(&map[key], depth + 1, out);
            }
            out.push('\n');
            indent(depth, out);
            out.push('}');
        }
    }
}

// ------------------------------------------------------------------------------------------------ guards

fn bounded(value: &Value, max: usize) -> bool {
    js::bounded(value, max)
}

fn is_file_field(value: &Value) -> bool {
    value.is_object()
        && bounded(&value["node"], NAME_LIMIT)
        && bounded(&value["step"], NAME_LIMIT)
        && bounded(&value["field"], NAME_LIMIT)
}

/// `isWorkflowFileExportProblem`.
pub fn is_problem(value: &Value) -> bool {
    if !value.is_object() {
        return false;
    }
    match value["kind"].as_str() {
        Some("too-large") => true,
        Some("secret") => value["fields"]
            .as_array()
            .is_some_and(|fields| fields.len() <= SECRET_FIELD_LIMIT && fields.iter().all(is_file_field)),
        Some("asset-missing" | "asset-too-large") => {
            bounded(&value["node"], NAME_LIMIT) && bounded(&value["step"], NAME_LIMIT)
        }
        _ => false,
    }
}

fn is_asset_source(value: &Value) -> bool {
    value.is_object()
        && js::identifier(&value["key"])
        && js::identifier(&value["fileId"])
        && bounded(&value["node"], NAME_LIMIT)
        && bounded(&value["step"], NAME_LIMIT)
}

/// `isWorkflowFileHostExport` (the answer of another server's `/v1/workflows/export`).
pub fn is_host_export(value: &Value) -> bool {
    value.is_object()
        && (value["text"].is_null() || bounded(&value["text"], 2 * limits::GRAPH_BYTES))
        && value["assets"]
            .as_array()
            .is_some_and(|assets| assets.len() <= limits::NODES && assets.iter().all(is_asset_source))
        && (value["problem"].is_null() || is_problem(&value["problem"]))
}

// ------------------------------------------------------------------------------------------------ the service

impl Workflows {
    /// Binds the app's version and the secret check of the export (application-services.ts).
    pub fn set_export_side(&self, side: ExportSide) {
        *self.export_side.write().unwrap_or_else(std::sync::PoisonError::into_inner) = Some(side);
    }

    fn export_side(&self) -> Outcome<ExportSide> {
        self.export_side
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
            .ok_or_else(|| Failure::text(text("error.app.notReady")))
    }

    /// `mailbox.resolveAttachment(fileId)` (a failure is none): `(path, name, mimeType)`.
    async fn attachment(&self, file_id: &str) -> Option<(PathBuf, String, String)> {
        let found = self.services.agents().resolve_attachment(file_id).await.ok().flatten()?;
        let path = found["path"].as_str()?;
        let text_of = |name: &str| found[name].as_str().unwrap_or("").to_owned();
        Some((PathBuf::from(path), text_of("name"), text_of("mimeType")))
    }

    /// `WorkflowFileExporter.source(detail)`.
    pub async fn export_source(self: &Arc<Self>, detail: &Value) -> Outcome<Value> {
        let side = self.export_side()?;
        let mut graph = detail["graph"].clone();
        if let Some(home) = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE")) {
            hide_home(&mut graph, &home.to_string_lossy());
        }
        let needs = needs(&graph);
        let agents = self
            .services
            .agents()
            .list_agents()
            .await
            .map_err(Failure::from)?
            .into_iter()
            .filter_map(|agent| {
                let id = agent["id"].as_str()?.to_owned();
                needs.agents.contains(&id).then(|| {
                    let name = agent["name"].as_str().unwrap_or("").to_owned();
                    (id, (name, agent["title"].as_str().map(str::to_owned)))
                })
            })
            .collect();
        let mut channels = HashMap::new();
        for channel_id in &needs.channels {
            if let Ok(channel) = self.services.agents().get_channel(channel_id).await
                && let Some(name) = channel["name"].as_str()
            {
                channels.insert(channel_id.clone(), name.to_owned());
            }
        }
        let mut assets = HashMap::new();
        for file_id in &needs.files {
            let Some((path, name, mime_type)) = self.attachment(file_id).await else { continue };
            if let Ok(info) = blocking_io(move || std::fs::metadata(&path)).await {
                assets.insert(file_id.clone(), SourceAsset { name, mime_type, size: info.len() });
            }
        }
        let has_secret = Arc::clone(&side.has_secret);
        let source = Source {
            title: detail["summary"]["title"].as_str().unwrap_or("").to_owned(),
            graph,
            app_version: side.app_version,
            timezone: self.zone(),
            agents,
            channels,
            assets,
            has_secret: &*has_secret,
        };
        Ok(encode(&source))
    }

    /// `WorkflowFileExporter.bytes(fileId)`.
    async fn export_bytes(&self, file_id: &str) -> Option<Vec<u8>> {
        let (path, _, _) = self.attachment(file_id).await?;
        blocking_io(move || std::fs::read(path)).await.ok()
    }

    /// `exportFile` on this computer.
    pub async fn export_file(self: &Arc<Self>, workflow_id: String) -> Outcome<Value> {
        let detail = self.get(workflow_id).await?;
        let source = self.export_source(&detail).await?;
        let mut data = HashMap::new();
        for asset in source["assets"].as_array().into_iter().flatten() {
            let (Some(key), Some(file_id)) = (asset["key"].as_str(), asset["fileId"].as_str()) else { continue };
            if let Some(bytes) = self.export_bytes(file_id).await {
                data.insert(key.to_owned(), bytes);
            }
        }
        self.save_export(&source, &data).await
    }

    /// `exportFile` of another server: its `/v1/workflows/export` answer, the assets through `downloadAttachment`.
    pub async fn export_remote_file(self: &Arc<Self>, server_id: &str, workflow_id: String) -> Outcome<Value> {
        let servers = self.services.servers();
        let source = super::remote::export_source(servers.as_ref(), server_id, &workflow_id).await?;
        let mut data = HashMap::new();
        if source["problem"].is_null() && !source["text"].is_null() {
            for asset in source["assets"].as_array().into_iter().flatten() {
                let (Some(key), Some(file_id)) = (asset["key"].as_str(), asset["fileId"].as_str()) else { continue };
                let Ok(file) = servers.download_attachment(file_id, server_id, Value::Null).await else { continue };
                let bytes = file["bytes"]
                    .as_str()
                    .and_then(|bytes| base64::engine::general_purpose::STANDARD.decode(bytes).ok());
                if let Some(bytes) = bytes {
                    data.insert(key.to_owned(), bytes);
                }
            }
        }
        self.save_export(&source, &data).await
    }

    /// `saveExport(source, bytes)`: `{ saved, problem }`. The file goes only where the save dialog says.
    async fn save_export(&self, source: &Value, data: &HashMap<String, Vec<u8>>) -> Outcome<Value> {
        // `fillWorkflowFileExport`.
        let host_text = match (&source["problem"], source["text"].as_str()) {
            (Value::Null, Some(host_text)) => host_text,
            (problem, _) => {
                let problem = if problem.is_null() { json!({ "kind": "too-large" }) } else { problem.clone() };
                return Ok(json!({ "saved": false, "problem": problem }));
            }
        };
        let sources = source["assets"].as_array().cloned().unwrap_or_default();
        let (body, name) = match fill_text(host_text, &sources, data)? {
            Fill::Ok { text, name } => (text, name),
            Fill::Problem(problem) => return Ok(json!({ "saved": false, "problem": problem })),
        };
        let shell = self.services.shell();
        let default_path = shell.downloads_folder().map_or_else(|| PathBuf::from(&name), |folder| folder.join(&name));
        let options = json!({
            "title": text("dialog.saveWorkflow"),
            "defaultPath": default_path.to_string_lossy(),
            "filters": [{ "name": text("dialog.filter.workflow"), "extensions": ["json"] }],
            "showsTagField": false,
        });
        let answer = shell.show_save_dialog(options).await.map_err(Failure::from)?;
        let chosen = answer["filePath"].as_str().filter(|path| !path.is_empty());
        let (false, Some(path)) = (answer["canceled"].as_bool() == Some(true), chosen) else {
            return Ok(json!({ "saved": false, "problem": null }));
        };
        let path = PathBuf::from(path);
        let target = path.clone();
        blocking_io(move || std::fs::write(&target, body.as_bytes())).await.map_err(|error| {
            let (code, message) = node_error_code(&error);
            Failure::with_reference(format!("{code}: {message}, open '{}'", path.display()), format!("errno/{code}"))
        })?;
        Ok(json!({ "saved": true, "problem": null }))
    }
}

/// A file call on a blocking thread (a lost thread is an I/O error).
async fn blocking_io<T: Send + 'static>(
    work: impl FnOnce() -> std::io::Result<T> + Send + 'static,
) -> std::io::Result<T> {
    tokio::task::spawn_blocking(work).await.unwrap_or_else(|error| Err(std::io::Error::other(error.to_string())))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn graph() -> Value {
        json!({
            "format": 3,
            "nodes": [
                { "id": "t", "kind": "trigger", "x": 0, "y": 0, "schedule": { "kind": "daily" },
                  "fields": { "trigger": "manual" } },
                { "id": "a", "kind": "agent", "x": 1.5, "y": 0, "fields": { "agentId": "agent-9", "stepName": " Ask " } },
                { "id": "f", "kind": "asset", "x": 2, "y": 0, "fields": { "fileId": "file-x" } },
                { "id": "b", "kind": "agent", "x": 3, "y": 0, "fields": { "agentId": "agent-9" } },
            ],
            "edges": [],
        })
    }

    fn source<'a>(graph: Value, has_secret: &'a dyn Fn(&str) -> bool) -> Source<'a> {
        Source {
            title: "Daily / report".into(),
            graph,
            app_version: "1.2.3".into(),
            timezone: "Europe/Berlin".into(),
            agents: HashMap::from([("agent-9".into(), ("Ada".into(), Some("Writer".into())))]),
            channels: HashMap::new(),
            assets: HashMap::from([(
                "file-x".into(),
                SourceAsset { name: "a.png".into(), mime_type: "image/png".into(), size: 3 },
            )]),
            has_secret,
        }
    }

    #[test]
    fn needs_lists_each_id_once() {
        let found = needs(&graph());
        assert_eq!(found.agents, vec!["agent-9"]);
        assert_eq!(found.files, vec!["file-x"]);
        assert!(found.channels.is_empty());
    }

    #[test]
    fn encode_makes_portable_keys_and_fills_the_zone() {
        let none = |_: &str| false;
        let export = encode(&source(graph(), &none));
        assert_eq!(export["problem"], Value::Null);
        assert_eq!(export["assets"], json!([{ "key": "file-1", "fileId": "file-x", "node": "f", "step": "asset" }]));
        let file: Value = serde_json::from_str(export["text"].as_str().unwrap()).unwrap();
        assert_eq!(file["references"], json!({ "agent-1": { "kind": "agent", "name": "Ada", "title": "Writer" } }));
        assert_eq!(file["graph"]["nodes"][0]["fields"], json!({ "trigger": "manual", "timezone": "Europe/Berlin" }));
        assert_eq!(file["graph"]["nodes"][1]["fields"]["agentId"], "agent-1");
        assert_eq!(file["graph"]["nodes"][3]["fields"]["agentId"], "agent-1");
        assert_eq!(file["assets"], json!({ "file-1": { "name": "a.png", "type": "image/png", "data": "" } }));
        assert_eq!(file["minAppVersion"], "1.2.3");
    }

    #[test]
    fn encode_reports_missing_assets_and_secrets() {
        let none = |_: &str| false;
        let mut missing = source(graph(), &none);
        missing.assets.clear();
        assert_eq!(
            encode(&missing)["problem"],
            json!({ "kind": "asset-missing", "node": "f", "step": "asset" })
        );
        let secret = |text: &str| text.contains("Daily");
        assert_eq!(
            encode(&source(graph(), &secret))["problem"],
            json!({ "kind": "secret", "fields": [{ "node": "", "step": "", "field": "title" }] })
        );
    }

    #[test]
    fn the_file_holds_no_account_name_and_no_secret_name() {
        let mut shared = json!({ "nodes": [
            { "id": "o", "kind": "output", "fields": { "target": "file", "path": "/Users/ada/Reports/a.txt",
                "connectionId": "conn-secret-account", "message": "Read /Users/ada/notes.md" } },
            { "id": "c", "kind": "output", "fields": { "target": "file",
                "path": "~/Library/CloudStorage/GoogleDrive-ada@example.test/a.txt" } },
            { "id": "i", "kind": "image", "fields": { "account": "ada-account-id" } },
        ], "edges": [] });
        hide_home(&mut shared, "/Users/ada/");
        let none = |_: &str| false;
        let export = encode(&source(shared, &none));
        let text = export["text"].as_str().unwrap_or_else(|| panic!("{export}"));
        for hidden in ["/Users/ada", "ada@example", "ada-account-id", "conn-secret-account"] {
            assert!(!text.contains(hidden), "{hidden}: {text}");
        }
        assert!(text.contains("~/Reports/a.txt") && text.contains("~/notes.md"), "{text}");
        let secret = |value: &str| value == "Writer";
        assert_eq!(
            encode(&source(graph(), &secret))["problem"],
            json!({ "kind": "secret", "fields": [{ "node": "", "step": "", "field": STEP_NAME_FIELD }] })
        );
    }

    #[test]
    fn fill_text_puts_the_bytes_in_and_names_the_file() {
        let none = |_: &str| false;
        let export = encode(&source(graph(), &none));
        let sources = export["assets"].as_array().unwrap().clone();
        let data = HashMap::from([("file-1".to_owned(), b"abc".to_vec())]);
        let Fill::Ok { text, name } = fill_text(export["text"].as_str().unwrap(), &sources, &data).unwrap() else {
            panic!("not filled")
        };
        assert_eq!(name, "Daily - report.codebot-workflow.json");
        assert!(text.ends_with("}\n"));
        assert!(text.contains("\"data\": \"YWJj\""));
        assert!(text.starts_with("{\n  \"format\": \"codebot.workflow\",\n  \"version\": 1,"));
        assert_eq!(
            fill_text(export["text"].as_str().unwrap(), &sources, &HashMap::new()).unwrap(),
            Fill::Problem(json!({ "kind": "asset-missing", "node": "f", "step": "asset" }))
        );
        assert!(fill_text("{}", &sources, &data).is_err());
    }

    #[test]
    fn pretty_is_javascript_json_with_two_spaces() {
        let value: Value = serde_json::from_str(r#"{"b":[1.0,{}],"2":[],"a":{"x":"y"}}"#).unwrap();
        assert_eq!(pretty(&value), "{\n  \"2\": [],\n  \"b\": [\n    1,\n    {}\n  ],\n  \"a\": {\n    \"x\": \"y\"\n  }\n}");
    }

    #[test]
    fn file_names_are_safe() {
        assert_eq!(file_name(""), "workflow.codebot-workflow.json");
        assert_eq!(file_name("  a:b\n "), "a-b-.codebot-workflow.json");
        assert_eq!(file_name(&"x".repeat(100)), format!("{}.codebot-workflow.json", "x".repeat(80)));
    }

    #[test]
    fn host_exports_are_checked() {
        assert!(is_host_export(&json!({ "text": null, "assets": [], "problem": { "kind": "too-large" } })));
        assert!(is_host_export(&json!({ "text": "{}", "assets": [{ "key": "file-1", "fileId": "f", "node": "", "step": "" }], "problem": null })));
        assert!(!is_host_export(&json!({ "text": null, "assets": [], "problem": { "kind": "other" } })));
        assert!(!is_host_export(&json!({ "text": 1, "assets": [], "problem": null })));
    }
}
