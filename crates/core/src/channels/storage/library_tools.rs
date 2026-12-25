//! The Library of an agent for its tools: `src/backend/agent/library-folder-tools.ts` (`placeInLibraryFolder`,
//! `listLibraryFolders`, `organizeLibrary`). An agent sees and changes only its own folders and files, and the files
//! that workflows made.
use super::library::{Action, Context, Folder, MAX_LEVELS, MAX_NAME, Reason, Snapshot, branch, js_trim, path, utf16_len};
use super::library_service::{Known, Service, Stamp};
use crate::agent_groups::Failure;
use codebot_agent_host::providers::BoxFuture;
use codebot_agent_host::tools::library::AgentLibrary;
use serde_json::{Map, Value, json};
use std::collections::{HashMap, HashSet};
use std::sync::Arc;

const LISTED_FILES: usize = 200;
const NOT_SAVED: &str = "CodeBot could not save the Library folders.";

pub struct AgentTools(pub Arc<Service>);

impl AgentLibrary for AgentTools {
    fn place(&self, agent_id: &str, folder: &str, file_ids: &[String]) -> BoxFuture<Value> {
        let placed = place(&self.0, agent_id, folder, file_ids);
        Box::pin(async move { placed })
    }

    fn list(&self, agent_id: &str, folder: Option<&str>, stored: Vec<Value>) -> BoxFuture<Result<Value, String>> {
        let (service, agent_id, folder) = (Arc::clone(&self.0), agent_id.to_owned(), folder.map(str::to_owned));
        Box::pin(async move {
            let known = service.known_files(&stamps(&stored)).await.map_err(|failure| reason(&failure))?;
            let snapshot = service.snapshot().map_err(|failure| reason(&failure))?;
            list(&snapshot, &stored, &known, &agent_id, folder.as_deref())
        })
    }

    fn organize(&self, agent_id: &str, arguments: Value, stored: Vec<Value>) -> BoxFuture<Result<Value, String>> {
        let (service, agent_id) = (Arc::clone(&self.0), agent_id.to_owned());
        Box::pin(async move { organize(&service, &agent_id, &arguments, &stored).await })
    }
}

/// `refusalReason(cause)`.
fn reason(failure: &Failure) -> String {
    let refused = Reason::all().iter().any(|reason| reason.text() == failure.message);
    if refused { failure.message.clone() } else { NOT_SAVED.to_owned() }
}

fn field<'a>(value: &'a Value, key: &str) -> Option<&'a str> {
    value.get(key).and_then(Value::as_str)
}

fn file_id(stored: &Value) -> &str {
    stored.pointer("/attachment/id").and_then(Value::as_str).unwrap_or_default()
}

fn stored_at(stored: &Value) -> Option<i64> {
    field(stored, "createdAt").and_then(codebot_db::schema::parse_iso_millis)
}

/// The files that `libraryFileAgents` and `libraryFileWorkflows` ask for: the sent files, and the made files that have
/// no agent.
fn stamps(stored: &[Value]) -> Vec<Stamp> {
    stored
        .iter()
        .filter_map(|file| {
            let id = file_id(file).to_owned();
            match stored_at(file) {
                Some(at) => Some((id, Some(at))),
                None => (field(file, "source") == Some("generated") && field(file, "agentId").is_none()).then_some((id, None)),
            }
        })
        .collect()
}

fn path_text(folders: &[Folder], folder_id: &str) -> String {
    path(folders, Some(folder_id)).iter().map(|folder| folder.name.as_str()).collect::<Vec<_>>().join("/")
}

/// `folderPathNames(path)`.
fn path_names(path: &str) -> Result<Vec<String>, String> {
    let names: Vec<String> = path.split('/').map(js_trim).filter(|name| !name.is_empty()).map(str::to_owned).collect();
    if names.is_empty() {
        return Err("folder must name a Library folder, such as \"Reports/2026\".".to_owned());
    }
    if names.len() > MAX_LEVELS {
        return Err(format!("A Library folder path has at most {MAX_LEVELS} levels."));
    }
    if names.iter().any(|name| utf16_len(name) > MAX_NAME) {
        return Err(format!("A Library folder name has at most {MAX_NAME} characters."));
    }
    Ok(names)
}

