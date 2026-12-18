use std::path::{Path, PathBuf};
use std::sync::{Mutex, PoisonError};

use rusqlite::{Connection, params};
use serde_json::{Value, json};

pub const TURN_STEP_DETAILS_FILE: &str = "turn-step-details.db";
const DEFAULT_BYTE_LIMIT: i64 = 256 * 1024 * 1024;
const PRUNE_TARGET: f64 = 0.8;
const PRUNE_EVERY_WRITES: u64 = 200;
const MAX_STEPS: i64 = 500;

const SCHEMA: &str = "
  CREATE TABLE IF NOT EXISTS turn_step_details (
    turn_id TEXT NOT NULL,
    step_id TEXT NOT NULL,
    agent_id TEXT NOT NULL,
    thread_id TEXT NOT NULL,
    position INTEGER NOT NULL,
    bytes INTEGER NOT NULL,
    created_at TEXT NOT NULL,
    detail_json TEXT NOT NULL,
    PRIMARY KEY (turn_id, step_id)
  );
  CREATE INDEX IF NOT EXISTS turn_step_details_thread ON turn_step_details(thread_id);
  CREATE INDEX IF NOT EXISTS turn_step_details_agent ON turn_step_details(agent_id);
  CREATE INDEX IF NOT EXISTS turn_step_details_created ON turn_step_details(created_at);
";

pub struct StepDetails {
    path: Option<PathBuf>,
    byte_limit: i64,
    state: Mutex<State>,
}

#[derive(Default)]
struct State {
    database: Option<Connection>,
    writes: u64,
}

impl Default for StepDetails {
    fn default() -> Self {
        Self { path: None, byte_limit: DEFAULT_BYTE_LIMIT, state: Mutex::default() }
    }
}

impl StepDetails {
    pub fn new(user_data: &Path) -> Self {
        Self { path: Some(user_data.join(TURN_STEP_DETAILS_FILE)), ..Self::default() }
    }

    #[cfg(test)]
    fn with_limit(user_data: &Path, byte_limit: i64) -> Self {
        Self { byte_limit, ..Self::new(user_data) }
    }

    fn with<T>(&self, run: impl FnOnce(&Connection, &mut u64) -> rusqlite::Result<T>) -> Result<T, String> {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        if state.database.is_none() {
            let database = match &self.path {
                Some(path) => {
                    if let Some(folder) = path.parent() {
                        std::fs::create_dir_all(folder).map_err(|error| error.to_string())?;
                    }
                    Connection::open(path)
                }
                None => Connection::open_in_memory(),
            }
            .map_err(|error| error.to_string())?;
            database
                .execute_batch("PRAGMA journal_mode = WAL; PRAGMA synchronous = NORMAL;")
                .and_then(|()| database.execute_batch(SCHEMA))
                .map_err(|error| error.to_string())?;
            prune(&database, self.byte_limit).map_err(|error| error.to_string())?;
            state.database = Some(database);
        }
        let State { database, writes } = &mut *state;
        let database = database.as_ref().ok_or("The step details are closed.")?;
        run(database, writes).map_err(|error| error.to_string())
    }

    pub fn record(&self, record: &Value) -> Result<(), String> {
        let text = |key: &str| record[key].as_str().filter(|text| !text.is_empty()).map(str::to_string);
        let (Some(agent_id), Some(thread_id), Some(turn_id)) = (text("agentId"), text("threadId"), text("turnId")) else {
            return Err("A step detail needs agentId, threadId and turnId.".into());
        };
        let detail = &record["detail"];
        let Some(step_id) = detail["stepId"].as_str().map(str::to_string) else {
            return Err("A step detail needs stepId.".into());
        };
        let bytes = record["bytes"].as_i64().unwrap_or(0);
        let detail_json = detail.to_string();
        let byte_limit = self.byte_limit;
        self.with(|database, writes| {
            let position: i64 = database.query_row(
                "SELECT COUNT(*) FROM turn_step_details WHERE turn_id = ?",
                params![turn_id],
                |row| row.get(0),
            )?;
            if position >= MAX_STEPS {
                return Ok(());
            }
            database.execute(
                "INSERT INTO turn_step_details (turn_id, step_id, agent_id, thread_id, position, bytes, created_at, detail_json)
                 VALUES (?, ?, ?, ?, ?, ?, ?, ?)
                 ON CONFLICT(turn_id, step_id) DO UPDATE SET bytes = excluded.bytes, detail_json = excluded.detail_json",
                params![turn_id, step_id, agent_id, thread_id, position, bytes, codebot_db::schema::now_iso(), detail_json],
            )?;
            *writes += 1;
            if *writes % PRUNE_EVERY_WRITES == 0 {
                prune(database, byte_limit)?;
            }
            Ok(())
        })
    }

