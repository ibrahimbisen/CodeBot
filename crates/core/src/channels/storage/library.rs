//! The Library folders: `packages/contracts/src/ipc-library-folders.ts` (the rules, the parsers and the decoder),
//! `src/backend/library-folders-store.ts` (the file `codebot-library-folders-v1.json`) of the TypeScript app.
//! The service on top (`src/main/library-folders-service.ts`) is in `super::library_service`.
use crate::agent_groups::Failure;
use codebot_agent_host::files::{make_private_folder, read_versioned, write_file_atomically};
use serde_json::{Map, Value, json};
use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, PoisonError};

/// `LIBRARY_FOLDERS_FILE`.
pub const FILE: &str = "codebot-library-folders-v1.json";
/// `LIBRARY_FOLDER_LIMITS`.
pub const MAX_FOLDERS: usize = 500;
pub const MAX_NAME: usize = 80;
pub const MAX_LEVELS: usize = 5;
pub const MAX_PLACEMENTS: usize = 20_000;
pub const MAX_FILES: usize = 2_000;
const IDENTIFIER: usize = 128;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Folder {
    pub id: String,
    pub agent_id: String,
    pub name: String,
    pub parent_id: Option<String>,
}

impl Folder {
    fn to_value(&self) -> Value {
        let mut folder = json!({ "id": self.id, "agentId": self.agent_id, "name": self.name });
        if let Some(parent) = &self.parent_id {
            folder["parentId"] = json!(parent);
        }
        folder
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Snapshot {
    pub revision: u64,
    pub folders: Vec<Folder>,
    pub placement: BTreeMap<String, String>,
}

impl Snapshot {
    pub fn to_value(&self) -> Value {
        json!({
            "revision": self.revision,
            "folders": self.folders.iter().map(Folder::to_value).collect::<Vec<_>>(),
            "placement": self.placement,
        })
    }
}

/// `LibraryFolderRefusalReason`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Reason {
    Name,
    FolderLimit,
    FileLimit,
    TooDeep,
    UnknownAgent,
    UnknownFolder,
    UnknownFile,
    OtherAgent,
    TakenId,
    IntoItself,
}

impl Reason {
    /// Every reason.
    pub fn all() -> [Reason; 10] {
        [
            Reason::Name,
            Reason::FolderLimit,
            Reason::FileLimit,
            Reason::TooDeep,
            Reason::UnknownAgent,
            Reason::UnknownFolder,
            Reason::UnknownFile,
            Reason::OtherAgent,
            Reason::TakenId,
            Reason::IntoItself,
        ]
    }

