//! The agents' shared tables (port of `src/backend/agent-data/agent-tables.ts`): the tables live in `<shared root>/Data/agent-data.db`, which this module
//! creates on first use with its `codebot_metadata` owner table, exactly like the TypeScript class. Statements run on
//! the same [`Host`] the agent database process uses (authorizer, limits, error texts), here in process. The SQL of an
//! agent runs with a deadline in the host.
//!
//! The connections are closed after each call (the settings page asks rarely; nothing stays open in between).
use crate::host::{Failure, FailureKind, Host, Rows};
use crate::protocol::{Limits, Mode, Param, Request, Statement};
use serde::Serialize;
use serde_json::Value;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, PoisonError};

/// `AGENT_DATABASE_METADATA_TABLE`.
pub const METADATA_TABLE: &str = "codebot_metadata";
const DIRECTORY: &str = "Data";
const FILE_NAME: &str = "agent-data.db";
/// The tables an agent sees (`HIDDEN_TABLES`): not SQLite's own, not the owner table.
const VISIBLE_TABLES: &str = "name NOT LIKE 'sqlite~_%' ESCAPE '~' AND name <> 'codebot_metadata'";
/// `error.backend.sharedDataUnavailable`.
pub const SHARED_DATA_UNAVAILABLE: &str = "Shared data is unavailable.";

/// `AgentTableSummary`.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TableSummary {
    pub name: String,
    pub owner_agent_id: Option<String>,
    pub row_count: Option<i64>,
    pub sql: String,
}

/// `SharedTable` (the renderer's list entry).
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SharedTable {
    pub name: String,
    pub owner_agent_id: Option<String>,
    pub row_count: Option<i64>,
}

/// `AgentTablesError`: the call failed (its message is what the user sees).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TablesError(pub String);

impl std::fmt::Display for TablesError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for TablesError {}

/// `AgentDatabaseCheck<T>`: a refusal (`ok: false`) is an answer, not a failure.
pub type Check<T> = Result<T, String>;

pub const MAX_TABLES: usize = 64;
const STATEMENT_DEADLINE_MS: u64 = 5_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SchemaChange {
    Create,
    Drop,
    Alter,
}

struct State {
    host: Host,
    /// `#ready`: the Data folder and the owner table were made.
    ready: bool,
}

pub struct AgentTables {
    directory: PathBuf,
    path: String,
    deadline_ms: u64,
    /// One call at a time (the TypeScript `#schemaLock` plus the one-statement-at-a-time host).
    state: Mutex<State>,
}

/// `AGENT_DATABASE_LIMITS` (the part the host reads).
fn limits(deadline_ms: u64) -> Limits {
    Limits {
        max_rows: 500,
        max_result_bytes: 256_000,
        max_cell_chars: 2_000,
        max_page_count: 65_536,
        busy_timeout_ms: 2_000,
        deadline_ms: Some(deadline_ms),
    }
}

/// `quote(name)` inside `"…"`.
fn quote(name: &str) -> String {
    name.replace('"', "\"\"")
}

/// Node's text of a failed file call (`EACCES: permission denied, mkdir '<path>'`).
fn node_fs_message(error: &std::io::Error, syscall: &str, path: &Path) -> String {
    use std::io::ErrorKind::*;
    let (code, text) = match error.kind() {
        NotFound => ("ENOENT", "no such file or directory"),
        PermissionDenied => ("EACCES", "permission denied"),
        AlreadyExists => ("EEXIST", "file already exists"),
        NotADirectory => ("ENOTDIR", "not a directory"),
        ReadOnlyFilesystem => ("EROFS", "read-only file system"),
        StorageFull => ("ENOSPC", "no space left on device"),
        InvalidFilename => ("ENAMETOOLONG", "name too long"),
        _ => return error.to_string(),
    };
    format!("{code}: {text}, {syscall} '{}'", path.display())
}

impl AgentTables {
    /// `shared_root` is `AgentStore.sharedRoot` (`<codebot root>/Shared`).
    pub fn new(shared_root: &Path) -> Self {
        let directory = shared_root.join(DIRECTORY);
        let path = directory.join(FILE_NAME).to_string_lossy().into_owned();
        Self {
            directory,
            path,
            deadline_ms: STATEMENT_DEADLINE_MS,
            state: Mutex::new(State { host: Host::new(), ready: false }),
        }
    }

