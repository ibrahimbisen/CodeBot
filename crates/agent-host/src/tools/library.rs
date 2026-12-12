//! The Library folders of an agent (`library-folder-tools.ts`): the folder of `attach_files_to_response`,
//! `list_library_folders` and `organize_library`. The folders are the app's (`storage:get-library-folders`,
//! `storage:change-library-folders`); an agent sees and changes only its own folders.
use super::host_env::HostEnv;
use codebot_runtime::tools::{tool_failure, tool_result};
use serde_json::{Map, Value, json};

const LEVELS: usize = 5;
const NAME: usize = 80;
const LISTED_FILES: usize = 200;

fn text<'a>(value: &'a Value, key: &str) -> &'a str {
    value.get(key).and_then(Value::as_str).unwrap_or_default()
}

/// `folderPathNames(path)`.
fn folder_path_names(path: &str) -> Result<Vec<String>, String> {
    let names: Vec<String> = path.split('/').map(|name| name.trim().to_string()).filter(|name| !name.is_empty()).collect();
    if names.is_empty() {
        return Err("folder must name a Library folder, such as \"Reports/2026\".".to_string());
    }
    if names.len() > LEVELS {
        return Err(format!("A Library folder path has at most {LEVELS} levels."));
    }
    if names.iter().any(|name| name.encode_utf16().count() > NAME) {
        return Err(format!("A Library folder name has at most {NAME} characters."));
    }
    Ok(names)
}

async fn snapshot(env: &HostEnv) -> Result<Value, String> {
    super::app::call_local(env.host(), "storage:get-library-folders", Value::Null).await
}

async fn change(env: &HostEnv, action: Value) -> Result<Value, String> {
    super::app::call_local(env.host(), "storage:change-library-folders", action).await
}

fn own_folders(snapshot: &Value, agent_id: &str) -> Vec<Value> {
    snapshot
        .get("folders")
        .and_then(Value::as_array)
        .map(|folders| folders.iter().filter(|folder| text(folder, "agentId") == agent_id).cloned().collect())
        .unwrap_or_default()
}

fn parent_of(folder: &Value) -> Option<&str> {
    folder.get("parentId").and_then(Value::as_str)
}

fn find_child<'a>(own: &'a [Value], parent: Option<&str>, name: &str) -> Option<&'a Value> {
    let wanted = name.to_lowercase();
    own.iter().find(|folder| parent_of(folder) == parent && text(folder, "name").to_lowercase() == wanted)
}

/// The folder path of a folder (`Reports/2026`).
fn path_text(own: &[Value], folder_id: &str) -> String {
    let mut names = Vec::new();
    let mut current = own.iter().find(|folder| text(folder, "id") == folder_id);
    while let Some(folder) = current {
        names.push(text(folder, "name").to_string());
        current = parent_of(folder).and_then(|parent| own.iter().find(|folder| text(folder, "id") == parent));
        if names.len() > LEVELS + 1 {
            break;
        }
    }
    names.reverse();
    names.join("/")
}

/// `ownFolder(own, path)`.
fn own_folder<'a>(own: &'a [Value], path: &str) -> Result<&'a Value, String> {
    let mut found: Option<&Value> = None;
    for name in folder_path_names(path)? {
        let parent = found.map(|folder| text(folder, "id"));
        found = find_child(own, parent, &name);
        if found.is_none() {
            break;
        }
    }
    found.ok_or_else(|| {
        format!("You have no Library folder \"{path}\". Call list_library_folders with no folder to see your folders.")
    })
}

/// `store.placeInPath(agentId, names, fileIds)`: the folders of the path are made when missing, then the files go in.
async fn place_in_path(env: &HostEnv, agent_id: &str, names: &[String], file_ids: &[String]) -> Result<(String, bool), String> {
    let mut current = snapshot(env).await?;
    let mut parent: Option<String> = None;
    let mut created = false;
    for name in names {
        let own = own_folders(&current, agent_id);
        if let Some(found) = find_child(&own, parent.as_deref(), name) {
            parent = Some(text(found, "id").to_string());
            continue;
        }
        let id = uuid::Uuid::new_v4().to_string();
        let mut action = json!({ "type": "create", "id": id, "agentId": agent_id, "name": name });
        if let Some(parent) = &parent {
            action["parentId"] = json!(parent);
        }
        current = change(env, action).await?;
        parent = Some(id);
        created = true;
    }
    let folder_id = parent.unwrap_or_default();
    if !file_ids.is_empty() {
        current = change(env, json!({ "type": "place", "fileIds": file_ids, "folderId": folder_id })).await?;
    }
    Ok((path_text(&own_folders(&current, agent_id), &folder_id), created))
}

