//! `src/main/library-folders-service.ts` (`LibraryFoldersService`): the Library folders with the agents and the
//! files of the host (the storage scan) that a change refers to.
use super::library::{Action, Context, Placed, Snapshot, Store};
use super::usage::Service as Usage;
use crate::agent_groups::Failure;
use codebot_app_services::AppServices;
use serde_json::Value;
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex, PoisonError};

/// `KnownFiles`: the agent of each file of the host (`None`: no agent), and the workflow of each file that one made.
#[derive(Default)]
pub struct Known {
    pub agents: HashMap<String, Option<String>>,
    pub workflows: HashMap<String, Value>,
}

impl Known {
    fn workflow_id(&self, file_id: &str) -> Option<String> {
        self.workflows.get(file_id)?.get("id")?.as_str().map(str::to_owned)
    }
}

/// `LibraryFileStamp`: a file, and the time when it came (`None`: not known).
pub type Stamp = (String, Option<i64>);

/// `LibraryFolderActionAgents`: the agents an action touches, whether a file of a deleted agent is in it, and the
/// files without an agent (with the workflow that made each one).
pub struct ActionAgents {
    pub agent_ids: HashSet<String>,
    pub orphan_file: bool,
    pub agentless_files: Vec<(String, Option<String>)>,
}

/// `actionTargets(action, snapshot)`: agents, folders, files and the files that leave their folder.
fn action_targets(action: &Action, snapshot: &Snapshot) -> (Vec<String>, Vec<String>, Vec<String>, Vec<String>) {
    let placed = |files: &[String]| files.iter().filter_map(|file| snapshot.placement.get(file).cloned()).collect::<Vec<_>>();
    match action {
        Action::Create { agent_id, parent_id, file_ids, .. } => {
            (vec![agent_id.clone()], parent_id.iter().cloned().collect(), file_ids.clone().unwrap_or_default(), Vec::new())
        }
        Action::Rename { folder_id, .. } | Action::Delete { folder_id } => (Vec::new(), vec![folder_id.clone()], Vec::new(), Vec::new()),
        Action::Move { folder_id, parent_id, before_folder_id } => {
            let folders = [Some(folder_id.clone()), parent_id.clone(), before_folder_id.clone()].into_iter().flatten().collect();
            (Vec::new(), folders, Vec::new(), Vec::new())
        }
        Action::Place { file_ids, folder_id: None } => (Vec::new(), placed(file_ids), Vec::new(), file_ids.clone()),
        Action::Place { file_ids, folder_id: Some(folder) } => {
            let folders = std::iter::once(folder.clone()).chain(placed(file_ids)).collect();
            (Vec::new(), folders, file_ids.clone(), Vec::new())
        }
        Action::Restore { folders, placement } => (
            folders.iter().map(|(_, folder)| folder.agent_id.clone()).collect(),
            folders.iter().filter_map(|(_, folder)| folder.parent_id.clone()).chain(placement.values().cloned()).collect(),
            placement.keys().cloned().collect(),
            Vec::new(),
        ),
    }
}

/// `actionAgents(targets, snapshot, known, living)`.
fn action_agents(
    targets: &(Vec<String>, Vec<String>, Vec<String>, Vec<String>),
    snapshot: &Snapshot,
    known: &Known,
    living: &HashSet<String>,
) -> ActionAgents {
    let (agents, folders, files, unfiled) = targets;
    let mut agent_ids: HashSet<String> = agents.iter().cloned().collect();
    for folder_id in folders {
        if let Some(folder) = snapshot.folders.iter().find(|folder| folder.id == *folder_id) {
            agent_ids.insert(folder.agent_id.clone());
        }
    }
    let mut orphan_file = false;
    let mut agentless_files = Vec::new();
    let mut seen = HashSet::new();
    for file_id in files.iter().filter(|file| seen.insert((*file).clone())) {
        match known.agents.get(file_id) {
            None => {}
            Some(None) => agentless_files.push((file_id.clone(), known.workflow_id(file_id))),
            Some(Some(agent)) if !living.contains(agent) => orphan_file = true,
            Some(Some(agent)) => {
                agent_ids.insert(agent.clone());
            }
        }
    }
    let mut seen = HashSet::new();
    for file_id in unfiled.iter().filter(|file| seen.insert((*file).clone())) {
        if let Some(workflow) = known.workflow_id(file_id)
            && known.agents.get(file_id) == Some(&None)
        {
            agentless_files.push((file_id.clone(), Some(workflow)));
        }
    }
    ActionAgents { agent_ids, orphan_file, agentless_files }
}