    pub fn with_deadline_ms(mut self, deadline_ms: u64) -> Self {
        self.deadline_ms = deadline_ms;
        self
    }

    pub fn path(&self) -> &str {
        &self.path
    }

    /// `list()`: every visible table, its owner and its row count (`null` when unknown).
    pub fn list(&self) -> Result<Check<Vec<TableSummary>>, TablesError> {
        let mut state = self.lock();
        let listed = self.list_in(&mut state);
        self.close(&mut state);
        listed
    }

    /// `listShared()`: the list without the SQL; a refusal is "Shared data is unavailable.".
    pub fn list_shared(&self) -> Result<Vec<SharedTable>, TablesError> {
        match self.list()? {
            Ok(tables) => Ok(tables
                .into_iter()
                .map(|table| SharedTable { name: table.name, owner_agent_id: table.owner_agent_id, row_count: table.row_count })
                .collect()),
            Err(_) => Err(TablesError(SHARED_DATA_UNAVAILABLE.into())),
        }
    }

    /// `removeAsUser(name)`: the user may remove any table (no owner check). The name matches without case and outer
    /// spaces; "There is no table called {name}." otherwise.
    pub fn remove_as_user(&self, name: &str) -> Result<(), TablesError> {
        let mut state = self.lock();
        let removed = self.remove_in(&mut state, name);
        self.close(&mut state);
        removed
    }

    pub fn query(&self, sql: &str, parameters: Vec<Param>) -> Result<Check<Rows>, TablesError> {
        self.with_open(|state| self.send(state, Mode::Read, sql, parameters, false))
    }

    pub fn execute(
        &self,
        agent_id: &str,
        sql: &str,
        parameters: Vec<Param>,
        change: Option<SchemaChange>,
    ) -> Result<Check<Rows>, TablesError> {
        self.with_open(|state| match change {
            None => self.send(state, Mode::Write, sql, parameters, false),
            Some(change) => self.change_schema(state, agent_id, sql, parameters, change),
        })
    }

    pub fn remove(&self, agent_id: &str, name: &str) -> Result<Check<String>, TablesError> {
        self.with_open(|state| {
            let table = match self.find(state, name)? {
                Ok(table) => table,
                Err(message) => return Ok(Err(message)),
            };
            if table.owner_agent_id.as_deref().is_some_and(|owner| owner != agent_id) {
                return Ok(Err(format!(
                    "{} was created by another agent. Ask that agent to remove it, or the user can remove it in agent settings.",
                    table.name
                )));
            }
            self.drop_table(state, &table.name)
        })
    }

    fn with_open<T>(
        &self,
        run: impl FnOnce(&mut State) -> Result<Check<T>, TablesError>,
    ) -> Result<Check<T>, TablesError> {
        let mut state = self.lock();
        let answer = match self.ensure(&mut state) {
            Ok(Ok(())) => run(&mut state),
            Ok(Err(message)) => Ok(Err(message)),
            Err(error) => Err(error),
        };
        self.close(&mut state);
        answer
    }

    fn change_schema(
        &self,
        state: &mut State,
        agent_id: &str,
        sql: &str,
        parameters: Vec<Param>,
        change: SchemaChange,
    ) -> Result<Check<Rows>, TablesError> {
        let existing = match self.table_names(state)? {
            Ok(names) => names,
            Err(message) => return Ok(Err(message)),
        };
        if change == SchemaChange::Create && existing.len() >= MAX_TABLES {
            return Ok(Err(format!(
                "There are already {MAX_TABLES} tables. Add columns or rows to a table that exists, or remove one you created."
            )));
        }
        let protected = self.owners(state)?.into_iter().filter(|(_, owner)| owner != agent_id).map(|(table, _)| table).collect();
        let written = self.run_guarded(state, Mode::Write, sql, parameters, false, protected).map_err(|failure| failure.message);
        if written.is_ok() {
            self.forget_removed_tables(state)?;
            self.claim_new_tables(state, agent_id, &existing)?;
        }
        Ok(written)
    }

    fn table_names(&self, state: &mut State) -> Result<Check<Vec<String>>, TablesError> {
        let sql = format!("SELECT name FROM sqlite_master WHERE type = 'table' AND {VISIBLE_TABLES}");
        let names = self.send(state, Mode::Read, &sql, vec![], false)?;
        Ok(names.map(|rows| rows.rows.iter().map(|row| js_string(row.first())).collect()))
    }