    /// `refusalText(reason)` of `LibraryFolderChangeRefused`.
    pub fn text(self) -> String {
        match self {
            Reason::Name => format!("A folder name must have 1 to {MAX_NAME} characters."),
            Reason::FolderLimit => format!("A server can have up to {MAX_FOLDERS} Library folders."),
            Reason::FileLimit => "Too many files are in Library folders.".to_owned(),
            Reason::TooDeep => format!("Library folders can go only {MAX_LEVELS} levels deep."),
            Reason::UnknownAgent => "Agent not found.".to_owned(),
            Reason::UnknownFolder => "The folder does not exist or is already deleted.".to_owned(),
            Reason::UnknownFile => "The file does not exist or is already deleted.".to_owned(),
            Reason::OtherAgent => "A file can go only into a folder of its agent.".to_owned(),
            Reason::IntoItself => "This folder cannot go there.".to_owned(),
            Reason::TakenId => "Invalid library folder.".to_owned(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Action {
    Create { id: String, agent_id: String, name: String, parent_id: Option<String>, file_ids: Option<Vec<String>> },
    Rename { folder_id: String, name: String },
    Delete { folder_id: String },
    Move { folder_id: String, parent_id: Option<String>, before_folder_id: Option<String> },
    Place { file_ids: Vec<String>, folder_id: Option<String> },
    Restore { folders: Vec<(u64, Folder)>, placement: BTreeMap<String, String> },
}

/// `LibraryFolderContext`: the agents that live, and the agent of a file (`None`: the file is unknown; `Some(None)`:
/// it has no agent).
pub struct Context<'a> {
    pub agent_ids: &'a HashSet<String>,
    pub file_agent: &'a dyn Fn(&str) -> Option<Option<String>>,
}

type Refused<T> = Result<T, Reason>;

/// JavaScript's `String.prototype.trim`.
pub fn js_trim(text: &str) -> &str {
    text.trim_matches(|c: char| {
        matches!(c, '\u{9}'..='\u{d}' | ' ' | '\u{a0}' | '\u{1680}' | '\u{2000}'..='\u{200a}' | '\u{2028}' | '\u{2029}' | '\u{202f}' | '\u{205f}' | '\u{3000}' | '\u{feff}')
    })
}

pub fn utf16_len(text: &str) -> usize {
    text.encode_utf16().count()
}

/// `libraryFolderName`.
pub fn folder_name(name: &str) -> Refused<String> {
    let trimmed = js_trim(name);
    let length = utf16_len(trimmed);
    if length == 0 || length > MAX_NAME { Err(Reason::Name) } else { Ok(trimmed.to_owned()) }
}

/// `libraryFolderBranch`: the folder and everything below it.
pub fn branch(folders: &[Folder], folder_id: &str) -> HashSet<String> {
    let mut ids = HashSet::from([folder_id.to_owned()]);
    let mut grew = true;
    while grew {
        grew = false;
        for folder in folders {
            let Some(parent) = &folder.parent_id else { continue };
            if !ids.contains(parent) || ids.contains(&folder.id) {
                continue;
            }
            ids.insert(folder.id.clone());
            grew = true;
        }
    }
    ids
}

/// `libraryFolderPath`: the folders from the top down to `folder_id`.
pub fn path<'a>(folders: &'a [Folder], folder_id: Option<&str>) -> Vec<&'a Folder> {
    let mut by_id: HashMap<&str, &Folder> = HashMap::new();
    for folder in folders {
        by_id.insert(folder.id.as_str(), folder);
    }
    let mut found: Vec<&Folder> = Vec::new();
    let mut folder = folder_id.and_then(|id| by_id.get(id).copied());
    while let Some(current) = folder {
        if found.iter().any(|seen| seen.id == current.id) {
            break;
        }
        found.insert(0, current);
        folder = current.parent_id.as_deref().and_then(|id| by_id.get(id).copied());
    }
    found
}

/// `libraryFolderHeight`.
fn height(folders: &[Folder], folder_id: &str, seen: &mut HashSet<String>) -> usize {
    if !seen.insert(folder_id.to_owned()) {
        return 0;
    }
    let mut tallest = 0;
    for folder in folders {
        if folder.parent_id.as_deref() == Some(folder_id) {
            tallest = tallest.max(1 + height(folders, &folder.id, seen));
        }
    }
    tallest
}

/// `normalizeLibraryFolders`: one folder per id, parents of the same agent, at most five levels.
pub fn normalize(snapshot: Snapshot) -> Snapshot {
    let mut unique: Vec<&Folder> = Vec::new();
    let mut position: HashMap<&str, usize> = HashMap::new();
    for folder in &snapshot.folders {
        if !position.contains_key(folder.id.as_str()) {
            position.insert(folder.id.as_str(), unique.len());
            unique.push(folder);
        }
    }
    let mut children: HashMap<&str, Vec<&Folder>> = HashMap::new();
    let mut tops: Vec<&str> = Vec::new();
    for folder in &unique {
        let parent = folder.parent_id.as_deref().and_then(|id| position.get(id)).map(|index| unique[*index]);
        match parent {
            Some(parent) if parent.id != folder.id && parent.agent_id == folder.agent_id => {
                children.entry(parent.id.as_str()).or_default().push(folder);
            }
            _ => tops.push(folder.id.as_str()),
        }
    }
    let mut levels: HashMap<&str, usize> = HashMap::new();
    let mut parents: HashMap<&str, &str> = HashMap::new();
    fn descend_from<'a>(
        top: &'a str,
        children: &HashMap<&'a str, Vec<&'a Folder>>,
        levels: &mut HashMap<&'a str, usize>,
        parents: &mut HashMap<&'a str, &'a str>,
    ) {
        levels.insert(top, 1);
        let mut queue = VecDeque::from([top]);
        while let Some(id) = queue.pop_front() {
            let level = levels.get(id).copied().unwrap_or(1);
            if level >= MAX_LEVELS {
                continue;
            }
            for child in children.get(id).into_iter().flatten() {
                if levels.contains_key(child.id.as_str()) {
                    continue;
                }
                levels.insert(child.id.as_str(), level + 1);
                parents.insert(child.id.as_str(), id);
                queue.push_back(child.id.as_str());
            }
        }
    }
    for top in &tops {
        descend_from(top, &children, &mut levels, &mut parents);
    }
    for folder in &unique {
        if !levels.contains_key(folder.id.as_str()) {
            descend_from(folder.id.as_str(), &children, &mut levels, &mut parents);
        }
    }
    let folders = unique
        .iter()
        .map(|folder| Folder {
            id: folder.id.clone(),
            agent_id: folder.agent_id.clone(),
            name: folder.name.clone(),
            parent_id: parents.get(folder.id.as_str()).map(|parent| (*parent).to_owned()),
        })
        .collect();
    let placement = snapshot
        .placement
        .iter()
        .filter(|(_, folder_id)| position.contains_key(folder_id.as_str()))
        .map(|(file, folder)| (file.clone(), folder.clone()))
        .collect();
    Snapshot { revision: snapshot.revision, folders, placement }
}

fn require<'a>(snapshot: &'a Snapshot, folder_id: &str) -> Refused<&'a Folder> {
    snapshot.folders.iter().find(|folder| folder.id == folder_id).ok_or(Reason::UnknownFolder)
}

