//! Rust-owned `codebot.db`: open (pragmas, functions, migrations) and the event-log `dispatch`.
//! Port of `DatabaseCore` in `src/backend/database/database-core.ts`.

use crate::schema::{
    DbError, MigrationOptions, Result, assert_quick_check_result, migrate_codebot_database, migrate_project_tables,
    with_transaction,
};
use rusqlite::functions::FunctionFlags;
use rusqlite::{Connection, OptionalExtension};
use serde_json::Value;
use std::path::{Path, PathBuf};

pub const COLLAPSE_WHITESPACE_FUNCTION: &str = "codebot_collapse_whitespace";
pub const LOWERCASE_FUNCTION: &str = "codebot_lowercase";

/// JS `\s`: differs from `char::is_whitespace` (JS has U+FEFF, Rust has U+0085).
pub fn is_js_whitespace(c: char) -> bool {
    matches!(
        c,
        '\u{9}'..='\u{d}' | ' ' | '\u{a0}' | '\u{1680}' | '\u{2000}'..='\u{200a}' | '\u{2028}' | '\u{2029}' | '\u{202f}' | '\u{205f}' | '\u{3000}' | '\u{feff}'
    )
}

fn collapse_whitespace(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    let mut in_run = false;
    for c in value.chars() {
        if is_js_whitespace(c) {
            if !in_run {
                out.push(' ');
            }
            in_run = true;
        } else {
            in_run = false;
            out.push(c);
        }
    }
    out
}

/// One event to append, like `OrchestrationEventInput`. `payload` is already-serialized JSON text
/// (so the caller controls key order, like `JSON.stringify`).
pub struct EventInput {
    pub aggregate_type: String,
    pub aggregate_id: String,
    pub event_type: String,
    pub payload_json: String,
    pub occurred_at: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DatabaseSize {
    pub bytes: i64,
    pub free_bytes: i64,
}

pub struct CodeBotDb {
    pub path: PathBuf,
    conn: Connection,
    /// Remembered sequence of the last streamed event per (thread, event type, message), like the TS writer's map.
    pub streamed_events: std::cell::RefCell<StreamedEvents>,
    pub compaction: std::cell::RefCell<crate::thread_replay::CompactionState>,
    /// `#sequenceReservedThrough` and `#lastReservedSequence` of `DatabaseCore.reserveSequence`.
    reserved_sequence: std::cell::Cell<(i64, i64)>,
}

/// `RESERVED_SEQUENCE_BLOCK`: the revisions that one reservation sets aside in `sqlite_sequence`.
const RESERVED_SEQUENCE_BLOCK: i64 = 256;

/// At most 1024 entries; the oldest set goes first (`StreamedEventSequences`).
#[derive(Default)]
pub struct StreamedEvents {
    entries: std::collections::HashMap<String, (u64, i64)>,
    counter: u64,
}

impl StreamedEvents {
    pub fn get(&self, key: &str) -> Option<i64> {
        self.entries.get(key).map(|(_, sequence)| *sequence)
    }

    pub fn set(&mut self, key: String, sequence: i64) {
        self.counter += 1;
        self.entries.insert(key, (self.counter, sequence));
        if self.entries.len() > 1024
            && let Some(oldest) = self.entries.iter().min_by_key(|(_, (order, _))| *order).map(|(k, _)| k.clone())
        {
            self.entries.remove(&oldest);
        }
    }
}

fn wal_path(user_data_path: &Path) -> PathBuf {
    user_data_path.join("codebot.db-wal")
}

fn was_closed_cleanly(user_data_path: &Path) -> bool {
    !wal_path(user_data_path).exists()
}

impl CodeBotDb {
    /// `DatabaseCore.initialize`: create the folder, open, set pragmas and functions, migrate.
    pub fn open(user_data_path: &Path) -> Result<CodeBotDb> {
        Self::open_with(user_data_path, &MigrationOptions::default())
    }

    pub fn open_for_app(user_data_path: &Path, app_version: &str) -> Result<CodeBotDb> {
        let closed_cleanly = was_closed_cleanly(user_data_path);
        crate::backup::backup_before_upgrade(user_data_path, app_version)?;
        Self::open_known(user_data_path, closed_cleanly, &MigrationOptions::default())
    }

    pub fn open_with(user_data_path: &Path, options: &MigrationOptions) -> Result<CodeBotDb> {
        Self::open_known(user_data_path, was_closed_cleanly(user_data_path), options)
    }