    fn claim_new_tables(&self, state: &mut State, agent_id: &str, existing: &[String]) -> Result<(), TablesError> {
        let sql = format!(
            "INSERT OR IGNORE INTO {METADATA_TABLE} (table_name, owner_agent_id, created_at) SELECT name, ?, ? FROM sqlite_master WHERE type = 'table' AND {VISIBLE_TABLES} AND name NOT IN (SELECT value FROM json_each(?))"
        );
        let parameters = [agent_id.to_owned(), crate::schema::now_iso(), Value::from(existing.to_vec()).to_string()];
        self.send(state, Mode::Write, &sql, parameters.into_iter().map(Param::Text).collect(), true).map(drop)
    }

    fn find(&self, state: &mut State, name: &str) -> Result<Check<TableSummary>, TablesError> {
        let wanted = codebot_js_trim(name).to_lowercase();
        Ok(self.list_in(state)?.and_then(|tables| {
            tables
                .into_iter()
                .find(|table| table.name.to_lowercase() == wanted)
                .ok_or_else(|| format!("There is no table called {name}."))
        }))
    }

    fn drop_table(&self, state: &mut State, name: &str) -> Result<Check<String>, TablesError> {
        let dropped = self.send(state, Mode::Write, &format!("DROP TABLE \"{}\"", quote(name)), vec![], true)?;
        if let Err(message) = dropped {
            return Ok(Err(message));
        }
        self.forget_removed_tables(state)?;
        Ok(Ok(name.to_owned()))
    }

    fn remove_in(&self, state: &mut State, name: &str) -> Result<(), TablesError> {
        let table = self.find(state, name)?.map_err(TablesError)?;
        self.drop_table(state, &table.name)?.map(drop).map_err(TablesError)
    }

    fn list_in(&self, state: &mut State) -> Result<Check<Vec<TableSummary>>, TablesError> {
        if let Err(message) = self.ensure(state)? {
            return Ok(Err(message));
        }
        let schema = self.send(
            state,
            Mode::Read,
            &format!("SELECT name, sql FROM sqlite_master WHERE type = 'table' AND {VISIBLE_TABLES} ORDER BY name"),
            vec![],
            false,
        )?;
        let schema = match schema {
            Ok(rows) => rows,
            Err(message) => return Ok(Err(message)),
        };
        let names: Vec<String> = schema.rows.iter().map(|row| js_string(row.first())).collect();
        let owners = self.owners(state)?;
        let counts = self.row_counts(state, &names)?;
        Ok(Ok(schema
            .rows
            .iter()
            .map(|row| {
                let name = js_string(row.first());
                TableSummary {
                    owner_agent_id: owners.get(&name).cloned(),
                    row_count: counts.get(&name).copied(),
                    sql: match row.get(1) {
                        None | Some(Value::Null) => String::new(),
                        cell => js_string(cell),
                    },
                    name,
                }
            })
            .collect()))
    }

    /// `#owners()`: the owner of each table that has one (an empty owner is none); unreadable means none.
    fn owners(&self, state: &mut State) -> Result<HashMap<String, String>, TablesError> {
        let sql = format!("SELECT table_name, owner_agent_id FROM {METADATA_TABLE}");
        let mut owners = HashMap::new();
        if let Ok(rows) = self.send(state, Mode::Read, &sql, vec![], false)? {
            for row in rows.rows {
                if let (Some(Value::String(table)), Some(Value::String(owner))) = (row.first(), row.get(1))
                    && !owner.is_empty()
                {
                    owners.insert(table.clone(), owner.clone());
                }
            }
        }
        Ok(owners)
    }

    /// `#rowCounts(names)`: one `COUNT(*)` per table in one statement; unreadable means unknown.
    fn row_counts(&self, state: &mut State, names: &[String]) -> Result<HashMap<String, i64>, TablesError> {
        let mut counts = HashMap::new();
        if names.is_empty() {
            return Ok(counts);
        }
        let sql = names
            .iter()
            .map(|name| format!("SELECT ? AS name, COUNT(*) AS row_count FROM \"{}\"", quote(name)))
            .collect::<Vec<_>>()
            .join(" UNION ALL ");
        let parameters = names.iter().map(|name| Param::Text(name.clone())).collect();
        if let Ok(rows) = self.send(state, Mode::Read, &sql, parameters, false)? {
            for row in rows.rows {
                if let (Some(Value::String(name)), Some(Value::Number(count))) = (row.first(), row.get(1))
                    && let Some(count) = count.as_i64()
                {
                    counts.insert(name.clone(), count);
                }
            }
        }
        Ok(counts)
    }

