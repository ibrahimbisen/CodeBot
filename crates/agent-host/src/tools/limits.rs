//! The limits of an agent in the tools of CodeBot itself: an agent with "Workspace only" access and an agent of a locked
//! project. The provider keeps these limits for its own tools, but a tool of CodeBot works in the process of the app,
//! which has no limits, so it asks here first.
use crate::engine_routes::workspace as folders;
use crate::host::AgentHost;
use crate::providers::confinement::ProcessConfinement;
use codebot_bridge::paths;
use codebot_claude::agent::options::{write_in_excluded, write_outside_roots};
use codebot_claude::lock::{FolderLock, Level, Platform, default_tmpdir, temporary_paths};
use serde_json::{Value, json};
use std::path::Path;

pub struct Limits {
    /// The folder lock of the agent's project; `None` for "Workspace only", which limits only writes.
    lock: Option<FolderLock>,
    pub confinement: ProcessConfinement,
}

/// The limits of the agent, `None` when it has full access.
pub fn of(host: &AgentHost, agent_id: &str) -> Result<Option<Limits>, String> {
    let store = host.store().map_err(|error| error.message)?;
    let agent = store.get(agent_id).map(Value::Object).ok_or("The calling agent no longer exists.")?;
    if !folders::lock_enforced(host, &agent) {
        return Ok(None);
    }
    let shared = json!(store.shared_root().display().to_string());
    Ok(Some(Limits {
        lock: folders::agent_folder_lock(host, &agent, &shared).as_ref().and_then(FolderLock::from_json),
        confinement: ProcessConfinement::of_agent(host, &agent, &shared),
    }))
}

/// The real path of a file that a tool reads for the agent, refused when the folder lock of its project hides the file.
pub fn readable(host: &AgentHost, agent_id: &str, path: &str) -> Result<String, String> {
    match of(host, agent_id)? {
        Some(limits) => limits.readable(path),
        None => Ok(path.to_string()),
    }
}

impl Limits {
    /// The folders that the agent reads; `None` is the whole computer ("Workspace only" and the lock level "edit").
    fn read_folders(&self) -> Option<Vec<String>> {
        let lock = self.lock.as_ref().filter(|lock| lock.level != Some(Level::Edit))?;
        let temporary = match &lock.private_temporary_folder {
            Some(private) => vec![private.clone()],
            None => temporary_paths(Platform::current(), &default_tmpdir()),
        };
        Some([&lock.allowed_folders, &lock.read_only_folders, &temporary].into_iter().flatten().cloned().collect())
    }

    /// True when the folder lock hides a part of the computer from the agent.
    pub fn hides_files(&self) -> bool {
        self.read_folders().is_some()
    }

    pub fn readable(&self, path: &str) -> Result<String, String> {
        let Some(folders) = self.read_folders() else { return Ok(path.to_string()) };
        let real = paths::real_path(path).map_err(|_| format!("{path} does not exist, or CodeBot cannot read it."))?;
        if folders.iter().filter_map(|folder| paths::real_path(folder).ok()).any(|folder| paths::is_inside(&folder, &real)) {
            return Ok(real.display().to_string());
        }
        Err(format!(
            "Folder lock: {path} is outside the project folders, so CodeBot does not open it. Work only inside the project folders. If the task needs it, ask the user to add its folder to the project or to attach the file."
        ))
    }

    /// Refuses a file that a tool writes outside the folders of the agent.
    pub fn check_write(&self, path: &str) -> Result<(), String> {
        let target = json!({ "file_path": path });
        let excluded = write_in_excluded("Write", &target, "/", &self.confinement.excluded_folders);
        if excluded.or_else(|| write_outside_roots("Write", &target, "/", &self.confinement.writable_roots)).is_none() {
            return Ok(());
        }
        Err(format!("{path} is outside the folders that you may write in: {}. Choose one of these folders.", self.write_folders()))
    }

    /// The folders that the agent writes in, for a text.
    pub fn write_folders(&self) -> String {
        self.confinement.writable_roots.join(", ")
    }

    /// The files in the arguments of a board tool: a `path` is read, `save_to` is written.
    pub fn check_board_files(&self, arguments: &mut Value) -> Result<(), String> {
        match arguments {
            Value::Array(items) => items.iter_mut().try_for_each(|item| self.check_board_files(item)),
            Value::Object(fields) => fields.iter_mut().try_for_each(|(key, value)| {
                let file = value.as_str().map(str::trim).filter(|file| Path::new(file).is_absolute()).map(str::to_string);
                match (key.as_str(), file) {
                    ("path", Some(file)) => self.readable(&file).map(|real| *value = json!(real)),
                    ("save_to", Some(file)) => self.check_write(&file),
                    _ => self.check_board_files(value),
                }
            }),
            _ => Ok(()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_board_tool_opens_and_writes_only_files_that_the_agent_may_use() {
        // The temporary folders are open to each agent, so these folders are in the build folder.
        let base = tempfile::tempdir_in(std::env::current_exe().unwrap().parent().unwrap()).unwrap();
        let folder = |name: &str| {
            let folder = base.path().join(name);
            std::fs::create_dir_all(&folder).unwrap();
            std::fs::write(folder.join("a.png"), "picture").unwrap();
            paths::real_path(folder).unwrap().display().to_string()
        };
        let (project, other) = (folder("project"), folder("other"));
        let lock = |level: &str| FolderLock::from_json(&json!({ "level": level, "allowedFolders": [project] }));
        let limits = |lock: Option<FolderLock>| Limits {
            lock,
            confinement: ProcessConfinement { writable_roots: vec![project.clone()], ..ProcessConfinement::default() },
        };
        let picture = |folder: &str| json!({ "items": [{ "kind": "image", "path": format!(" {folder}/a.png") }] });
        let export = |folder: &str| json!({ "format": "png", "save_to": format!("{folder}/board.png") });

        let locked = limits(lock("normal"));
        let mut own = picture(&project);
        locked.check_board_files(&mut own).unwrap();
        assert_eq!(own["items"][0]["path"], json!(Path::new(&project).join("a.png").display().to_string()));
        assert!(locked.check_board_files(&mut picture(&other)).unwrap_err().contains("Folder lock"));
        assert!(locked.check_board_files(&mut json!({ "path": format!("{project}/../other/a.png") })).is_err());
        locked.check_board_files(&mut json!({ "items": [{ "path": "a.png", "url": other }] })).unwrap();
        for reads_all in [limits(None), limits(lock("edit"))] {
            reads_all.check_board_files(&mut picture(&other)).unwrap();
            reads_all.check_board_files(&mut export(&project)).unwrap();
            assert!(reads_all.check_board_files(&mut export(&other)).unwrap_err().contains(&project));
        }
    }
}