fn level(snapshot: &Snapshot, folder_id: &str) -> usize {
    path(&snapshot.folders, Some(folder_id)).len()
}

fn fits(agent_id: &Option<String>, folder: &Folder) -> bool {
    agent_id.as_ref().is_none_or(|agent| *agent == folder.agent_id)
}

/// `placed`: the placement with the files in `folder`.
fn placed(snapshot: &Snapshot, file_ids: &[String], folder: &Folder, context: &Context) -> Refused<BTreeMap<String, String>> {
    let mut placement = snapshot.placement.clone();
    let mut seen = HashSet::new();
    for file_id in file_ids {
        if !seen.insert(file_id.as_str()) {
            continue;
        }
        let agent = (context.file_agent)(file_id).ok_or(Reason::UnknownFile)?;
        if !fits(&agent, folder) {
            return Err(Reason::OtherAgent);
        }
        placement.insert(file_id.clone(), folder.id.clone());
    }
    if placement.len() > MAX_PLACEMENTS {
        return Err(Reason::FileLimit);
    }
    Ok(placement)
}

/// `applyLibraryFolderAction`: `None` is the same snapshot (nothing changes, nothing is written).
pub fn apply(current: &Snapshot, action: &Action, context: &Context) -> Refused<Option<Snapshot>> {
    let revision = current.revision + 1;
    match action {
        Action::Create { id, agent_id, name, parent_id, file_ids } => {
            if current.folders.len() >= MAX_FOLDERS {
                return Err(Reason::FolderLimit);
            }
            if !context.agent_ids.contains(agent_id) {
                return Err(Reason::UnknownAgent);
            }
            if current.folders.iter().any(|folder| folder.id == *id) {
                return Err(Reason::TakenId);
            }
            let name = folder_name(name)?;
            if let Some(parent) = parent_id {
                if require(current, parent)?.agent_id != *agent_id {
                    return Err(Reason::OtherAgent);
                }
                if level(current, parent) >= MAX_LEVELS {
                    return Err(Reason::TooDeep);
                }
            }
            let folder = Folder { id: id.clone(), agent_id: agent_id.clone(), name, parent_id: parent_id.clone() };
            let placement = match file_ids {
                Some(files) => placed(current, files, &folder, context)?,
                None => current.placement.clone(),
            };
            let mut folders = current.folders.clone();
            folders.push(folder);
            Ok(Some(Snapshot { revision, folders, placement }))
        }
        Action::Rename { folder_id, name } => {
            let folder = require(current, folder_id)?;
            let name = folder_name(name)?;
            if name == folder.name {
                return Ok(None);
            }
            let folders = current
                .folders
                .iter()
                .map(|candidate| if candidate.id == *folder_id { Folder { name: name.clone(), ..candidate.clone() } } else { candidate.clone() })
                .collect();
            Ok(Some(Snapshot { revision, folders, placement: current.placement.clone() }))
        }
        Action::Delete { folder_id } => {
            require(current, folder_id)?;
            let gone = branch(&current.folders, folder_id);
            Ok(Some(Snapshot {
                revision,
                folders: current.folders.iter().filter(|folder| !gone.contains(&folder.id)).cloned().collect(),
                placement: current.placement.iter().filter(|(_, folder)| !gone.contains(*folder)).map(|(k, v)| (k.clone(), v.clone())).collect(),
            }))
        }
        Action::Move { folder_id, parent_id, before_folder_id } => {
            let moved = require(current, folder_id)?;
            let below = branch(&current.folders, &moved.id);
            if let Some(parent) = parent_id {
                if below.contains(parent) {
                    return Err(Reason::IntoItself);
                }
                if require(current, parent)?.agent_id != moved.agent_id {
                    return Err(Reason::OtherAgent);
                }
                let levels = level(current, parent) + 1 + height(&current.folders, &moved.id, &mut HashSet::new());
                if levels > MAX_LEVELS {
                    return Err(Reason::TooDeep);
                }
            }
            if let Some(before_id) = before_folder_id.as_ref().filter(|before| **before != moved.id) {
                let before = require(current, before_id)?;
                if before.agent_id != moved.agent_id || before.parent_id != *parent_id {
                    return Err(Reason::UnknownFolder);
                }
            }
            let next = Folder { parent_id: parent_id.clone(), ..moved.clone() };
            let rest: Vec<Folder> = current.folders.iter().filter(|folder| folder.id != moved.id).cloned().collect();
            let at = before_folder_id.as_ref().and_then(|before| rest.iter().position(|folder| folder.id == *before));
            let mut folders = rest;
            match at {
                Some(at) => folders.insert(at, next),
                None => folders.push(next),
            }
            let same = moved.parent_id == *parent_id
                && folders.iter().enumerate().all(|(index, folder)| current.folders.get(index).is_some_and(|old| old.id == folder.id));
            if same { Ok(None) } else { Ok(Some(Snapshot { revision, folders, placement: current.placement.clone() })) }
        }
        Action::Place { file_ids, folder_id } => {
            if file_ids.len() > MAX_FILES {
                return Err(Reason::FileLimit);
            }
            let placement = match folder_id {
                None => {
                    let mut placement = current.placement.clone();
                    for file_id in file_ids {
                        placement.remove(file_id);
                    }
                    placement
                }
                Some(folder_id) => placed(current, file_ids, require(current, folder_id)?, context)?,
            };
            if placement == current.placement {
                Ok(None)
            } else {
                Ok(Some(Snapshot { revision, folders: current.folders.clone(), placement }))
            }
        }
        Action::Restore { folders: removed, placement: wanted } => {
            let mut folders = current.folders.clone();
            let mut ordered: Vec<&(u64, Folder)> = removed.iter().collect();
            ordered.sort_by_key(|entry| entry.0);
            for (index, folder) in ordered {
                if folders.iter().any(|candidate| candidate.id == folder.id) {
                    continue;
                }
                if folders.len() >= MAX_FOLDERS {
                    return Err(Reason::FolderLimit);
                }
                if !context.agent_ids.contains(&folder.agent_id) {
                    return Err(Reason::UnknownAgent);
                }
                let folder = Folder { name: folder_name(&folder.name)?, ..folder.clone() };
                let at = usize::try_from(*index).unwrap_or(usize::MAX).min(folders.len());
                folders.insert(at, folder);
            }
            let restored = normalize(Snapshot { revision, folders, placement: BTreeMap::new() }).folders;
            let by_id: HashMap<&str, &Folder> = restored.iter().map(|folder| (folder.id.as_str(), folder)).collect();
            let mut placement = current.placement.clone();
            for (file_id, folder_id) in wanted {
                let Some(folder) = by_id.get(folder_id.as_str()) else { continue };
                if placement.contains_key(file_id) {
                    continue;
                }
                let Some(agent) = (context.file_agent)(file_id) else { continue };
                if !fits(&agent, folder) {
                    continue;
                }
                placement.insert(file_id.clone(), folder_id.clone());
            }
            if placement.len() > MAX_PLACEMENTS {
                return Err(Reason::FileLimit);
            }
            let same = restored.len() == current.folders.len()
                && restored.iter().enumerate().all(|(index, folder)| current.folders.get(index).is_some_and(|old| old.id == folder.id))
                && placement == current.placement;
            if same { Ok(None) } else { Ok(Some(Snapshot { revision, folders: restored, placement })) }
        }
    }
}