    /// `#forgetRemovedTables()`: owners of tables that are gone are forgotten (a refusal is ignored).
    fn forget_removed_tables(&self, state: &mut State) -> Result<(), TablesError> {
        let sql = format!(
            "DELETE FROM {METADATA_TABLE} WHERE table_name NOT IN (SELECT name FROM sqlite_master WHERE type = 'table')"
        );
        self.send(state, Mode::Write, &sql, vec![], true).map(drop)
    }

    /// `#ensure()` / `#provision()`: the Data folder (private), the file with its owner table (private).
    fn ensure(&self, state: &mut State) -> Result<Check<()>, TablesError> {
        if state.ready {
            return Ok(Ok(()));
        }
        create_private_dir(&self.directory).map_err(|error| TablesError(node_fs_message(&error, "mkdir", &self.directory)))?;
        if let Err(message) = self.run(state, Mode::Write, &create_metadata(), vec![], true) {
            return Ok(Err(message.message));
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(&self.path, std::fs::Permissions::from_mode(0o600));
        }
        state.ready = true;
        Ok(Ok(()))
    }

    /// `#send`: a statement; when the file went away under a ready table set, it is made again and the statement
    /// runs once more.
    fn send(
        &self,
        state: &mut State,
        mode: Mode,
        sql: &str,
        parameters: Vec<Param>,
        provision: bool,
    ) -> Result<Check<Rows>, TablesError> {
        match self.run(state, mode, sql, parameters.clone(), provision) {
            Ok(rows) => Ok(Ok(rows)),
            Err(failure) if failure.kind == FailureKind::Missing && !provision => {
                self.close(state);
                state.ready = false;
                if let Err(message) = self.ensure(state)? {
                    return Ok(Err(message));
                }
                Ok(self.run(state, mode, sql, parameters, provision).map_err(|failure| failure.message))
            }
            Err(failure) => Ok(Err(failure.message)),
        }
    }

    fn run(&self, state: &mut State, mode: Mode, sql: &str, parameters: Vec<Param>, provision: bool) -> Result<Rows, Failure> {
        self.run_guarded(state, mode, sql, parameters, provision, Vec::new())
    }

    fn run_guarded(
        &self,
        state: &mut State,
        mode: Mode,
        sql: &str,
        parameters: Vec<Param>,
        provision: bool,
        protected_tables: Vec<String>,
    ) -> Result<Rows, Failure> {
        state.host.execute(&Request::Statement(Box::new(Statement {
            id: 0,
            database_path: self.path.clone(),
            mode,
            provision,
            protected_tables,
            sql: sql.to_owned(),
            parameters,
            limits: limits(self.deadline_ms),
        })))
    }