pub struct Service {
    store: Arc<Store>,
    usage: Arc<Usage>,
    services: AppServices,
    unscanned: Mutex<HashSet<String>>,
}

/// `actionTargets(action, snapshot).fileIds`.
fn file_targets(action: &Action) -> Vec<String> {
    match action {
        Action::Create { file_ids, .. } => file_ids.clone().unwrap_or_default(),
        Action::Place { file_ids, folder_id: Some(_) } => file_ids.clone(),
        Action::Restore { placement, .. } => placement.keys().cloned().collect(),
        _ => Vec::new(),
    }
}

impl Service {
    pub fn new(store: Arc<Store>, usage: Arc<Usage>, services: AppServices) -> Self {
        Self { store, usage, services, unscanned: Mutex::new(HashSet::new()) }
    }

    /// `snapshot()`.
    pub fn snapshot(&self) -> Result<Snapshot, Failure> {
        self.store.snapshot()
    }

    async fn scan(&self) -> Result<(i64, Known), Failure> {
        let (scanned_at, files) = self.usage.host_files().await?;
        let at = codebot_db::schema::parse_iso_millis(&scanned_at).unwrap_or(0);
        let agents = files
            .iter()
            .map(|file| (file["id"].as_str().unwrap_or_default().to_owned(), file["agentId"].as_str().map(str::to_owned)))
            .collect();
        let workflows = files
            .iter()
            .filter_map(|file| Some((file["id"].as_str()?.to_owned(), file.get("workflow")?.clone())))
            .collect();
        Ok((at, Known { agents, workflows }))
    }

    /// `#lookUp(files, useKept)`: a scan (kept for a minute), and one more after the cache is dropped when a file that
    /// can be in it is not.
    pub async fn known_files(&self, files: &[Stamp]) -> Result<Known, Failure> {
        let missing = |at: i64, known: &Known, unscanned: &HashSet<String>| {
            files.iter().any(|(id, stored_at)| {
                !known.agents.contains_key(id) && !unscanned.contains(id) && stored_at.is_none_or(|stored_at| stored_at >= at)
            })
        };
        let (at, known) = self.scan().await?;
        if !missing(at, &known, &self.unscanned.lock().unwrap_or_else(PoisonError::into_inner)) {
            return Ok(known);
        }
        self.usage.invalidate();
        let (_, rescanned) = self.scan().await?;
        let mut unscanned = self.unscanned.lock().unwrap_or_else(PoisonError::into_inner);
        for (id, _) in files {
            if !rescanned.agents.contains_key(id) {
                unscanned.insert(id.clone());
            }
        }
        Ok(rescanned)
    }

    /// `change(action)`.
    pub async fn change(&self, action: &Action) -> Result<Snapshot, Failure> {
        self.change_authorized(action, None::<fn(&ActionAgents) -> Result<(), Failure>>).await
    }

    /// `workflowFiles()`: the workflow of each file that a workflow made.
    pub async fn workflow_files(&self) -> Result<HashMap<String, String>, Failure> {
        let known = self.scan().await?.1;
        Ok(known.workflows.keys().filter_map(|file_id| Some((file_id.clone(), known.workflow_id(file_id)?))).collect())
    }

    /// `notifyLibraryFoldersChanged()`: other windows, phones and agents load the folders again.
    fn notify_changed(&self) {
        self.services.agents().emit_event(serde_json::json!({ "type": "library-folders-changed" }), None);
    }

    /// `store.mutate(action, context)` for the tool of an agent.
    pub fn mutate(&self, action: &Action, context: &Context) -> Result<Snapshot, Failure> {
        let before = self.store.snapshot()?;
        let changed = self.store.mutate(action, context)?;
        if changed != before {
            self.notify_changed();
        }
        Ok(changed)
    }