    fn open_known(user_data_path: &Path, closed_cleanly: bool, options: &MigrationOptions) -> Result<CodeBotDb> {
        // TS `mkdir(dirname(path), { recursive: true, mode: 0o700 })`: every folder it makes is 0700, a folder that
        // exists keeps its mode (Electron's user data folder stays 0755).
        let mut folder = std::fs::DirBuilder::new();
        folder.recursive(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            folder.mode(0o700);
        }
        folder.create(user_data_path)?;
        let path = user_data_path.join("codebot.db");
        let wal = wal_path(user_data_path);
        let conn = Connection::open(&path)?;
        match Self::configure(&conn, closed_cleanly, options) {
            Ok(()) => {}
            Err(error) => {
                drop(conn);
                // An empty -wal makes the next start run the integrity check (TS appends "" to it).
                let _ = std::fs::OpenOptions::new().create(true).append(true).open(&wal);
                return Err(error);
            }
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600))?;
        }
        Ok(CodeBotDb { path, conn, streamed_events: Default::default(), compaction: Default::default(), reserved_sequence: Default::default() })
    }

    fn configure(conn: &Connection, closed_cleanly: bool, options: &MigrationOptions) -> Result<()> {
        // `PRAGMA journal_mode` returns a row; `execute_batch` accepts that.
        conn.execute_batch("PRAGMA journal_mode = WAL")?;
        conn.execute_batch("PRAGMA foreign_keys = ON")?;
        conn.execute_batch("PRAGMA busy_timeout = 5000")?;
        conn.execute_batch("PRAGMA synchronous = NORMAL")?;
        conn.execute_batch("PRAGMA checkpoint_fullfsync = ON")?;
        register_functions(conn)?;
        // After an unclean close the migration step runs `quick_check` (TS may use a separate probe first).
        migrate_codebot_database(
            conn,
            &MigrationOptions { closed_cleanly, ..options.clone() },
        )?;
        migrate_project_tables(conn, options.applied_at.as_deref())?;
        Ok(())
    }

    pub fn close(self) -> Result<()> {
        self.conn.close().map_err(|(_, error)| DbError::Sqlite(error))
    }

    pub fn size(&self) -> Result<DatabaseSize> {
        let pragma = |name: &str| self.conn.query_row(&format!("PRAGMA {name}"), [], |row| row.get::<_, i64>(0));
        let page = pragma("page_size")?;
        Ok(DatabaseSize { bytes: pragma("page_count")? * page, free_bytes: pragma("freelist_count")? * page })
    }

    pub fn connection(&self) -> &Connection {
        &self.conn
    }

    /// `DatabaseCore.reserveSequence` (`reserveConversationRevision`): the next conversation revision, taken in blocks
    /// of 256 from `sqlite_sequence` so that revisions sent to clients stay above what a crash could lose (the event
    /// log continues after the block). Only the moves of the block touch the database.
    pub fn reserve_conversation_revision(&self) -> Result<i64> {
        let (reserved_through, last) = self.reserved_sequence.get();
        let stored: i64 = self
            .conn
            .query_row("SELECT seq FROM sqlite_sequence WHERE name = 'orchestration_events'", [], |row| row.get(0))
            .optional()?
            .unwrap_or(0);
        let next = (if stored > reserved_through { stored } else { last }) + 1;
        let mut through = reserved_through;
        if next > reserved_through {
            through = next + RESERVED_SEQUENCE_BLOCK - 1;
            with_transaction(&self.conn, || {
                let moved = self.conn.execute("UPDATE sqlite_sequence SET seq = ?1 WHERE name = 'orchestration_events'", [through])?;
                if moved == 0 {
                    self.conn.execute("INSERT INTO sqlite_sequence (name, seq) VALUES ('orchestration_events', ?1)", [through])?;
                }
                Ok(())
            })?;
        }
        self.reserved_sequence.set((through, next));
        Ok(next)
    }

    /// `DatabaseCore.dispatch`: append events and run `project` in one transaction. A repeated
    /// `command_id` returns the stored result and does nothing.
    pub fn dispatch<T: serde::Serialize>(
        &self,
        command_id: &str,
        events: &[EventInput],
        project: impl FnOnce(&CodeBotDb, &[i64]) -> Result<T>,
    ) -> Result<DispatchOutcome<T>> {
        if let Some(result) = self.command_result(command_id)? {
            return Ok(DispatchOutcome::Replayed(result));
        }
        let value = with_transaction(&self.conn, || {
            let mut sequences = Vec::with_capacity(events.len());
            for event in events {
                let occurred_at = event.occurred_at.clone().unwrap_or_else(crate::schema::now_iso);
                self.conn
                    .prepare_cached(
                        "INSERT INTO orchestration_events (
          event_id, command_id, aggregate_type, aggregate_id, event_type, occurred_at, payload_json
        ) VALUES (?, ?, ?, ?, ?, ?, ?)",
                    )?
                    .execute(rusqlite::params![
                        uuid::Uuid::new_v4().to_string(),
                        command_id,
                        event.aggregate_type,
                        event.aggregate_id,
                        event.event_type,
                        occurred_at,
                        event.payload_json
                    ])?;
                sequences.push(self.conn.last_insert_rowid());
            }
            let result = project(self, &sequences)?;
            let keeps_event = self
                .conn
                .prepare_cached("SELECT 1 FROM orchestration_events WHERE command_id = ? LIMIT 1")?
                .exists([command_id])?;
            if keeps_event {
                self.conn
                    .prepare_cached(
                        "INSERT INTO orchestration_command_receipts
            (command_id, accepted_at, first_sequence, last_sequence, result_json)
           VALUES (?, ?, ?, ?, ?)",
                    )?
                    .execute(rusqlite::params![
                        command_id,
                        crate::schema::now_iso(),
                        sequences.first().copied().unwrap_or(0),
                        sequences.last().copied().unwrap_or(0),
                        serde_json::to_string(&result).map_err(|e| DbError::Message(e.to_string()))?
                    ])?;
            }
            Ok(result)
        })?;
        Ok(DispatchOutcome::Done(value))
    }

    /// `commandResult`: the JSON stored for a command, if any.
    pub fn command_result(&self, command_id: &str) -> Result<Option<Value>> {
        let text: Option<String> = self
            .conn
            .prepare_cached("SELECT result_json FROM orchestration_command_receipts WHERE command_id = ?")?
            .query_row([command_id], |row| row.get(0))
            .optional()?;
        match text {
            None => Ok(None),
            Some(text) => crate::line_json::parse_stored(&text).map(Some),
        }
    }

    pub fn first_command_of(&self, aggregate_type: &str, aggregate_id: &str) -> Result<Option<String>> {
        let first = self
            .conn
            .prepare_cached("SELECT command_id FROM orchestration_events WHERE aggregate_type = ? AND aggregate_id = ? ORDER BY sequence LIMIT 1")?
            .query_row([aggregate_type, aggregate_id], |row| row.get(0))
            .optional()?;
        Ok(first)
    }

    pub fn delete_events_and_receipt(&self, command_id: &str) -> Result<()> {
        with_transaction(&self.conn, || {
            self.conn.execute("DELETE FROM orchestration_events WHERE command_id = ?", [command_id])?;
            self.conn.execute("DELETE FROM orchestration_command_receipts WHERE command_id = ?", [command_id])?;
            Ok(())
        })
    }

    pub fn has_aggregate_events(&self, aggregate_type: &str, aggregate_id: &str) -> Result<bool> {
        Ok(self
            .conn
            .prepare_cached("SELECT 1 FROM orchestration_events WHERE aggregate_type = ? AND aggregate_id = ? LIMIT 1")?
            .exists([aggregate_type, aggregate_id])?)
    }

    /// Run an integrity probe result through the same check as TS (`assertQuickCheckResult`).
    pub fn assert_quick_check(problems: &[String]) -> Result<()> {
        assert_quick_check_result(problems)
    }
}