/// `optionalPathNames(path)`.
fn optional_names(path: Option<&str>) -> Result<Option<Vec<String>>, String> {
    match path {
        Some(path) if !path.split('/').all(|name| js_trim(name).is_empty()) => path_names(path).map(Some),
        _ => Ok(None),
    }
}

fn child<'a>(own: &'a [Folder], parent: Option<&str>, name: &str) -> Option<&'a Folder> {
    let wanted = name.to_lowercase();
    own.iter().find(|folder| folder.parent_id.as_deref() == parent && folder.name.to_lowercase() == wanted)
}

/// `ownFolder(own, path)`.
fn own_folder<'a>(own: &'a [Folder], path: &str) -> Result<&'a Folder, String> {
    let mut found: Option<&Folder> = None;
    for name in path_names(path)? {
        found = child(own, found.map(|folder| folder.id.as_str()), &name);
        if found.is_none() {
            break;
        }
    }
    found.ok_or_else(|| format!("You have no Library folder \"{path}\". Call list_library_folders with no folder to see your folders."))
}

/// `libraryFolderTree(own, agentId, parentId)`: each folder before its subfolders.
fn tree<'a>(own: &'a [Folder], parent: Option<&str>, depth: usize, out: &mut Vec<&'a Folder>) {
    if depth >= MAX_LEVELS {
        return;
    }
    for folder in own.iter().filter(|folder| folder.parent_id.as_deref() == parent) {
        out.push(folder);
        tree(own, Some(&folder.id), depth + 1, out);
    }
}

fn own_folders(snapshot: &Snapshot, agent_id: &str) -> Vec<Folder> {
    snapshot.folders.iter().filter(|folder| folder.agent_id == agent_id).cloned().collect()
}

/// `placeInLibraryFolder(store, agentId, folder, fileIds)`.
fn place(service: &Service, agent_id: &str, folder: &str, file_ids: &[String]) -> Value {
    let agents = HashSet::from([agent_id.to_owned()]);
    let file_agent = |id: &str| file_ids.iter().any(|file| file == id).then(|| Some(agent_id.to_owned()));
    let placed = path_names(folder).and_then(|names| {
        let context = Context { agent_ids: &agents, file_agent: &file_agent };
        service.place_in_path(agent_id, &names, file_ids, &context).map_err(|failure| reason(&failure))
    });
    match placed {
        Ok(placed) => json!({ "path": placed.path_text(), "created": placed.created }),
        Err(reason) => json!({ "placed": false, "reason": reason }),
    }
}

