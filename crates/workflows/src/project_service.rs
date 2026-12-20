//! The rules of `src/backend/projects/project-service.ts` that do not need the agent service: what a request to create,
//! change, archive or delete a project, to add or remove a folder, or to move an agent means for the project record.
//!
//! Every function takes the project record as the TypeScript store holds it and answers with a plan: the change for the
//! record (`store.update(id, change)`), and the effects for the agent service (create, set access, delete) that the host
//! does. Rust has no way to call the TypeScript agent service, so a plan is the contract between them (the same as
//! `plan.rs` for the workflow engine). The folder checks run on the disk behind the `FolderSystem` trait; `DiskFolders`
//! is the real one (stat, realpath, and the protected folders of `src/main/agent-folders.ts`).

use crate::graph::js_trim;
use crate::project::{folder_inside, project_folders};
use serde_json::{Map, Value, json};
use std::path::Path;

pub const PROJECT_LIMIT: usize = 100;
pub const AGENT_LIMIT: usize = 16;
pub const FOLDER_LIMIT: usize = 32;
const DEFAULT_ACCESS: &str = "normal";

/// What the rules need from the disk.
pub trait FolderSystem {
    fn is_directory(&self, path: &str) -> bool;
    /// `realpath`; the path itself when it cannot be resolved.
    fn real_path(&self, path: &str) -> String;
    fn is_protected(&self, path: &str) -> bool;
}

/// A refusal or error of the project service. `key` is the message key of `error.project.*` in the i18n source.
#[derive(Debug, Clone, PartialEq)]
pub struct ProjectFailure {
    pub key: &'static str,
    pub message: String,
}

impl ProjectFailure {
    fn new(key: &'static str) -> Self {
        let message = match key {
            "error.project.notFound" => "This project no longer exists.",
            "error.project.archived" => "This project is archived. Restore it first.",
            "error.project.nameRequired" => "Give the project a name.",
            "error.project.agentRequired" => "A project needs at least one agent.",
            "error.project.agentNotFound" => "This agent is not part of the project.",
            "error.project.agentNameRequired" => "Give the agent a name.",
            "error.project.folderMissing" => "This folder does not exist.",
            "error.project.folderProtected" => "CodeBot cannot use this folder. Choose a different folder.",
            "error.project.workspaceOutside" => {
                "The workspace of a project agent must be a project folder or a folder in one. Choose a different folder."
            }
            _ => "The project action failed.",
        };
        Self { key, message: message.to_owned() }
    }

    fn limit(key: &'static str, limit: usize) -> Self {
        let message = if key == "error.project.limit" {
            format!("You have the maximum number of projects ({limit}). Delete a project first.")
        } else {
            format!("A project can have at most {limit} agents.")
        };
        Self { key, message }
    }

    pub fn to_value(&self) -> Value {
        json!({ "key": self.key, "message": self.message })
    }
}

type Planned<T> = Result<T, ProjectFailure>;

/// The folder check of `#checkedFolder`.
#[derive(Debug, Clone, PartialEq)]
pub enum Checked {
    Chosen(String),
    Refused { path: String, refusal: &'static str },
}

pub struct ProjectRules<F: FolderSystem> {
    pub folders: F,
}

/// The name of the first agent of a new project: the project name plus "Dev". The TypeScript copy is `firstAgentName`
/// (`packages/contracts/src/project-agent-name.ts`).
pub fn first_agent_name(project_name: &str) -> String {
    const LIMIT: usize = 80;
    let name = js_trim(project_name);
    let ends_in_dev = name.rsplit(char::is_whitespace).next().is_some_and(|last| {
        last.eq_ignore_ascii_case("dev") || last.eq_ignore_ascii_case("developer")
    }) && !name.is_empty();
    if ends_in_dev {
        return cut_utf16(name, LIMIT);
    }
    format!("{} Dev", cut_utf16(name, LIMIT - 4))
}

/// The start of `text` of at most `limit` UTF-16 units, without a split character and without end spaces.
fn cut_utf16(text: &str, limit: usize) -> String {
    let mut units = 0;
    let mut out = String::new();
    for c in text.chars() {
        units += c.len_utf16();
        if units > limit {
            break;
        }
        out.push(c);
    }
    out.trim_end().to_owned()
}

fn text(v: &Value, key: &str) -> String {
    v.get(key).and_then(Value::as_str).unwrap_or("").to_owned()
}

fn strings(v: &Value, key: &str) -> Vec<String> {
    v.get(key).and_then(Value::as_array).into_iter().flatten().filter_map(|s| s.as_str().map(str::to_owned)).collect()
}

fn present<'a>(v: &'a Value, key: &str) -> Option<&'a Value> {
    v.get(key)
}