// ---------- the parsers and the decoder ----------

type Checked<T> = Result<T, String>;

fn invalid<T>(label: &str) -> Checked<T> {
    Err(format!("Invalid {label}."))
}

fn identifier(value: Option<&Value>, label: &str) -> Checked<String> {
    match value {
        Some(Value::String(text)) if !text.is_empty() && utf16_len(text) <= IDENTIFIER => Ok(text.clone()),
        _ => invalid(label),
    }
}

fn name_text(value: Option<&Value>) -> Checked<String> {
    match value {
        Some(Value::String(text)) if !text.is_empty() && utf16_len(text) <= MAX_NAME => Ok(text.clone()),
        _ => invalid("library folder name"),
    }
}

fn file_ids(value: Option<&Value>) -> Checked<Vec<String>> {
    match value {
        Some(Value::Array(items)) if items.len() <= MAX_FILES => {
            items.iter().map(|item| identifier(Some(item), "library folder file")).collect()
        }
        _ => invalid("library folder files"),
    }
}

fn nullable_identifier(value: Option<&Value>, label: &str) -> Checked<Option<String>> {
    match value {
        Some(Value::Null) => Ok(None),
        other => identifier(other, label).map(Some),
    }
}

fn decode_folder(value: Option<&Value>) -> Checked<Folder> {
    let Some(Value::Object(record)) = value else { return invalid("library folder") };
    Ok(Folder {
        id: identifier(record.get("id"), "library folder")?,
        agent_id: identifier(record.get("agentId"), "library folder agent")?,
        name: name_text(record.get("name"))?,
        parent_id: match record.get("parentId") {
            None => None,
            parent => Some(identifier(parent, "library folder parent")?),
        },
    })
}