/// `listLibraryFolders(snapshot, storedFiles, fileAgents, fileWorkflows, agentId, folder)`.
fn list(snapshot: &Snapshot, stored: &[Value], known: &Known, agent_id: &str, folder: Option<&str>) -> Result<Value, String> {
    let own = own_folders(snapshot, agent_id);
    let top = folder.map(|path| own_folder(&own, path)).transpose()?;
    let mut shown: Vec<&Folder> = top.into_iter().collect();
    tree(&own, top.map(|folder| folder.id.as_str()), 0, &mut shown);

    let mut by_folder: HashMap<&str, Vec<Value>> = HashMap::new();
    let mut unfiled: Vec<Value> = Vec::new();
    let mut by_workflow: Vec<(&Value, Vec<Value>)> = Vec::new();
    let mut seen = HashSet::new();
    for stored in stored {
        let id = file_id(stored);
        if !seen.insert(id) {
            continue;
        }
        let file = json!({ "id": id, "name": stored.pointer("/attachment/name"), "path": stored.get("path") });
        match snapshot.placement.get(id) {
            Some(folder_id) if own.iter().any(|folder| folder.id == *folder_id) => {
                by_folder.entry(folder_id).or_default().push(file);
            }
            Some(_) => {}
            None if known.agents.get(id).is_some_and(|agent| agent.as_deref() == Some(agent_id)) => unfiled.push(file),
            None => {
                let Some(workflow) = known.workflows.get(id) else { continue };
                match by_workflow.iter_mut().find(|(group, _)| group.get("id") == workflow.get("id")) {
                    Some((_, files)) => files.push(file),
                    None => by_workflow.push((workflow, vec![file])),
                }
            }
        }
    }

    let mut room = LISTED_FILES;
    let mut truncated = false;
    let mut take = |all: Vec<Value>| -> (usize, Vec<Value>) {
        let count = all.len();
        let files: Vec<Value> = all.into_iter().take(room).collect();
        room -= files.len();
        truncated |= files.len() < count;
        (count, files)
    };
    let mut folders = Vec::new();
    for folder in shown {
        let (count, files) = take(by_folder.remove(folder.id.as_str()).unwrap_or_default());
        folders.push(json!({ "path": path_text(&own, &folder.id), "fileCount": count, "files": files }));
    }
    let mut out = Map::new();
    out.insert("folders".into(), Value::Array(folders));
    if top.is_none() {
        let (count, files) = take(unfiled);
        out.insert("unfiled".into(), json!({ "fileCount": count, "files": files }));
        let mut groups = Vec::new();
        for (workflow, files) in by_workflow {
            let (count, files) = take(files);
            groups.push(json!({
                "workflow": workflow.get("name"),
                "workflowFolder": workflow.pointer("/folder/name").cloned().unwrap_or(Value::Null),
                "fileCount": count,
                "files": files,
            }));
        }
        if !groups.is_empty() {
            out.insert("workflowFiles".into(), Value::Array(groups));
        }
    }
    out.insert("truncated".into(), json!(truncated));
    Ok(Value::Object(out))
}

struct Request<'a> {
    action: &'a str,
    arguments: &'a Value,
}

impl<'a> Request<'a> {
    fn text(&self, key: &str) -> Option<&'a str> {
        field(self.arguments, key)
    }

    fn required(&self, key: &str) -> Result<&'a str, String> {
        self.text(key).ok_or_else(|| format!("{} needs {key}.", self.action))
    }

    fn files(&self) -> Option<Vec<String>> {
        let files = self.arguments.get("files")?.as_array()?;
        let mut unique: Vec<String> = Vec::new();
        for file in files.iter().filter_map(Value::as_str) {
            if !unique.iter().any(|known| known == file) {
                unique.push(file.to_owned());
            }
        }
        Some(unique)
    }
}

/// `requireFreeName(parentId, name, folderId)`.
fn require_free_name(own: &[Folder], parent: Option<&str>, name: &str, folder_id: &str) -> Result<(), String> {
    let wanted = js_trim(name).to_lowercase();
    let taken = own.iter().find(|folder| {
        folder.id != folder_id && folder.parent_id.as_deref() == parent && folder.name.to_lowercase() == wanted
    });
    match taken {
        Some(taken) => Err(format!("You already have a Library folder \"{}\".", path_text(own, &taken.id))),
        None => Ok(()),
    }
}