/// The record is not archived (`#requireActive`; `#require` is the caller's lookup).
fn active(project: &Value) -> Planned<()> {
    if project["archivedAt"].is_null() { Ok(()) } else { Err(ProjectFailure::new("error.project.archived")) }
}

fn access_for(level: &str) -> &'static str {
    if level == "open" { "full" } else { "workspace" }
}

/// `withoutWorkspace`.
fn without_workspace(project: &Value, agent_id: &str) -> Value {
    let kept: Map<String, Value> = project["agentWorkspaces"]
        .as_object()
        .into_iter()
        .flatten()
        .filter(|(id, _)| id.as_str() != agent_id)
        .map(|(id, folder)| (id.clone(), folder.clone()))
        .collect();
    Value::Object(kept)
}

fn project_folder_list(project: &Value) -> Vec<String> {
    project_folders(&text(project, "mainFolder"), &strings(project, "additionalFolders"))
}

fn refusal_failure(refusal: &str) -> ProjectFailure {
    ProjectFailure::new(if refusal == "missing" {
        "error.project.folderMissing"
    } else {
        "error.project.folderProtected"
    })
}

impl<F: FolderSystem> ProjectRules<F> {
    pub fn new(folders: F) -> Self {
        Self { folders }
    }

    /// `#checkedFolder`.
    pub fn check(&self, picked: &str) -> Checked {
        if !self.folders.is_directory(picked) {
            return Checked::Refused { path: picked.to_owned(), refusal: "missing" };
        }
        let path = self.folders.real_path(picked);
        if self.folders.is_protected(&path) {
            return Checked::Refused { path, refusal: "protected" };
        }
        Checked::Chosen(path)
    }

    /// `checkFolder`: the `ProjectFolderChoice` of a picked path.
    pub fn folder_choice(&self, picked: &str) -> Value {
        match self.check(picked) {
            Checked::Chosen(path) => json!({ "outcome": "chosen", "path": path }),
            Checked::Refused { path, refusal } => json!({ "outcome": "refused", "path": path, "refusal": refusal }),
        }
    }

    fn checked_or_fail(&self, picked: &str) -> Planned<String> {
        match self.check(picked) {
            Checked::Chosen(path) => Ok(path),
            Checked::Refused { refusal, .. } => Err(refusal_failure(refusal)),
        }
    }