    pub fn read(&self, agent_id: &str, turn_id: &str) -> Result<Vec<Value>, String> {
        self.with(|database, _| {
            let mut statement = database.prepare(
                "SELECT detail_json FROM turn_step_details WHERE turn_id = ? AND agent_id = ? ORDER BY position",
            )?;
            let rows = statement.query_map(params![turn_id, agent_id], |row| row.get::<_, String>(0))?;
            Ok(rows
                .filter_map(Result::ok)
                .filter_map(|text| serde_json::from_str::<Value>(&text).ok())
                .filter(|detail| detail["stepId"].is_string())
                .collect())
        })
    }

    pub fn thread_of_turn(&self, turn_id: &str) -> Result<Option<String>, String> {
        self.with(|database, _| {
            let mut statement = database.prepare("SELECT thread_id FROM turn_step_details WHERE turn_id = ? LIMIT 1")?;
            let mut rows = statement.query_map(params![turn_id], |row| row.get::<_, String>(0))?;
            rows.next().transpose()
        })
    }

    pub fn read_turn(&self, agent_id: &str, turn_id: &str) -> Result<Value, String> {
        Ok(json!({ "turnId": turn_id, "steps": self.read(agent_id, turn_id)? }))
    }

    pub fn delete_thread(&self, thread_id: &str) {
        self.delete("DELETE FROM turn_step_details WHERE thread_id = ?", thread_id);
    }

    pub fn delete_agent(&self, agent_id: &str) {
        self.delete("DELETE FROM turn_step_details WHERE agent_id = ?", agent_id);
    }

    fn delete(&self, sql: &str, id: &str) {
        if let Err(error) = self.with(|database, _| database.execute(sql, params![id]).map(drop)) {
            tracing::warn!(%error, "The step details could not be deleted.");
        }
    }
}

fn stored_bytes(database: &Connection) -> rusqlite::Result<i64> {
    database.query_row("SELECT COALESCE(SUM(bytes), 0) FROM turn_step_details", [], |row| row.get(0))
}

fn prune(database: &Connection, byte_limit: i64) -> rusqlite::Result<()> {
    let mut total = stored_bytes(database)?;
    if total <= byte_limit {
        return Ok(());
    }
    let target = byte_limit as f64 * PRUNE_TARGET;
    let stale: Vec<String> = {
        let mut statement = database.prepare(
            "SELECT turn_id, SUM(bytes), MIN(created_at) AS created_at FROM turn_step_details
             GROUP BY turn_id ORDER BY created_at",
        )?;
        let turns = statement.query_map([], |row| Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?)))?;
        let mut stale = Vec::new();
        for (turn_id, bytes) in turns.filter_map(Result::ok) {
            if total as f64 <= target {
                break;
            }
            stale.push(turn_id);
            total -= bytes;
        }
        stale
    };
    let transaction = database.unchecked_transaction()?;
    for turn_id in stale {
        transaction.execute("DELETE FROM turn_step_details WHERE turn_id = ?", params![turn_id])?;
    }
    transaction.commit()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn record(turn: &str, step: &str, bytes: i64) -> Value {
        json!({
            "agentId": "a1", "threadId": "t1", "turnId": turn, "bytes": bytes,
            "detail": { "stepId": step, "input": "ls", "inputTruncated": false },
        })
    }

    #[test]
    fn steps_are_kept_in_order_per_turn_and_deleted_with_their_thread() {
        let folder = tempfile::tempdir().unwrap();
        let store = StepDetails::new(folder.path());
        store.record(&record("turn-1", "s1", 10)).unwrap();
        store.record(&record("turn-1", "s2", 10)).unwrap();
        store.record(&record("turn-2", "s1", 10)).unwrap();
        let mut changed = record("turn-1", "s1", 12);
        changed["detail"]["input"] = json!("pwd");
        store.record(&changed).unwrap();
        let read = store.read_turn("a1", "turn-1").unwrap();
        assert_eq!(read["turnId"], json!("turn-1"));
        let steps: Vec<(&str, &str)> = read["steps"]
            .as_array()
            .unwrap()
            .iter()
            .map(|step| (step["stepId"].as_str().unwrap(), step["input"].as_str().unwrap()))
            .collect();
        assert_eq!(steps, [("s1", "pwd"), ("s2", "ls")]);
        assert!(store.read("other", "turn-1").unwrap().is_empty());
        let again = StepDetails::new(folder.path());
        assert_eq!(again.read("a1", "turn-2").unwrap().len(), 1, "the steps stay after a restart");
        store.delete_thread("t1");
        assert!(store.read("a1", "turn-1").unwrap().is_empty());
        assert!(store.record(&json!({ "agentId": "a1" })).is_err());
    }

    #[test]
    fn the_oldest_turns_go_when_the_file_is_too_big() {
        let folder = tempfile::tempdir().unwrap();
        let store = StepDetails::with_limit(folder.path(), 100);
        for turn in 0..10 {
            store.record(&record(&format!("turn-{turn}"), "s1", 30)).unwrap();
        }
        drop(store);
        let reopened = StepDetails::with_limit(folder.path(), 100);
        assert!(reopened.read("a1", "turn-0").unwrap().is_empty());
        assert_eq!(reopened.read("a1", "turn-9").unwrap().len(), 1);
    }
}