/// `ownFiles()`: the files of the request, when the agent may move each of them, and the agent of each file.
async fn own_files(
    service: &Service,
    snapshot: &Snapshot,
    agent_id: &str,
    request: &Request<'_>,
    stored: &[Value],
) -> Result<(Vec<String>, Known), String> {
    let files = request.files().ok_or_else(|| format!("{} needs files.", request.action))?;
    if files.is_empty() {
        return Err(format!("{} needs at least one file id in files.", request.action));
    }
    let unknown = |file: &str| format!("No Library file has the id \"{file}\". list_library_folders gives the ids of your files.");
    let mut wanted = Vec::new();
    for file in &files {
        let found = stored.iter().find(|stored| file_id(stored) == file).ok_or_else(|| unknown(file))?;
        wanted.push((file.clone(), stored_at(found)));
    }
    let known = service.known_files(&wanted).await.map_err(|failure| reason(&failure))?;
    for file in &files {
        let agent = known.agents.get(file).ok_or_else(|| unknown(file))?;
        if agent.is_none() && known.workflows.contains_key(file) {
            let holder = snapshot.placement.get(file).and_then(|folder_id| snapshot.folders.iter().find(|folder| folder.id == *folder_id));
            if holder.is_some_and(|folder| folder.agent_id != agent_id) {
                return Err(format!("The file \"{file}\" is in a Library folder of another agent."));
            }
        } else if agent.as_deref() != Some(agent_id) {
            return Err(format!("The file \"{file}\" is not one of your Library files."));
        }
    }
    Ok((files, known))
}