    /// `create`, up to the store write: the record to store and the agents to make (`agents[].runtime` is the input's
    /// runtime or the project default). The host first looks up `createdBy(operationId)` and skips this when it finds one.
    /// `project_count` is how many projects exist.
    pub fn plan_create(
        &self,
        input: &Value,
        owner_id: Option<&str>,
        project_id: &str,
        now_iso: &str,
        project_count: usize,
    ) -> Planned<Value> {
        let name = js_trim(input["name"].as_str().unwrap_or("")).to_owned();
        if name.is_empty() {
            return Err(ProjectFailure::new("error.project.nameRequired"));
        }
        if project_count >= PROJECT_LIMIT {
            return Err(ProjectFailure::limit("error.project.limit", PROJECT_LIMIT));
        }
        let listed: Vec<Value> = input["agents"].as_array().cloned().unwrap_or_default();
        let agent_inputs = if listed.is_empty() { vec![json!({ "name": first_agent_name(&name), "role": "" })] } else { listed };
        if agent_inputs.len() > AGENT_LIMIT {
            return Err(ProjectFailure::limit("error.project.agentLimit", AGENT_LIMIT));
        }
        let main = self.checked_or_fail(input["mainFolder"].as_str().unwrap_or(""))?;
        let mut extra: Vec<String> = Vec::new();
        for picked in strings(input, "additionalFolders") {
            let Checked::Chosen(path) = self.check(&picked) else { continue };
            if folder_inside(&main, &path) || extra.iter().any(|folder| folder_inside(folder, &path)) {
                continue;
            }
            for index in (0..extra.len()).rev() {
                if folder_inside(&path, &extra[index]) {
                    extra.remove(index);
                }
            }
            if extra.len() < FOLDER_LIMIT {
                extra.push(path);
            }
        }
        let default_runtime = input.get("defaultRuntime").cloned().unwrap_or(Value::Null);
        let reply_rule = input["replyRule"].as_str().filter(|rule| !js_trim(rule).is_empty());
        let record = json!({
            "id": project_id,
            "name": name,
            "color": input.get("color").cloned().unwrap_or(Value::Null),
            "mainFolder": main,
            "additionalFolders": extra,
            "accessLevel": input["accessLevel"].as_str().unwrap_or(DEFAULT_ACCESS),
            "defaultRuntime": default_runtime,
            "replyRule": reply_rule,
            "instructions": input["instructions"].as_str().unwrap_or(""),
            "agentIds": [],
            "ownerId": owner_id,
            "createdAt": now_iso,
            "updatedAt": now_iso,
            "archivedAt": null,
        });
        let agents: Vec<Value> = agent_inputs.iter().map(|agent| agent_seed(&record, agent)).collect();
        Ok(json!({ "record": record, "agents": agents }))
    }

    /// `createAgent`: the agent to make in an active project.
    pub fn plan_create_agent(&self, project: &Value, input: &Value) -> Planned<Value> {
        active(project)?;
        if js_trim(input["name"].as_str().unwrap_or("")).is_empty() {
            return Err(ProjectFailure::new("error.project.agentNameRequired"));
        }
        if project["agentIds"].as_array().map_or(0, Vec::len) >= AGENT_LIMIT {
            return Err(ProjectFailure::limit("error.project.agentLimit", AGENT_LIMIT));
        }
        Ok(agent_seed(project, input))
    }

    /// `update`: the change for the record, and the access level the host sets on every agent when it changed.
    pub fn plan_update(&self, project: &Value, input: &Value) -> Planned<Value> {
        active(project)?;
        let mut change = Map::new();
        if let Some(name) = present(input, "name") {
            let name = js_trim(name.as_str().unwrap_or(""));
            if name.is_empty() {
                return Err(ProjectFailure::new("error.project.nameRequired"));
            }
            change.insert("name".into(), json!(name));
        }
        for key in ["color", "defaultRuntime", "instructions", "accessLevel"] {
            if let Some(value) = present(input, key) {
                change.insert(key.into(), value.clone());
            }
        }
        if let Some(rule) = present(input, "replyRule") {
            let kept = rule.as_str().filter(|text| !js_trim(text).is_empty());
            change.insert("replyRule".into(), json!(kept));
        }
        let main_now = text(project, "mainFolder");
        if let Some(picked) = input["mainFolder"].as_str().filter(|picked| *picked != main_now) {
            let main = self.checked_or_fail(picked)?;
            let kept: Vec<String> = strings(project, "additionalFolders")
                .into_iter()
                .filter(|folder| !folder_inside(&main, folder))
                .collect();
            change.insert("mainFolder".into(), json!(main));
            change.insert("additionalFolders".into(), json!(kept));
        }
        let level = input["accessLevel"].as_str();
        let access = level.filter(|level| *level != project["accessLevel"].as_str().unwrap_or("")).map(access_for);
        Ok(json!({ "change": change, "agentAccess": access }))
    }