fn decode_placement(value: Option<&Value>) -> Checked<BTreeMap<String, String>> {
    let Some(Value::Object(record)) = value else { return invalid("library folder files") };
    if record.len() > MAX_PLACEMENTS {
        return invalid("library folder files");
    }
    let mut placement = BTreeMap::new();
    for (file_id, folder_id) in record {
        let file = identifier(Some(&Value::String(file_id.clone())), "library folder file")?;
        placement.insert(file, identifier(Some(folder_id), "library folder")?);
    }
    Ok(placement)
}

fn safe_count(value: Option<&Value>) -> Option<u64> {
    let number = value?.as_f64()?;
    (number.fract() == 0.0 && (0.0..=9_007_199_254_740_991.0).contains(&number)).then_some(number as u64)
}

/// `decodeLibraryFoldersSnapshot`.
pub fn decode_snapshot(value: &Value) -> Checked<Snapshot> {
    let Some(record) = value.as_object() else { return invalid("library folders") };
    let Some(revision) = safe_count(record.get("revision")) else { return invalid("library folders revision") };
    let Some(Value::Array(folders)) = record.get("folders").filter(|folders| folders.as_array().is_some_and(|list| list.len() <= MAX_FOLDERS)) else {
        return invalid("library folders");
    };
    let folders = folders.iter().map(|folder| decode_folder(Some(folder))).collect::<Checked<Vec<_>>>()?;
    Ok(normalize(Snapshot { revision, folders, placement: decode_placement(record.get("placement"))? }))
}