/// `organizeLibrary(libraryFolders, agentId, args, storedFiles)`.
async fn organize(service: &Service, agent_id: &str, arguments: &Value, stored: &[Value]) -> Result<Value, String> {
    let request = Request { action: field(arguments, "action").unwrap_or_default(), arguments };
    let snapshot = service.snapshot().map_err(|failure| reason(&failure))?;
    let own = own_folders(&snapshot, agent_id);
    let agents = HashSet::from([agent_id.to_owned()]);
    let change = |action: Action, known: &Known| {
        let file_agent = |id: &str| known.agents.get(id).cloned();
        let context = Context { agent_ids: &agents, file_agent: &file_agent };
        service.mutate(&action, &context).map_err(|failure| reason(&failure))
    };
    match request.action {
        "create" | "place" => {
            let create = request.action == "create";
            let names = if create { Some(path_names(request.required("folder")?)?) } else { optional_names(request.text("to"))? };
            let (files, known) = if create && request.files().is_none() {
                (Vec::new(), Known::default())
            } else {
                own_files(service, &snapshot, agent_id, &request, stored).await?
            };
            let count = files.len();
            let Some(names) = names else {
                change(Action::Place { file_ids: files, folder_id: None }, &known)?;
                return Ok(json!({ "to": null, "filesPlaced": count }));
            };
            let file_agent = |id: &str| known.agents.get(id).cloned();
            let context = Context { agent_ids: &agents, file_agent: &file_agent };
            let placed = service.place_in_path(agent_id, &names, &files, &context).map_err(|failure| reason(&failure))?;
            Ok(if create {
                json!({ "folder": placed.path_text(), "created": placed.created, "filesPlaced": count })
            } else {
                json!({ "to": placed.path_text(), "filesPlaced": count })
            })
        }
        "rename" => {
            let folder = own_folder(&own, request.required("folder")?)?;
            let name = request.required("name")?;
            if name.contains('/') {
                return Err("A Library folder name cannot have a slash.".to_owned());
            }
            require_free_name(&own, folder.parent_id.as_deref(), name, &folder.id)?;
            let next = change(Action::Rename { folder_id: folder.id.clone(), name: name.to_owned() }, &Known::default())?;
            Ok(json!({ "folder": path_text(&next.folders, &folder.id), "was": path_text(&own, &folder.id) }))
        }
        "move" => {
            let folder = own_folder(&own, request.required("folder")?)?;
            let parent = match optional_names(request.text("to"))? {
                Some(_) => Some(own_folder(&own, request.required("to")?)?.id.clone()),
                None => None,
            };
            require_free_name(&own, parent.as_deref(), &folder.name, &folder.id)?;
            let moved = Action::Move { folder_id: folder.id.clone(), parent_id: parent, before_folder_id: None };
            let next = change(moved, &Known::default())?;
            Ok(json!({ "folder": path_text(&next.folders, &folder.id), "was": path_text(&own, &folder.id) }))
        }
        _ => {
            let folder = own_folder(&own, request.required("folder")?)?;
            let gone = branch(&own, &folder.id);
            let unfiled = snapshot.placement.values().filter(|folder_id| gone.contains(*folder_id)).count();
            change(Action::Delete { folder_id: folder.id.clone() }, &Known::default())?;
            Ok(json!({ "deleted": path_text(&own, &folder.id), "foldersDeleted": gone.len(), "filesInNoFolder": unfiled }))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::library::Store;
    use super::super::usage;
    use super::*;
    use async_trait::async_trait;
    use codebot_app_services::{AgentService, AppServices, ServiceError};
    use std::sync::atomic::{AtomicUsize, Ordering};

    /// The TypeScript run: `crates/core/tests/ts/record-library-tools.ts`.
    struct Agents {
        recorded: Value,
        events: AtomicUsize,
    }

    #[async_trait]
    impl AgentService for Agents {
        async fn list_agents(&self) -> Result<Vec<Value>, ServiceError> {
            Ok(vec![json!({ "id": "a1" }), json!({ "id": "a2" })])
        }
        async fn list_stored_files(&self) -> Result<Vec<Value>, ServiceError> {
            Ok(self.recorded["stored"].as_array().cloned().unwrap_or_default())
        }
        async fn storage_workflow_files(&self) -> Result<Vec<Value>, ServiceError> {
            Ok(self.recorded["workflowFiles"].as_array().cloned().unwrap_or_default())
        }
        fn emit_event(&self, event: Value, _member_id: Option<&str>) -> bool {
            assert_eq!(event["type"], "library-folders-changed");
            self.events.fetch_add(1, Ordering::Relaxed);
            true
        }
    }

    #[tokio::test]
    async fn the_library_tools_answer_as_the_typescript_ones() {
        let recorded: Value = serde_json::from_str(include_str!("../../../tests/fixtures/library-tools.json")).unwrap();
        let folder = tempfile::tempdir().unwrap();
        let agents = Arc::new(Agents { recorded: recorded.clone(), events: AtomicUsize::new(0) });
        let services = AppServices::not_ready();
        services.install_agents(Arc::<Agents>::clone(&agents));
        let roots = usage::Roots {
            database: folder.path().join("codebot.db"),
            downloads: folder.path().join("downloads"),
            caches: Vec::new(),
            logs: Vec::new(),
            runtimes: None,
            data: folder.path().to_path_buf(),
        };
        let db = Arc::new(|method: &str, _params: Value| {
            Ok(match method {
                "db:threads.storage.placementPage" => json!({ "placements": [], "nextId": null }),
                _ => json!([]),
            })
        });
        let usage = Arc::new(usage::Service::new(usage::Sources { roots, db, services: services.clone() }, HashSet::new));
        let tools = AgentTools(Arc::new(Service::new(Arc::new(Store::new(folder.path())), usage, services)));
        let stored = recorded["stored"].as_array().unwrap();
        for step in recorded["steps"].as_array().unwrap() {
            let (agent, arguments) = (step["agentId"].as_str().unwrap(), &step["arguments"]);
            let answer = match step["tool"].as_str().unwrap() {
                "list" => tools.list(agent, field(arguments, "folder"), stored.clone()).await,
                "organize" => tools.organize(agent, arguments.clone(), stored.clone()).await,
                _ => {
                    let files: Vec<String> = serde_json::from_value(arguments["files"].clone()).unwrap();
                    Ok(tools.place(agent, field(arguments, "folder").unwrap(), &files).await)
                }
            };
            match answer {
                Ok(value) => assert_eq!(step["ok"], value, "{step}"),
                Err(error) => assert_eq!(step["error"], json!(error), "{step}"),
            }
        }
        assert_eq!(agents.events.load(Ordering::Relaxed), 9);
    }
}