    /// `archive` and `restore`: `None` when the project is already in that state.
    pub fn plan_archive(&self, project: &Value, archive: bool, now_iso: &str) -> Value {
        let archived = !project["archivedAt"].is_null();
        if archived == archive {
            return json!({ "change": null });
        }
        json!({ "change": { "archivedAt": if archive { json!(now_iso) } else { Value::Null } } })
    }

    /// `delete`: `created_agent_ids` are the agents that exist because of this project (`agent.projectId`). The host
    /// removes the record, forgets the chats of `forgetChatsOf`, and runs the agent effects.
    pub fn plan_delete(&self, project: &Value, created_agent_ids: &[String]) -> Value {
        let agent_ids = strings(project, "agentIds");
        let effects: Vec<Value> = agent_ids
            .iter()
            .map(|id| {
                if created_agent_ids.contains(id) {
                    json!({ "kind": "deleteAgent", "agentId": id })
                } else {
                    json!({ "kind": "setAccess", "agentId": id, "access": "workspace" })
                }
            })
            .collect();
        let notify: Vec<&String> = agent_ids.iter().filter(|id| !created_agent_ids.contains(id)).collect();
        json!({ "effects": effects, "forgetChatsOf": agent_ids, "notifyAgents": notify })
    }

    /// `addFolder` / `removeFolder`: the `ProjectFolderChange` without its `detail`, and the change for the record.
    pub fn plan_folder(&self, project: &Value, add: bool, path: &str) -> Planned<Value> {
        if !add {
            return Ok(plan_remove_folder(project, path));
        }
        active(project)?;
        let path = match self.check(path) {
            Checked::Chosen(path) => path,
            Checked::Refused { path, refusal } => {
                return Ok(json!({ "outcome": "refused", "path": path, "refusal": refusal, "change": null }));
            }
        };
        let main = text(project, "mainFolder");
        if let Some(covering) = project_folder_list(project).into_iter().find(|folder| folder_inside(folder, &path)) {
            return Ok(json!({ "outcome": "covered", "path": path, "folder": covering, "change": null }));
        }
        if folder_inside(&path, &main) {
            return Ok(json!({ "outcome": "refused", "path": path, "refusal": "contains-main", "change": null }));
        }
        let current = strings(project, "additionalFolders");
        let kept: Vec<String> = current.iter().filter(|folder| !folder_inside(&path, folder)).cloned().collect();
        if kept.len() >= FOLDER_LIMIT {
            return Ok(json!({ "outcome": "refused", "path": path, "refusal": "limit", "change": null }));
        }
        let replaced: Vec<&String> = current.iter().filter(|folder| !kept.contains(folder)).collect();
        let mut next = kept.clone();
        next.push(path.clone());
        Ok(json!({
            "outcome": "added", "path": path, "replaced": replaced, "change": { "additionalFolders": next },
        }))
    }

    /// `setAgentWorkspace`: the change for the record. `path` is `None` to go back to the main folder.
    pub fn plan_workspace(&self, project: &Value, agent_id: &str, path: Option<&str>) -> Planned<Value> {
        active(project)?;
        if !strings(project, "agentIds").iter().any(|id| id == agent_id) {
            return Err(ProjectFailure::new("error.project.agentNotFound"));
        }
        let mut chosen: Option<String> = None;
        if let Some(path) = path {
            let checked = self.checked_or_fail(path)?;
            if !project_folder_list(project).iter().any(|folder| folder_inside(folder, &checked)) {
                return Err(ProjectFailure::new("error.project.workspaceOutside"));
            }
            chosen = (checked != text(project, "mainFolder")).then_some(checked);
        }
        let mut workspaces = without_workspace(project, agent_id);
        if let (Some(folder), Some(map)) = (chosen, workspaces.as_object_mut()) {
            map.insert(agent_id.to_owned(), json!(folder));
        }
        Ok(json!({ "change": { "agentWorkspaces": workspaces } }))
    }