fn exact<'a>(value: &'a Value, names: &[&str]) -> Checked<&'a Map<String, Value>> {
    match value.as_object() {
        Some(record) if record.keys().all(|key| names.contains(&key.as_str())) => Ok(record),
        _ => invalid("library folder action"),
    }
}

/// `parseLibraryFolderAction`.
pub fn parse_action(value: &Value) -> Checked<Action> {
    let Some(record) = value.as_object() else { return invalid("library folder action") };
    match record.get("type").and_then(Value::as_str) {
        Some("create") => {
            let input = exact(value, &["type", "id", "agentId", "name", "parentId", "fileIds"])?;
            Ok(Action::Create {
                id: identifier(input.get("id"), "library folder")?,
                agent_id: identifier(input.get("agentId"), "library folder agent")?,
                name: name_text(input.get("name"))?,
                parent_id: match input.get("parentId") {
                    None => None,
                    parent => Some(identifier(parent, "library folder parent")?),
                },
                file_ids: match input.get("fileIds") {
                    None => None,
                    files => Some(file_ids(files)?),
                },
            })
        }
        Some("rename") => {
            let input = exact(value, &["type", "folderId", "name"])?;
            Ok(Action::Rename { folder_id: identifier(input.get("folderId"), "library folder")?, name: name_text(input.get("name"))? })
        }
        Some("delete") => {
            let input = exact(value, &["type", "folderId"])?;
            Ok(Action::Delete { folder_id: identifier(input.get("folderId"), "library folder")? })
        }
        Some("move") => {
            let input = exact(value, &["type", "folderId", "parentId", "beforeFolderId"])?;
            Ok(Action::Move {
                folder_id: identifier(input.get("folderId"), "library folder")?,
                parent_id: nullable_identifier(input.get("parentId"), "library folder parent")?,
                before_folder_id: nullable_identifier(input.get("beforeFolderId"), "library folder")?,
            })
        }
        Some("place") => {
            let input = exact(value, &["type", "fileIds", "folderId"])?;
            Ok(Action::Place {
                file_ids: file_ids(input.get("fileIds"))?,
                folder_id: nullable_identifier(input.get("folderId"), "library folder")?,
            })
        }
        Some("restore") => {
            let input = exact(value, &["type", "folders", "placement"])?;
            let Some(Value::Array(entries)) = input.get("folders").filter(|v| v.as_array().is_some_and(|list| list.len() <= MAX_FOLDERS)) else {
                return invalid("library folders");
            };
            let mut folders = Vec::new();
            for entry in entries {
                let Some(entry) = entry.as_object() else { return invalid("library folder") };
                let Some(index) = safe_count(entry.get("index")) else { return invalid("library folder position") };
                folders.push((index, decode_folder(entry.get("folder"))?));
            }
            Ok(Action::Restore { folders, placement: decode_placement(input.get("placement"))? })
        }
        _ => invalid("library folder action"),
    }
}