    fn close(&self, state: &mut State) {
        let _ = state.host.execute(&Request::Close { id: 0, database_path: self.path.clone() });
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

fn create_metadata() -> String {
    format!(
        "CREATE TABLE IF NOT EXISTS {METADATA_TABLE} (table_name TEXT PRIMARY KEY, owner_agent_id TEXT NOT NULL, created_at TEXT NOT NULL)"
    )
}

/// Copies the tables that `agents` made in the file of `earlier_root` to the file of `shared_root`. A table that is
/// there already stays as it is, and the earlier file does not change. Gives the names of the copied tables; one that
/// cannot be copied is left out.
pub fn copy_tables(earlier_root: &Path, shared_root: &Path, agents: &[String]) -> Result<Vec<String>, String> {
    let earlier = earlier_root.join(DIRECTORY).join(FILE_NAME);
    if agents.is_empty() || !earlier.is_file() {
        return Ok(Vec::new());
    }
    let directory = shared_root.join(DIRECTORY);
    create_private_dir(&directory).map_err(|error| node_fs_message(&error, "mkdir", &directory))?;
    let copy = || -> rusqlite::Result<Vec<String>> {
        let db = rusqlite::Connection::open(directory.join(FILE_NAME))?;
        db.busy_timeout(std::time::Duration::from_secs(5))?;
        db.pragma_update(None, "foreign_keys", false)?;
        db.execute("ATTACH DATABASE ? AS earlier", [earlier.to_string_lossy()])?;
        db.execute_batch(&create_metadata())?;
        let names: Vec<String> = db
            .prepare(&format!(
                "SELECT table_name FROM earlier.{METADATA_TABLE} WHERE owner_agent_id IN (SELECT value FROM json_each(?)) AND table_name NOT IN (SELECT name FROM main.sqlite_master WHERE type = 'table') ORDER BY table_name"
            ))?
            .query_map([Value::from(agents.to_vec()).to_string()], |row| row.get(0))?
            .collect::<rusqlite::Result<_>>()?;
        Ok(names.into_iter().filter(|name| copy_table(&db, name).is_ok()).collect())
    };
    copy().map_err(|error| error.to_string())
}

/// The table, its rows, its indexes and triggers, and its owner.
fn copy_table(db: &rusqlite::Connection, name: &str) -> rusqlite::Result<()> {
    let texts = |sql: &str| -> rusqlite::Result<Vec<String>> {
        db.prepare(sql)?.query_map([name], |row| row.get(0))?.collect()
    };
    let made = texts("SELECT sql FROM earlier.sqlite_master WHERE tbl_name = ? AND sql IS NOT NULL ORDER BY type <> 'table', type <> 'index'")?;
    let columns = texts("SELECT name FROM pragma_table_xinfo(?, 'earlier') WHERE hidden = 0")?;
    let columns = columns.iter().map(|column| format!("\"{}\"", quote(column))).collect::<Vec<_>>().join(", ");
    let table = quote(name);
    let work = db.unchecked_transaction()?;
    let (create, others) = made.split_first().ok_or(rusqlite::Error::QueryReturnedNoRows)?;
    work.execute_batch(create)?;
    work.execute_batch(&format!("INSERT INTO main.\"{table}\" ({columns}) SELECT {columns} FROM earlier.\"{table}\""))?;
    for statement in others {
        work.execute_batch(statement)?;
    }
    work.execute(&format!("INSERT INTO main.{METADATA_TABLE} SELECT * FROM earlier.{METADATA_TABLE} WHERE table_name = ?"), [name])?;
    work.commit()
}

/// `String(value)` of a result cell.
fn js_string(value: Option<&Value>) -> String {
    match value {
        Some(Value::String(text)) => text.clone(),
        Some(Value::Null) => "null".into(),
        Some(other) => other.to_string(),
        None => "undefined".into(),
    }
}

/// `String.prototype.trim` (the JavaScript white space set).
fn codebot_js_trim(text: &str) -> &str {
    text.trim_matches(crate::store::is_js_whitespace)
}

/// `mkdir(directory, { recursive: true, mode: 0o700 })`: new folders are private; an existing folder keeps its mode.
fn create_private_dir(directory: &Path) -> std::io::Result<()> {
    let mut builder = std::fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder.create(directory)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn agent_write(tables: &AgentTables, sql: &str, parameters: Vec<Param>) {
        let mut state = tables.lock();
        tables.ensure(&mut state).expect("ensure").expect("ready");
        tables.run(&mut state, Mode::Write, sql, parameters, true).expect("write");
        tables.close(&mut state);
    }

    #[test]
    fn a_new_folder_gets_the_file_and_an_empty_list() {
        let root = tempfile::tempdir().expect("temp");
        let tables = AgentTables::new(&root.path().join("Shared"));
        assert_eq!(tables.list_shared(), Ok(vec![]));
        let file = root.path().join("Shared/Data/agent-data.db");
        assert!(file.is_file());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(std::fs::metadata(&file).expect("file").permissions().mode() & 0o777, 0o600);
            let folder = std::fs::metadata(root.path().join("Shared/Data")).expect("folder");
            assert_eq!(folder.permissions().mode() & 0o777, 0o700);
        }
    }

    #[test]
    fn tables_list_with_owner_and_rows_and_the_user_removes_any() {
        let root = tempfile::tempdir().expect("temp");
        let tables = AgentTables::new(root.path());
        agent_write(&tables, "CREATE TABLE \"Notes \"\"x\"\"\" (id INTEGER)", vec![]);
        agent_write(&tables, "INSERT INTO \"Notes \"\"x\"\"\" VALUES (1), (2)", vec![]);
        agent_write(&tables, "CREATE TABLE plain (id INTEGER)", vec![]);
        agent_write(
            &tables,
            "INSERT INTO codebot_metadata VALUES (?, ?, ?), (?, ?, ?)",
            ["Notes \"x\"", "agent-1", "t", "plain", "", "t"].into_iter().map(|v| Param::Text(v.into())).collect(),
        );
        assert_eq!(
            tables.list_shared(),
            Ok(vec![
                SharedTable { name: "Notes \"x\"".into(), owner_agent_id: Some("agent-1".into()), row_count: Some(2) },
                SharedTable { name: "plain".into(), owner_agent_id: None, row_count: Some(0) },
            ])
        );
        assert_eq!(tables.remove_as_user("  NOTES \"X\" "), Ok(()));
        assert_eq!(tables.remove_as_user("gone"), Err(TablesError("There is no table called gone.".into())));
        let listed = tables.list().expect("list").expect("ok");
        assert_eq!(listed.iter().map(|t| t.name.as_str()).collect::<Vec<_>>(), ["plain"]);
        assert_eq!(listed[0].sql, "CREATE TABLE plain (id INTEGER)");
        // The owner row of the removed table is gone.
        let mut state = tables.lock();
        let rows = tables.run(&mut state, Mode::Read, "SELECT table_name FROM codebot_metadata", vec![], false).expect("read");
        assert_eq!(rows.rows, vec![vec![Value::String("plain".into())]]);
    }

    fn texts(values: &[&str]) -> Vec<Param> {
        values.iter().map(|value| Param::Text((*value).into())).collect()
    }

    #[test]
    fn an_agent_makes_fills_reads_and_removes_its_table() {
        let root = tempfile::tempdir().expect("temp");
        let tables = AgentTables::new(root.path());
        let made = tables.execute("ada", "CREATE TABLE plants (name TEXT)", vec![], Some(SchemaChange::Create));
        assert!(made.expect("create").is_ok());
        let written = tables.execute("bo", "INSERT INTO plants VALUES (?), (?)", texts(&["fern", "moss"]), None);
        assert_eq!(written.expect("insert").expect("rows").changes, 2);
        let read = tables.query("SELECT name FROM plants WHERE name = ?", texts(&["moss"])).expect("query").expect("rows");
        assert_eq!((read.columns, read.rows), (vec!["name".to_owned()], vec![vec![Value::from("moss")]]));
        let listed = tables.list().expect("list").expect("tables");
        assert_eq!(listed[0].owner_agent_id.as_deref(), Some("ada"));
        assert!(tables.remove("bo", "plants").expect("remove").expect_err("refused").contains("created by another agent"));
        assert_eq!(tables.remove("ada", " PLANTS "), Ok(Ok("plants".into())));
        assert_eq!(tables.remove("ada", "plants"), Ok(Err("There is no table called plants.".into())));
    }

    #[test]
    fn an_agent_cannot_change_the_table_of_another_agent() {
        let root = tempfile::tempdir().expect("temp");
        let tables = AgentTables::new(root.path());
        tables.execute("ada", "CREATE TABLE plants (name TEXT)", vec![], Some(SchemaChange::Create)).expect("run").expect("made");
        for (sql, change) in [
            ("DROP TABLE plants", SchemaChange::Drop),
            ("ALTER TABLE plants RENAME TO mine", SchemaChange::Alter),
        ] {
            let refused = tables.execute("bo", sql, vec![], Some(change)).expect("run").expect_err("refused");
            assert!(refused.contains("a table another agent created cannot be dropped"), "{refused}");
        }
        tables.execute("ada", "ALTER TABLE plants RENAME TO trees", vec![], Some(SchemaChange::Alter)).expect("run").expect("renamed");
        let listed = tables.list().expect("list").expect("tables");
        assert_eq!((listed[0].name.as_str(), listed[0].owner_agent_id.as_deref()), ("trees", Some("ada")));
    }

    #[test]
    fn the_tables_of_some_agents_are_copied_to_another_file() {
        let root = tempfile::tempdir().expect("temp");
        let (earlier, own) = (root.path().join("a"), root.path().join("b"));
        let first = AgentTables::new(&earlier);
        let make = |tables: &AgentTables, agent: &str, sql: &str| {
            tables.execute(agent, sql, vec![], Some(SchemaChange::Create)).expect("run").expect("made")
        };
        let add = |tables: &AgentTables, agent: &str, sql: &str| tables.execute(agent, sql, vec![], None).expect("run").expect("added");
        make(&first, "ada", "CREATE TABLE \"plant list\" (id INTEGER PRIMARY KEY, name TEXT, long INTEGER AS (length(name)))");
        make(&first, "ada", "CREATE UNIQUE INDEX one_name ON \"plant list\" (name)");
        add(&first, "ada", "INSERT INTO \"plant list\" (id, name) VALUES (7, 'Rose'), (9, 'Fern')");
        make(&first, "bo", "CREATE TABLE salaries (amount INTEGER)");
        make(&first, "ada", "CREATE TABLE trees (name TEXT)");
        let second = AgentTables::new(&own);
        make(&second, "ada", "CREATE TABLE trees (name TEXT, height INTEGER)");
        assert_eq!(copy_tables(&earlier, &own, &["ada".into()]), Ok(vec!["plant list".to_string()]));
        let rows = second.query("SELECT id, name, long FROM \"plant list\" ORDER BY id", vec![]).expect("run").expect("rows");
        assert_eq!(json!(rows.rows), json!([[7, "Rose", 4], [9, "Fern", 4]]));
        let twice = second.execute("ada", "INSERT INTO \"plant list\" (name) VALUES ('Rose')", vec![], None);
        assert!(twice.expect("run").is_err(), "the index came along");
        let listed: Vec<_> = second.list_shared().expect("list").into_iter().map(|table| (table.name, table.owner_agent_id)).collect();
        assert_eq!(listed, [("plant list".to_string(), Some("ada".to_string())), ("trees".into(), Some("ada".into()))]);
        assert_eq!(first.list_shared().expect("list").len(), 3);
        assert_eq!(copy_tables(&root.path().join("none"), &own, &["ada".into()]), Ok(vec![]));
    }

    #[test]
    fn a_statement_with_no_end_is_stopped_and_the_tables_still_work() {
        let root = tempfile::tempdir().expect("temp");
        let tables = AgentTables::new(root.path()).with_deadline_ms(200);
        tables.execute("ada", "CREATE TABLE numbers (n)", vec![], Some(SchemaChange::Create)).expect("run").expect("made");
        let endless = "WITH RECURSIVE c(n) AS (SELECT 1 UNION ALL SELECT n + 1 FROM c)";
        let read = tables.query(&format!("{endless} SELECT count(*) FROM c"), vec![]).expect("run").expect_err("stopped");
        assert!(read.contains("ran longer than allowed"), "{read}");
        let write = tables.execute("ada", &format!("{endless} INSERT INTO numbers SELECT n FROM c"), vec![], None);
        assert!(write.expect("run").expect_err("stopped").contains("ran longer than allowed"));
        let count = tables.query("SELECT count(*) FROM numbers", vec![]).expect("run").expect("rows");
        assert_eq!(count.rows, vec![vec![Value::from(0)]]);
    }

    #[test]
    fn a_deleted_file_is_made_again() {
        let root = tempfile::tempdir().expect("temp");
        let tables = AgentTables::new(root.path());
        agent_write(&tables, "CREATE TABLE t (id INTEGER)", vec![]);
        std::fs::remove_file(tables.path()).expect("remove");
        assert_eq!(tables.list_shared(), Ok(vec![]));
        assert!(Path::new(tables.path()).is_file());
    }

    #[test]
    fn an_unreadable_file_is_unavailable() {
        let root = tempfile::tempdir().expect("temp");
        let tables = AgentTables::new(root.path());
        std::fs::create_dir_all(root.path().join("Data")).expect("folder");
        std::fs::write(tables.path(), b"not a database at all, just some text that is long enough").expect("write");
        assert_eq!(tables.list_shared(), Err(TablesError(SHARED_DATA_UNAVAILABLE.into())));
        assert_eq!(tables.remove_as_user("t"), Err(TablesError("file is not a database".into())));
    }

    #[test]
    fn a_blocked_folder_reports_the_node_text() {
        let root = tempfile::tempdir().expect("temp");
        std::fs::write(root.path().join("Shared"), b"a file").expect("write");
        let tables = AgentTables::new(&root.path().join("Shared"));
        let error = tables.list_shared().expect_err("blocked");
        assert!(error.0.starts_with("ENOTDIR: not a directory, mkdir '") || error.0.starts_with("EEXIST: "), "{error}");
    }
}