/// `placeInLibraryFolder(store, agentId, folder, fileIds)`: `{ path, created }` or `{ placed: false, reason }`.
pub async fn place_in_folder(env: &HostEnv, agent_id: &str, folder: &str, file_ids: &[String]) -> Value {
    let not_placed = |reason: String| json!({ "placed": false, "reason": reason });
    if !super::app::has(env.host(), "storage:change-library-folders") {
        return not_placed("Library folders are not available on this CodeBot.".to_string());
    }
    let names = match folder_path_names(folder) {
        Ok(names) => names,
        Err(reason) => return not_placed(reason),
    };
    match place_in_path(env, agent_id, &names, file_ids).await {
        Ok((path, created)) => json!({ "path": path, "created": created }),
        Err(reason) => not_placed(reason),
    }
}

fn stored_files(env: &HostEnv) -> Vec<Value> {
    env.host().mailbox().with(|mailbox| mailbox.list_stored_files())
}

fn listed(file: &Value, path: &str) -> Value {
    json!({ "id": file.pointer("/attachment/id"), "name": file.pointer("/attachment/name"), "path": path })
}

fn file_id(file: &Value) -> &str {
    file.pointer("/attachment/id").and_then(Value::as_str).unwrap_or_default()
}

/// `list_library_folders`: the agent's folders with their files, and its files in no folder.
pub async fn list(env: &HostEnv, agent_id: &str, arguments: &Value) -> Value {
    if arguments.get("folder").is_some_and(|folder| !folder.is_string()) {
        return tool_failure("folder must be a string.");
    }
    let folder = arguments.get("folder").and_then(Value::as_str).unwrap_or_default().to_string();
    if !super::app::has(env.host(), "storage:get-library-folders") {
        return tool_failure("Library folders are not available on this CodeBot.");
    }
    let current = match snapshot(env).await {
        Ok(current) => current,
        Err(error) => return tool_failure(&error),
    };
    let own = own_folders(&current, agent_id);
    let placement = current.get("placement").and_then(Value::as_object).cloned().unwrap_or_default();
    let files: Vec<Value> = stored_files(env)
        .into_iter()
        .filter(|file| file.get("agentId").and_then(Value::as_str) == Some(agent_id))
        .collect();
    let branch: Option<Vec<String>> = if folder.split('/').all(|name| name.trim().is_empty()) {
        None
    } else {
        match own_folder(&own, &folder) {
            Ok(root) => {
                let mut ids = vec![text(root, "id").to_string()];
                let mut index = 0;
                while index < ids.len() {
                    let parent = ids[index].clone();
                    ids.extend(own.iter().filter(|f| parent_of(f) == Some(parent.as_str())).map(|f| text(f, "id").to_string()));
                    index += 1;
                }
                Some(ids)
            }
            Err(error) => return tool_failure(&error),
        }
    };
    let mut truncated = false;
    let mut shown = 0usize;
    let mut folders_out = Vec::new();
    for entry in &own {
        let id = text(entry, "id");
        if branch.as_ref().is_some_and(|ids| !ids.iter().any(|kept| kept == id)) {
            continue;
        }
        let path = path_text(&own, id);
        let inside: Vec<&Value> =
            files.iter().filter(|file| placement.get(file_id(file)).and_then(Value::as_str) == Some(id)).collect();
        let mut listed_files = Vec::new();
        for file in &inside {
            if shown >= LISTED_FILES {
                truncated = true;
                break;
            }
            listed_files.push(listed(file, &path));
            shown += 1;
        }
        folders_out.push(json!({ "path": path, "fileCount": inside.len(), "files": listed_files }));
    }
    let mut out = Map::new();
    out.insert("folders".into(), Value::Array(folders_out));
    if branch.is_none() {
        let unfiled: Vec<&Value> = files
            .iter()
            .filter(|file| {
                placement
                    .get(file_id(file))
                    .and_then(Value::as_str)
                    .is_none_or(|folder| !own.iter().any(|f| text(f, "id") == folder))
            })
            .collect();
        let mut listed_files = Vec::new();
        for file in &unfiled {
            if shown >= LISTED_FILES {
                truncated = true;
                break;
            }
            listed_files.push(listed(file, ""));
            shown += 1;
        }
        out.insert("unfiled".into(), json!({ "fileCount": unfiled.len(), "files": listed_files }));
    }
    out.insert("truncated".into(), json!(truncated));
    tool_result(&Value::Object(out))
}