// ---------- the store ----------

/// `decodeLibraryFoldersSnapshot` as the release 1 of the file (`version` is stored with the fields).
fn read_release(version: f64, file: &Map<String, Value>) -> Option<Snapshot> {
    if version != 1.0 {
        return None;
    }
    decode_snapshot(&Value::Object(file.clone())).ok()
}

struct Loaded {
    snapshot: Snapshot,
    write_path: PathBuf,
}

/// `PlacedInLibraryPath`: the folders of the path, and whether one of them is new.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Placed {
    pub path: Vec<Folder>,
    pub created: bool,
    pub changed: bool,
}

impl Placed {
    pub fn path_text(&self) -> String {
        self.path.iter().map(|folder| folder.name.as_str()).collect::<Vec<_>>().join("/")
    }
}

/// `LibraryFoldersStore`: loaded at the first use, one change at a time.
pub struct Store {
    path: PathBuf,
    state: Mutex<Option<Loaded>>,
}

impl Store {
    pub fn new(user_data: &Path) -> Self {
        Self { path: user_data.join(FILE), state: Mutex::new(None) }
    }

    fn with<T>(&self, work: impl FnOnce(&mut Loaded) -> Result<T, Failure>) -> Result<T, Failure> {
        let mut slot = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        if slot.is_none() {
            if let Some(parent) = self.path.parent() {
                make_private_folder(parent).map_err(|error| Failure::plain(error.to_string()))?;
            }
            let loaded = read_versioned(&self.path, 1.0, read_release);
            *slot = Some(Loaded { snapshot: loaded.value.unwrap_or_default(), write_path: loaded.write_path });
        }
        match slot.as_mut() {
            Some(loaded) => work(loaded),
            None => Err(Failure::plain("The library folders are not ready.")),
        }
    }

    /// `getSnapshot()`.
    pub fn snapshot(&self) -> Result<Snapshot, Failure> {
        self.with(|loaded| Ok(loaded.snapshot.clone()))
    }

    /// `mutate(action, context)`: the snapshot after the action.
    pub fn mutate(&self, action: &Action, context: &Context) -> Result<Snapshot, Failure> {
        self.with(|loaded| {
            if let Some(next) = apply(&loaded.snapshot, action, context).map_err(|reason| Failure::plain(reason.text()))? {
                commit(loaded, next)?;
            }
            Ok(loaded.snapshot.clone())
        })
    }

    /// `placeInPath(agentId, names, fileIds, context)`: the missing folders of the path are made and the files go into the
    /// last one, as one change.
    pub fn place_in_path(&self, agent_id: &str, names: &[String], file_ids: &[String], context: &Context) -> Result<Placed, Failure> {
        let refused = |reason: Reason| Failure::plain(reason.text());
        self.with(|loaded| {
            let mut next = loaded.snapshot.clone();
            let mut path: Vec<Folder> = Vec::new();
            let mut created = false;
            for name in names {
                let parent_id = path.last().map(|folder| folder.id.clone());
                let name = folder_name(name).map_err(refused)?;
                let wanted = name.to_lowercase();
                let known = next.folders.iter().find(|folder| {
                    folder.agent_id == agent_id && folder.parent_id == parent_id && folder.name.to_lowercase() == wanted
                });
                let folder = match known {
                    Some(folder) => folder.clone(),
                    None => {
                        let id = uuid::Uuid::new_v4().to_string();
                        let create = Action::Create { id: id.clone(), agent_id: agent_id.to_owned(), name, parent_id, file_ids: None };
                        if let Some(made) = apply(&next, &create, context).map_err(refused)? {
                            next = made;
                        }
                        created = true;
                        require(&next, &id).map_err(refused)?.clone()
                    }
                };
                path.push(folder);
            }
            let target = path.last().ok_or_else(|| refused(Reason::Name))?.id.clone();
            let place = Action::Place { file_ids: file_ids.to_vec(), folder_id: Some(target) };
            if let Some(placed) = apply(&next, &place, context).map_err(refused)? {
                next = placed;
            }
            let changed = next != loaded.snapshot;
            if changed {
                commit(loaded, next)?;
            }
            Ok(Placed { path, created, changed })
        })
    }