    /// `removeAgent`: `created_here` is `agent.projectId === project.id`.
    pub fn plan_remove_agent(&self, project: &Value, agent_id: &str, created_here: bool) -> Planned<Value> {
        let ids = strings(project, "agentIds");
        if !ids.iter().any(|id| id == agent_id) {
            return Err(ProjectFailure::new("error.project.agentNotFound"));
        }
        if ids.len() <= 1 {
            return Err(ProjectFailure::new("error.project.agentRequired"));
        }
        let rest: Vec<&String> = ids.iter().filter(|id| id.as_str() != agent_id).collect();
        let effect = if created_here {
            json!({ "kind": "deleteAgent", "agentId": agent_id })
        } else {
            json!({ "kind": "setAccess", "agentId": agent_id, "access": "workspace" })
        };
        let notify: Vec<&str> = rest.iter().map(|id| id.as_str()).chain((!created_here).then_some(agent_id)).collect();
        Ok(json!({
            "change": { "agentIds": rest, "agentWorkspaces": without_workspace(project, agent_id) },
            "effects": [effect],
            "forgetChatsOf": [agent_id],
            "notifyAgents": notify,
        }))
    }

    /// `addAgent`: move an existing agent into the project. `source` is the project the agent belongs to now.
    pub fn plan_add_agent(&self, project: &Value, source: Option<&Value>, agent_id: &str) -> Planned<Value> {
        active(project)?;
        let ids = strings(project, "agentIds");
        if ids.iter().any(|id| id == agent_id) {
            return Ok(json!({ "already": true }));
        }
        if ids.len() >= AGENT_LIMIT {
            return Err(ProjectFailure::limit("error.project.agentLimit", AGENT_LIMIT));
        }
        let mut source_change = Value::Null;
        if let Some(source) = source {
            let source_ids = strings(source, "agentIds");
            if source_ids.len() <= 1 {
                return Err(ProjectFailure::new("error.project.agentRequired"));
            }
            let rest: Vec<&String> = source_ids.iter().filter(|id| id.as_str() != agent_id).collect();
            source_change = json!({
                "projectId": source["id"],
                "change": { "agentIds": rest, "agentWorkspaces": without_workspace(source, agent_id) },
            });
        }
        let mut next = ids;
        next.push(agent_id.to_owned());
        Ok(json!({
            "already": false,
            "change": { "agentIds": next },
            "sourceChange": source_change,
            "effects": [{ "kind": "setAccess", "agentId": agent_id, "access": access_for(project["accessLevel"].as_str().unwrap_or("")) }],
        }))
    }
}

/// `plan_folder` for a removal: the main folder stays; a folder that is not listed is already removed.
fn plan_remove_folder(project: &Value, path: &str) -> Value {
    if path == text(project, "mainFolder") {
        return json!({ "outcome": "refused", "path": path, "refusal": "main", "change": null });
    }
    let current = strings(project, "additionalFolders");
    if !current.iter().any(|folder| folder == path) {
        return json!({ "outcome": "removed", "path": path, "change": null });
    }
    let kept: Vec<&String> = current.iter().filter(|folder| folder.as_str() != path).collect();
    json!({ "outcome": "removed", "path": path, "change": { "additionalFolders": kept } })
}