fn optional_path(path: Option<&str>) -> Result<Option<Vec<String>>, String> {
    match path {
        None => Ok(None),
        Some(path) if path.split('/').all(|name| name.trim().is_empty()) => Ok(None),
        Some(path) => folder_path_names(path).map(Some),
    }
}

/// `organize_library`: create, rename, move or delete one of the agent's folders, or place files.
pub async fn organize(env: &HostEnv, agent_id: &str, arguments: &Value) -> Value {
    match organize_inner(env, agent_id, arguments).await {
        Ok(value) => tool_result(&value),
        Err(error) => tool_failure(&error),
    }
}

async fn organize_inner(env: &HostEnv, agent_id: &str, arguments: &Value) -> Result<Value, String> {
    if !super::app::has(env.host(), "storage:change-library-folders") {
        return Err("Library folders are not available on this CodeBot.".to_string());
    }
    let Some(args) = arguments.as_object() else { return Err("Give the action and its folder.".to_string()) };
    for key in args.keys() {
        if !["action", "folder", "name", "to", "files"].contains(&key.as_str()) {
            return Err(format!("Unrecognized key: \"{key}\". Correct the arguments and retry."));
        }
    }
    let action = args.get("action").and_then(Value::as_str).unwrap_or_default();
    let folder = args.get("folder").and_then(Value::as_str);
    let to = args.get("to").and_then(Value::as_str);
    let files: Vec<String> =
        args.get("files").and_then(Value::as_array).map(|files| files.iter().filter_map(Value::as_str).map(str::to_string).collect()).unwrap_or_default();
    let current = snapshot(env).await?;
    let own = own_folders(&current, agent_id);
    match action {
        "create" => {
            let names = folder_path_names(folder.unwrap_or_default())?;
            let (path, created) = place_in_path(env, agent_id, &names, &files).await?;
            Ok(json!({ "folder": path, "created": created, "filesPlaced": files.len() }))
        }
        "rename" => {
            let found = own_folder(&own, folder.unwrap_or_default())?;
            let name = args.get("name").and_then(Value::as_str).map(str::trim).filter(|name| !name.is_empty());
            let Some(name) = name else { return Err("Give the new name in name.".to_string()) };
            let was = path_text(&own, text(found, "id"));
            let next = change(env, json!({ "type": "rename", "folderId": found["id"], "name": name })).await?;
            Ok(json!({ "folder": path_text(&own_folders(&next, agent_id), text(found, "id")), "was": was }))
        }
        "move" => {
            let found = own_folder(&own, folder.unwrap_or_default())?;
            let parent = match optional_path(to)? {
                None => Value::Null,
                Some(_) => own_folder(&own, to.unwrap_or_default())?["id"].clone(),
            };
            let was = path_text(&own, text(found, "id"));
            let next =
                change(env, json!({ "type": "move", "folderId": found["id"], "parentId": parent, "beforeFolderId": null })).await?;
            Ok(json!({ "folder": path_text(&own_folders(&next, agent_id), text(found, "id")), "was": was }))
        }
        "delete" => {
            let found = own_folder(&own, folder.unwrap_or_default())?;
            let id = text(found, "id").to_string();
            let mut branch = vec![id.clone()];
            let mut index = 0;
            while index < branch.len() {
                let parent = branch[index].clone();
                branch.extend(own.iter().filter(|f| parent_of(f) == Some(parent.as_str())).map(|f| text(f, "id").to_string()));
                index += 1;
            }
            let placement = current.get("placement").and_then(Value::as_object).cloned().unwrap_or_default();
            let unfiled =
                placement.values().filter(|folder| folder.as_str().is_some_and(|folder| branch.iter().any(|b| b == folder))).count();
            let path = path_text(&own, &id);
            change(env, json!({ "type": "delete", "folderId": id })).await?;
            Ok(json!({ "deleted": path, "foldersDeleted": branch.len(), "filesInNoFolder": unfiled }))
        }
        "place" => {
            if files.is_empty() {
                return Err("Give the file ids in files.".to_string());
            }
            let target = match optional_path(to.or(folder))? {
                None => None,
                Some(_) => Some(own_folder(&own, to.or(folder).unwrap_or_default())?.clone()),
            };
            change(env, json!({ "type": "place", "fileIds": files, "folderId": target.as_ref().map(|t| t["id"].clone()) }))
                .await?;
            Ok(json!({
                "to": target.as_ref().map(|t| path_text(&own, text(t, "id"))),
                "filesPlaced": files.len(),
            }))
        }
        _ => Err("action must be one of: create, rename, move, delete, place.".to_string()),
    }
}