    /// `store.placeInPath(agentId, names, fileIds, context)` for the tool of an agent.
    pub fn place_in_path(&self, agent_id: &str, names: &[String], file_ids: &[String], context: &Context) -> Result<Placed, Failure> {
        let placed = self.store.place_in_path(agent_id, names, file_ids, context)?;
        if placed.changed {
            self.notify_changed();
        }
        Ok(placed)
    }

    /// `change(action, authorize)`: `authorize` sees the agents and files of the action before it is saved.
    pub async fn change_authorized<E: From<Failure>>(
        &self,
        action: &Action,
        authorize: Option<impl FnOnce(&ActionAgents) -> Result<(), E>>,
    ) -> Result<Snapshot, E> {
        let snapshot = self.store.snapshot()?;
        let all_targets = action_targets(action, &snapshot);
        let targets = file_targets(action);
        let known = if !targets.is_empty() {
            self.known_files(&targets.into_iter().map(|id| (id, None)).collect::<Vec<_>>()).await?
        } else if authorize.is_some() && !all_targets.3.is_empty() {
            self.scan().await?.1
        } else {
            Known::default()
        };
        let agent_ids: HashSet<String> = self
            .services
            .agents()
            .list_agents()
            .await
            .map_err(Failure::from)?
            .iter()
            .filter_map(|agent| agent["id"].as_str().map(str::to_owned))
            .collect();
        if let Some(authorize) = authorize {
            authorize(&action_agents(&all_targets, &snapshot, &known, &agent_ids))?;
        }
        // `placeableAgent`: a file without an agent that no workflow made cannot be placed.
        let file_agent = |id: &str| -> Option<Option<String>> {
            match known.agents.get(id) {
                Some(None) if !known.workflows.contains_key(id) => None,
                other => other.cloned(),
            }
        };
        let changed = self.store.mutate(action, &Context { agent_ids: &agent_ids, file_agent: &file_agent })?;
        if changed != snapshot {
            self.notify_changed();
        }
        Ok(changed)
    }

    /// A change of the store without an action of a person or an agent, told as every other one.
    fn told(&self, change: impl FnOnce(&Store) -> Result<Snapshot, Failure>) -> Result<Snapshot, Failure> {
        let before = self.store.snapshot()?;
        let changed = change(&self.store)?;
        if changed != before {
            self.notify_changed();
        }
        Ok(changed)
    }

    /// `removeAgent(agentId)`.
    pub fn remove_agent(&self, agent_id: &str) -> Result<Snapshot, Failure> {
        self.told(|store| store.remove_agent(agent_id))
    }

    /// `reconcileAgents` and `reconcileFiles` at the start of the app ([`Store::settle`]).
    pub fn settle(&self, agent_ids: &HashSet<String>, file_ids: &HashSet<String>) -> Result<Snapshot, Failure> {
        self.told(|store| store.settle(agent_ids, file_ids))
    }

    /// `removeFiles(fileIds)`: an error is ignored.
    pub fn remove_files(&self, ids: &[String]) {
        {
            let mut unscanned = self.unscanned.lock().unwrap_or_else(PoisonError::into_inner);
            for id in ids {
                unscanned.remove(id);
            }
        }
        let _ = self.told(|store| store.remove_files(&ids.iter().cloned().collect()));
    }
}

#[cfg(test)]
mod tests {
    use super::super::usage;
    use super::*;
    use async_trait::async_trait;
    use codebot_app_services::AgentService;
    use serde_json::json;
    use std::collections::BTreeMap;
    use std::path::Path;
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[derive(Default)]
    struct Agents(AtomicUsize);

    #[async_trait]
    impl AgentService for Agents {
        fn emit_event(&self, event: Value, _member_id: Option<&str>) -> bool {
            assert_eq!(event["type"], "library-folders-changed");
            self.0.fetch_add(1, Ordering::Relaxed);
            true
        }
    }