pub enum DispatchOutcome<T> {
    /// The command ran now; the value is what `project` returned.
    Done(T),
    /// The command id was already stored; this is the stored JSON result.
    Replayed(Value),
}

fn register_functions(conn: &Connection) -> Result<()> {
    use rusqlite::types::Value as Sql;
    let flags = FunctionFlags::SQLITE_UTF8 | FunctionFlags::SQLITE_DETERMINISTIC;
    conn.create_scalar_function(COLLAPSE_WHITESPACE_FUNCTION, 1, flags, |ctx| {
        Ok(match ctx.get::<Sql>(0)? {
            Sql::Text(text) => Sql::Text(collapse_whitespace(&text)),
            other => other,
        })
    })?;
    // TS `value.toLocaleLowerCase()`: the locale rules of the request (`crate::case`; fixed for one statement, and the
    // function is used in queries only, never in the schema).
    conn.create_scalar_function(LOWERCASE_FUNCTION, 1, flags, |ctx| {
        Ok(match ctx.get::<Sql>(0)? {
            Sql::Text(text) => Sql::Text(crate::case::lowercase(&text)),
            other => other,
        })
    })?;
    Ok(())
}

#[cfg(all(test, unix))]
mod folder_mode_tests {
    use super::CodeBotDb;
    use std::os::unix::fs::PermissionsExt;

    fn mode(path: &std::path::Path) -> u32 {
        std::fs::metadata(path).expect("folder").permissions().mode() & 0o777
    }

    /// `mkdir(dirname(path), { recursive: true, mode: 0o700 })`: a folder that exists keeps its mode, every folder
    /// the open makes is 0700.
    #[test]
    fn open_keeps_the_mode_of_an_existing_folder_and_makes_new_folders_private() {
        let root = tempfile::tempdir().expect("temp");
        let existing = root.path().join("existing");
        std::fs::create_dir(&existing).expect("mkdir");
        std::fs::set_permissions(&existing, std::fs::Permissions::from_mode(0o755)).expect("chmod");
        drop(CodeBotDb::open(&existing).expect("open existing"));
        assert_eq!(mode(&existing), 0o755);

        let nested = root.path().join("made").join("user-data");
        drop(CodeBotDb::open(&nested).expect("open new"));
        assert_eq!(mode(&nested), 0o700);
        assert_eq!(mode(&root.path().join("made")), 0o700);
        assert_eq!(mode(&nested.join("codebot.db")), 0o600);
    }
}