    /// `removeAgent(agentId)`: the agent's folders and the placements in them go.
    pub fn remove_agent(&self, agent_id: &str) -> Result<Snapshot, Failure> {
        self.with(|loaded| {
            let gone: HashSet<String> =
                loaded.snapshot.folders.iter().filter(|folder| folder.agent_id == agent_id).map(|folder| folder.id.clone()).collect();
            if !gone.is_empty() {
                let next = Snapshot {
                    revision: loaded.snapshot.revision + 1,
                    folders: loaded.snapshot.folders.iter().filter(|folder| !gone.contains(&folder.id)).cloned().collect(),
                    placement: loaded
                        .snapshot
                        .placement
                        .iter()
                        .filter(|(_, folder)| !gone.contains(*folder))
                        .map(|(file, folder)| (file.clone(), folder.clone()))
                        .collect(),
                };
                commit(loaded, next)?;
            }
            Ok(loaded.snapshot.clone())
        })
    }

    /// `reconcileAgents(agentIds)` and `reconcileFiles(fileIds)`: the folders of agents that are gone and the placements of
    /// files that are gone leave this list, as one change. The files themselves are not touched. A list without any
    /// agent or file more likely means that the app could not read them, so it takes nothing away.
    pub fn settle(&self, agent_ids: &HashSet<String>, file_ids: &HashSet<String>) -> Result<Snapshot, Failure> {
        self.with(|loaded| {
            let now = &loaded.snapshot;
            let folders: Vec<Folder> =
                now.folders.iter().filter(|folder| agent_ids.is_empty() || agent_ids.contains(&folder.agent_id)).cloned().collect();
            let kept: HashSet<&str> = folders.iter().map(|folder| folder.id.as_str()).collect();
            let placement: BTreeMap<String, String> = now
                .placement
                .iter()
                .filter(|(file, folder)| kept.contains(folder.as_str()) && (file_ids.is_empty() || file_ids.contains(*file)))
                .map(|(file, folder)| (file.clone(), folder.clone()))
                .collect();
            if folders.len() != now.folders.len() || placement.len() != now.placement.len() {
                let next = Snapshot { revision: now.revision + 1, folders, placement };
                commit(loaded, next)?;
            }
            Ok(loaded.snapshot.clone())
        })
    }

    /// `removeFiles(fileIds)`: the placements of deleted files go.
    pub fn remove_files(&self, deleted: &HashSet<String>) -> Result<Snapshot, Failure> {
        self.with(|loaded| {
            let kept: BTreeMap<String, String> =
                loaded.snapshot.placement.iter().filter(|(file, _)| !deleted.contains(*file)).map(|(k, v)| (k.clone(), v.clone())).collect();
            if kept.len() != loaded.snapshot.placement.len() {
                let next = Snapshot { revision: loaded.snapshot.revision + 1, folders: loaded.snapshot.folders.clone(), placement: kept };
                commit(loaded, next)?;
            }
            Ok(loaded.snapshot.clone())
        })
    }
}

fn commit(loaded: &mut Loaded, next: Snapshot) -> Result<(), Failure> {
    let mut file = next.to_value();
    file["version"] = json!(1);
    let text = format!("{}\n", serde_json::to_string(&file).unwrap_or_default());
    write_file_atomically(&loaded.write_path, text.as_bytes(), false).map_err(|error| Failure::plain(error.to_string()))?;
    loaded.snapshot = next;
    Ok(())
}