    fn library(folder: &Path) -> (Service, Arc<Agents>) {
        let agents = Arc::new(Agents::default());
        let services = AppServices::not_ready();
        services.install_agents(Arc::<Agents>::clone(&agents));
        let roots = usage::Roots {
            database: folder.join("codebot.db"),
            downloads: folder.join("downloads"),
            caches: Vec::new(),
            logs: Vec::new(),
            runtimes: None,
            data: folder.to_path_buf(),
        };
        let db = Arc::new(|_: &str, _: Value| Ok(json!([])));
        let usage = Arc::new(Usage::new(usage::Sources { roots, db, services: services.clone() }, HashSet::new));
        (Service::new(Arc::new(Store::new(folder)), usage, services), agents)
    }

    fn ids(names: &[&str]) -> HashSet<String> {
        names.iter().map(|name| (*name).to_owned()).collect()
    }

    /// Every file under `folder` with its content.
    fn files(folder: &Path) -> BTreeMap<String, String> {
        let mut found = BTreeMap::new();
        let mut open = vec![folder.to_path_buf()];
        while let Some(next) = open.pop() {
            for entry in std::fs::read_dir(next).unwrap() {
                let path = entry.unwrap().path();
                if path.is_dir() {
                    open.push(path);
                } else {
                    found.insert(path.strip_prefix(folder).unwrap().display().to_string(), std::fs::read_to_string(&path).unwrap());
                }
            }
        }
        found
    }

    fn write_library(folder: &Path) {
        let library = json!({
            "version": 1,
            "revision": 4,
            "folders": [
                { "id": "f-reports", "agentId": "ada", "name": "Reports" },
                { "id": "f-2026", "agentId": "ada", "name": "2026", "parentId": "f-reports" },
                { "id": "f-gone", "agentId": "gone", "name": "Old" },
            ],
            "placement": { "kept": "f-2026", "deleted": "f-reports", "of-gone": "f-gone" },
        });
        std::fs::write(folder.join(super::super::library::FILE), format!("{library}\n")).unwrap();
    }

    #[test]
    fn the_start_takes_only_lost_entries_out_of_the_library_and_touches_no_file() {
        let folder = tempfile::tempdir().unwrap();
        for path in ["Agents/ada/report.md", "Agents/gone/plan.md", "Transfers/m1/kept.txt", "Transfers/m2/deleted.txt", "Transfers/m3/of-gone.txt"] {
            let path = folder.path().join(path);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(&path, format!("the text of {}", path.display())).unwrap();
        }
        write_library(folder.path());
        let mut before = files(folder.path());
        let (service, agents) = library(folder.path());

        let settled = service.settle(&ids(&["ada", "ben"]), &ids(&["kept", "of-gone", "new"])).unwrap();
        let folders: Vec<&str> = settled.folders.iter().map(|folder| folder.id.as_str()).collect();
        assert_eq!(folders, ["f-reports", "f-2026"]);
        assert_eq!(settled.placement, BTreeMap::from([("kept".to_owned(), "f-2026".to_owned())]));
        assert_eq!((settled.revision, agents.0.load(Ordering::Relaxed)), (5, 1));
        let mut after = files(folder.path());
        let saved: Value = serde_json::from_str(&after.remove(super::super::library::FILE).unwrap()).unwrap();
        assert_eq!(saved["placement"], json!({ "kept": "f-2026" }));
        before.remove(super::super::library::FILE);
        assert_eq!(after, before, "only the list of the Library changed");

        assert_eq!(service.settle(&ids(&["ada"]), &ids(&["kept"])).unwrap(), settled);
        assert_eq!(agents.0.load(Ordering::Relaxed), 1, "nothing changed, so nobody hears of it");
    }

    #[test]
    fn a_start_that_could_not_read_the_agents_or_the_files_keeps_the_library() {
        let folder = tempfile::tempdir().unwrap();
        write_library(folder.path());
        let (service, agents) = library(folder.path());
        let before = service.snapshot().unwrap();
        assert_eq!(service.settle(&ids(&[]), &ids(&[])).unwrap(), before);
        assert_eq!(agents.0.load(Ordering::Relaxed), 0);
        assert_eq!(service.settle(&ids(&["ada", "gone"]), &ids(&[])).unwrap(), before);
    }
}