/// The agent the host makes for an input (`#addAgent`): trimmed name and role, the runtime of the input or the project,
/// the access the project level gives, and the instructions to write when they have text.
fn agent_seed(project: &Value, input: &Value) -> Value {
    let runtime = input.get("runtime").filter(|runtime| !runtime.is_null()).or_else(|| project.get("defaultRuntime"));
    let instructions = input["instructions"].as_str().filter(|text| !js_trim(text).is_empty());
    json!({
        "projectId": project["id"],
        "name": js_trim(input["name"].as_str().unwrap_or("")),
        "role": js_trim(input["role"].as_str().unwrap_or("")),
        "runtime": runtime.cloned().unwrap_or(Value::Null),
        "access": access_for(project["accessLevel"].as_str().unwrap_or("")),
        "instructions": instructions,
    })
}

// ---- the real disk ----

/// The disk of this computer. `user_data` is the app data folder and `shared_root` the shared folder of the agents.
pub struct DiskFolders {
    user_data: String,
    codebot: String,
    roots: Vec<String>,
}

/// The root of a path as `path.parse(path).root` gives it, for the forms every platform can name: `/`, `C:` and `C:\`,
/// and a `\\server\share\` share.
pub fn path_root(path: &str) -> String {
    let bytes = path.as_bytes();
    let separator = |b: u8| b == b'/' || b == b'\\';
    if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
        return if bytes.get(2).copied().is_some_and(separator) { path[..3].to_owned() } else { path[..2].to_owned() };
    }
    if bytes.len() >= 2 && separator(bytes[0]) && separator(bytes[1]) {
        let rest = &path[2..];
        let mut parts = rest.splitn(3, ['/', '\\']);
        if let (Some(server), Some(share)) = (parts.next(), parts.next())
            && !server.is_empty()
            && !share.is_empty()
        {
            // `\\server\share`, with the separator after it when there is one.
            let end = 2 + server.len() + 1 + share.len();
            let closed = bytes.get(end).copied().is_some_and(separator);
            return path[..end + usize::from(closed)].to_owned();
        }
    }
    if bytes.first().copied().is_some_and(|b| b == b'/' || (cfg!(windows) && b == b'\\')) {
        return path[..1].to_owned();
    }
    String::new()
}

/// The path without the `\\?\` prefix `canonicalize` writes on Windows.
pub fn strip_verbatim(path: &str) -> String {
    if let Some(rest) = path.strip_prefix(r"\\?\UNC\") {
        return format!(r"\\{rest}");
    }
    match path.strip_prefix(r"\\?\") {
        Some(rest) if rest.as_bytes().get(1) == Some(&b':') => rest.to_owned(),
        _ => path.to_owned(),
    }
}

impl DiskFolders {
    pub fn new(user_data: &str, shared_root: &str) -> Self {
        let mut folders = Self { user_data: String::new(), codebot: String::new(), roots: Vec::new() };
        let parent = Path::new(shared_root)
            .parent()
            .map_or_else(|| shared_root.to_owned(), |p| p.to_string_lossy().into_owned());
        folders.codebot = folders.real_path(&parent);
        folders.user_data = folders.real_path(user_data);
        folders
    }

    /// More roots that no project folder may hold (`isProtectedFolder(path, roots, ...)`).
    pub fn with_roots(mut self, roots: Vec<String>) -> Self {
        self.roots = roots;
        self
    }
}

impl FolderSystem for DiskFolders {
    fn is_directory(&self, path: &str) -> bool {
        std::fs::metadata(path).is_ok_and(|meta| meta.is_dir())
    }

    fn real_path(&self, path: &str) -> String {
        std::fs::canonicalize(path).map_or_else(|_| path.to_owned(), |real| strip_verbatim(&real.to_string_lossy()))
    }

    /// `isProtectedFolder`: a disk root, the app data, the codebot folder, or a folder that holds one of them.
    fn is_protected(&self, path: &str) -> bool {
        path_root(path) == path
            || folder_inside(&self.user_data, path)
            || folder_inside(&self.codebot, path)
            || [&self.codebot, &self.user_data].into_iter().chain(&self.roots).any(|root| folder_inside(path, root))
    }
}
