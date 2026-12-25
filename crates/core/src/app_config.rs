//! Reads the real agent and project folders from the app's data (`codebot.db`), read only.
//!
//! Same rule as the TypeScript app (`explorerScopeFolders`): an agent in a project works in the project's
//! workspace for that agent (its own choice when it lies inside the project folders, else the main folder) and
//! sees the project's folders; every other agent works in its own `workspacePath` and `additionalFolders`.
//! Archived projects do not count. Then come the folders of every channel the agent is a member of (archived channels
//! do not count; `codebot_workspace::channel_folders`, the port of `ChannelStore.memberFolders`), as in
//! `effectiveAgentFolders`. The first copy of a folder wins.
//!
//! The database is opened read only and never written. Point `CODEBOT_USER_DATA` at a COPY of the app data
//! folder (or a test profile): a read only open of a WAL database may still create its `-shm` file.
use codebot_workspace::handlers::FolderSource;
use rusqlite::{Connection, OpenFlags};
use serde_json::Value;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// How long a read of the database is reused. Agents and projects change rarely; the explorer asks often.
const FRESH: Duration = Duration::from_secs(5);

/// The data folder named by `CODEBOT_USER_DATA`, when it holds a `codebot.db`.
pub fn user_data_from_env() -> Option<PathBuf> {
    let dir = PathBuf::from(std::env::var_os("CODEBOT_USER_DATA")?);
    if dir.join("codebot.db").is_file() {
        Some(dir)
    } else {
        tracing::warn!(?dir, "CODEBOT_USER_DATA has no codebot.db; agent folders are not loaded");
        None
    }
}

fn texts(value: Option<&Value>) -> Vec<String> {
    value.and_then(Value::as_array).map(|list| list.iter().filter_map(Value::as_str).map(str::to_owned).collect()).unwrap_or_default()
}

fn parse(text: &str) -> Value {
    serde_json::from_str(text).unwrap_or(Value::Null)
}

fn inside(folders: &[String], path: &str) -> bool {
    let target = Path::new(path);
    folders.iter().any(|folder| target.starts_with(folder))
}

struct Project {
    main: String,
    extra: Vec<String>,
    workspaces: HashMap<String, String>,
    agents: Vec<String>,
}

impl Project {
    fn folders(&self) -> Vec<String> {
        let mut all = vec![self.main.clone()];
        all.extend(self.extra.iter().filter(|f| **f != self.main).cloned());
        all
    }

    fn workspace(&self, agent: &str) -> String {
        match self.workspaces.get(agent) {
            Some(chosen) if inside(&self.folders(), chosen) => chosen.clone(),
            _ => self.main.clone(),
        }
    }
}

/// Folders of every agent: working directory first, then the project or extra folders, then the channel folders, no
/// duplicates.
pub fn load_agent_folders(db: &Path) -> Result<HashMap<String, Vec<String>>, rusqlite::Error> {
    let conn = Connection::open_with_flags(db, OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX)?;
    conn.busy_timeout(Duration::from_secs(2))?;
    let mut projects = Vec::new();
    {
        let mut statement = conn.prepare(
            "SELECT main_folder, additional_folders_json, agent_ids_json, agent_workspaces_json FROM cb_projects WHERE archived_at IS NULL ORDER BY created_at, project_id",
        )?;
        let rows = statement.query_map([], |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?, row.get::<_, String>(2)?, row.get::<_, String>(3)?)))?;
        for row in rows {
            let (main, extra, agents, workspaces) = row?;
            let workspaces = parse(&workspaces);
            projects.push(Project {
                main,
                extra: texts(Some(&parse(&extra))),
                workspaces: workspaces.as_object().map(|o| o.iter().filter_map(|(k, v)| Some((k.clone(), v.as_str()?.to_owned()))).collect()).unwrap_or_default(),
                agents: texts(Some(&parse(&agents))),
            });
        }
    }
    // Empty when the database is older than the channel table.
    let channels = codebot_workspace::channel_folders::channel_member_folders(&conn)?;
    let mut result = HashMap::new();
    let mut statement = conn.prepare("SELECT agent_id, agent_json FROM projection_agents")?;
    let rows = statement.query_map([], |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)))?;
    for row in rows {
        let (id, json) = row?;
        let agent = parse(&json);
        let own_workspace = agent.get("workspacePath").and_then(Value::as_str).unwrap_or_default().to_owned();
        let own_extra = texts(agent.get("additionalFolders"));
        let project = projects.iter().find(|p| p.agents.contains(&id));
        let mut folders = Vec::new();
        let mut push = |folder: String| {
            if !folder.is_empty() && !folders.contains(&folder) {
                folders.push(folder);
            }
        };
        match project {
            Some(project) => {
                push(project.workspace(&id));
                project.folders().into_iter().for_each(&mut push);
            }
            None => push(own_workspace),
        }
        own_extra.into_iter().for_each(&mut push);
        channels.get(&id).into_iter().flatten().cloned().for_each(&mut push);
        result.insert(id, folders);
    }
    Ok(result)
}

/// The folders of every agent, and when they were read.
type CachedFolders = Option<(Instant, Arc<HashMap<String, Vec<String>>>)>;

/// A `FolderSource` that reads the database lazily and, unless the caller wants fresh folders, at most every few seconds.
pub fn folder_source(user_data: PathBuf) -> FolderSource {
    let cache: Mutex<CachedFolders> = Mutex::new(None);
    Arc::new(move |agent, fresh| {
        let mut slot = cache.lock().ok()?;
        if fresh || slot.as_ref().is_none_or(|(at, _)| at.elapsed() > FRESH) {
            match load_agent_folders(&user_data.join("codebot.db")) {
                Ok(map) => *slot = Some((Instant::now(), Arc::new(map))),
                Err(error) => {
                    tracing::warn!(%error, "cannot read agent folders");
                    // Keep the last good answer, but retry soon.
                    if let Some((at, _)) = slot.as_mut() {
                        *at = Instant::now() - FRESH + Duration::from_secs(1);
                    }
                }
            }
        }
        slot.as_ref().and_then(|(_, map)| map.get(agent).cloned())
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Manual: `CODEBOT_USER_DATA=<copy of app data> cargo test -p codebot-core real_profile -- --ignored --nocapture`
    #[test]
    #[ignore = "needs a copy of the app data"]
    fn real_profile() {
        let dir = user_data_from_env().expect("set CODEBOT_USER_DATA to a copy of the app data");
        let map = load_agent_folders(&dir.join("codebot.db")).unwrap();
        assert!(!map.is_empty());
        for (id, folders) in map.iter().take(5) {
            eprintln!("{id}: {folders:?}");
        }
    }

    #[test]
    fn project_and_plain_agents() {
        let dir = std::env::temp_dir().join(format!("codebot-appcfg-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let db = dir.join("codebot.db");
        let conn = Connection::open(&db).unwrap();
        conn.execute_batch(
            "CREATE TABLE cb_projects (main_folder TEXT, additional_folders_json TEXT, agent_ids_json TEXT, agent_workspaces_json TEXT, archived_at TEXT, created_at TEXT, project_id TEXT);
             CREATE TABLE projection_agents (agent_id TEXT, agent_json TEXT);
             INSERT INTO cb_projects VALUES ('/p', '[\"/q\"]', '[\"a1\",\"a2\"]', '{\"a2\":\"/q/sub\",\"a1\":\"/elsewhere\"}', NULL, '1', 'x');
             INSERT INTO cb_projects VALUES ('/old', '[]', '[\"a3\"]', '{}', '2026', '0', 'y');
             INSERT INTO projection_agents VALUES ('a1', '{\"workspacePath\":\"/w1\"}');
             INSERT INTO projection_agents VALUES ('a2', '{\"workspacePath\":\"/w2\",\"additionalFolders\":[\"/z\"]}');
             INSERT INTO projection_agents VALUES ('a3', '{\"workspacePath\":\"/w3\",\"additionalFolders\":[\"/w3\",\"/z\"]}');",
        )
        .unwrap();
        drop(conn);
        let map = load_agent_folders(&db).unwrap();
        assert_eq!(map["a1"], ["/p", "/q"]);
        assert_eq!(map["a2"], ["/q/sub", "/p", "/q", "/z"]);
        assert_eq!(map["a3"], ["/w3", "/z"]);
        let source = folder_source(dir.clone());
        assert_eq!(source("a3", false).unwrap(), ["/w3", "/z"]);
        assert!(source("nobody", false).is_none());
        let conn = Connection::open(&db).unwrap();
        conn.execute_batch("INSERT INTO projection_agents VALUES ('new', '{\"workspacePath\":\"/w4\"}');").unwrap();
        drop(conn);
        assert!(source("new", false).is_none(), "the last read is used again");
        assert_eq!(source("new", true).unwrap(), ["/w4"]);
        assert_eq!(source("new", false).unwrap(), ["/w4"]);
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn a_start_without_a_database_finds_the_folders_of_the_agents_made_later() {
        let dir = tempfile::tempdir().unwrap();
        let mut config = crate::ServicesConfig::with_shared_folders(Vec::new());
        config.workspace.folders = None;
        let config = config.with_user_data(dir.path().to_path_buf());
        let source = config.workspace.folders.expect("the folders come from the app data");
        assert!(source("a1", false).is_none());
        let conn = Connection::open(dir.path().join("codebot.db")).unwrap();
        conn.execute_batch(
            "CREATE TABLE cb_projects (main_folder TEXT, additional_folders_json TEXT, agent_ids_json TEXT, agent_workspaces_json TEXT, archived_at TEXT, created_at TEXT, project_id TEXT);
             CREATE TABLE projection_agents (agent_id TEXT, agent_json TEXT);
             INSERT INTO projection_agents VALUES ('a1', '{\"workspacePath\":\"/w1\"}');",
        )
        .unwrap();
        assert_eq!(source("a1", false).unwrap(), ["/w1"]);
    }

    /// `effectiveAgentFolders`: the channel folders come last, the first copy of a folder wins, and an archived
    /// channel gives nothing.
    #[test]
    fn channel_folders_come_after_the_agents_own_folders() {
        let dir = std::env::temp_dir().join(format!("codebot-appcfg-channels-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let db = dir.join("codebot.db");
        let conn = Connection::open(&db).unwrap();
        conn.execute_batch(
            "CREATE TABLE cb_projects (main_folder TEXT, additional_folders_json TEXT, agent_ids_json TEXT, agent_workspaces_json TEXT, archived_at TEXT, created_at TEXT, project_id TEXT);
             CREATE TABLE projection_agents (agent_id TEXT, agent_json TEXT);
             CREATE TABLE projection_channels (channel_id TEXT, channel_json TEXT);
             INSERT INTO cb_projects VALUES ('/p', '[]', '[\"a1\"]', '{}', NULL, '1', 'x');
             INSERT INTO projection_agents VALUES ('a1', '{\"workspacePath\":\"/w1\"}');
             INSERT INTO projection_agents VALUES ('a2', '{\"workspacePath\":\"/w2\",\"additionalFolders\":[\"/z\"]}');
             INSERT INTO projection_channels VALUES ('c1', '{\"folders\":[\"/c\",\"/p\"],\"members\":[{\"agentId\":\"a1\"},{\"agentId\":\"a2\"}]}');
             INSERT INTO projection_channels VALUES ('c2', '{\"folders\":[\"/old\"],\"members\":[{\"agentId\":\"a2\"}],\"archived\":true}');
             INSERT INTO projection_channels VALUES ('c3', '{\"folders\":[\"/z\",\"/d\"],\"members\":[{\"agentId\":\"a2\"}]}');",
        )
        .unwrap();
        drop(conn);
        let map = load_agent_folders(&db).unwrap();
        assert_eq!(map["a1"], ["/p", "/c"]);
        assert_eq!(map["a2"], ["/w2", "/z", "/c", "/p", "/d"]);
        std::fs::remove_dir_all(&dir).ok();
    }
}
