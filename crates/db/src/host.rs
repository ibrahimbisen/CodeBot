//! Connection cache and statement execution (port of agent-database-host.ts).

use crate::authorizer::{AuthState, authorize};
use crate::protocol::{Limits, Mode, Param, Request, Statement};
use rusqlite::config::DbConfig;
use rusqlite::fallible_iterator::FallibleIterator;
use rusqlite::hooks::AuthContext;
use rusqlite::limits::Limit;
use rusqlite::types::ValueRef;
use rusqlite::{Batch, Connection, OpenFlags};
use serde_json::{Number, Value, json};
use std::collections::HashMap;
use std::path::Path;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

const SCHEMA_VERSION: i64 = 1;
const MAX_OPEN_DATABASES: usize = 8;
const SQLITE_BUSY: i64 = 5;
const SQLITE_INTERRUPT: i64 = 9;
const SQLITE_FULL: i64 = 13;
const SQLITE_READONLY: i64 = 8;
const SQLITE_READONLY_ROLLBACK: i64 = 776;
const MAX_SAFE_INTEGER: i64 = 9_007_199_254_740_991;
const DEADLINE_CHECK_STEPS: i32 = 10_000;
const DEADLINE_MAX_VALUE_BYTES: i32 = 64 * 1024 * 1024;
const DEADLINE_MAX_PATTERN_BYTES: i32 = 1_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FailureKind {
    Sqlite,
    NotAuthorized,
    SizeLimit,
    Busy,
    Missing,
    NewerSchema,
    Internal,
}

impl FailureKind {
    pub fn as_str(self) -> &'static str {
        match self {
            FailureKind::Sqlite => "sqlite",
            FailureKind::NotAuthorized => "not-authorized",
            FailureKind::SizeLimit => "size-limit",
            FailureKind::Busy => "busy",
            FailureKind::Missing => "missing",
            FailureKind::NewerSchema => "newer-schema",
            FailureKind::Internal => "internal",
        }
    }
}

#[derive(Debug, Clone)]
pub struct Failure {
    pub kind: FailureKind,
    pub message: String,
    pub sqlite_code: Option<i64>,
}

impl Failure {
    fn host(kind: FailureKind, message: impl Into<String>) -> Self {
        Failure {
            kind,
            message: message.into(),
            sqlite_code: None,
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct Rows {
    pub columns: Vec<String>,
    pub rows: Vec<Vec<Value>>,
    pub truncated: bool,
    pub changes: u64,
    pub last_insert_rowid: Option<i64>,
}

impl Rows {
    pub fn to_json(&self) -> Value {
        json!({
            "columns": self.columns,
            "rows": self.rows,
            "truncated": self.truncated,
            "changes": self.changes,
            "lastInsertRowid": self.last_insert_rowid,
        })
    }
}

struct OpenDatabase {
    connection: Connection,
    last_used: Instant,
}

#[derive(Default)]
struct Deadline(Mutex<Option<Instant>>);

impl Deadline {
    fn set(&self, at: Option<Instant>) {
        *self.0.lock().unwrap_or_else(PoisonError::into_inner) = at;
    }

    fn passed(&self) -> bool {
        self.0.lock().unwrap_or_else(PoisonError::into_inner).is_some_and(|at| Instant::now() >= at)
    }
}

pub struct Host {
    open: HashMap<String, OpenDatabase>,
    auth: Arc<AuthState>,
    deadline: Arc<Deadline>,
}

impl Default for Host {
    fn default() -> Self {
        Self::new()
    }
}

fn base_name(path: &str) -> String {
    Path::new(path)
        .file_name()
        .map_or_else(|| path.to_owned(), |n| n.to_string_lossy().into_owned())
}

fn redact(mut failure: Failure, path: &str) -> Failure {
    // rusqlite appends ": <path>" to open failures; node:sqlite does not.
    if let Some(stripped) = failure.message.strip_suffix(&format!(": {path}")) {
        failure.message = stripped.to_owned();
    }
    if !path.is_empty() {
        failure.message = failure.message.replace(path, &base_name(path));
    }
    failure
}

fn sqlite_code(error: &rusqlite::Error) -> Option<i64> {
    match error {
        rusqlite::Error::SqliteFailure(e, _) | rusqlite::Error::SqlInputError { error: e, .. } => {
            Some(i64::from(e.extended_code))
        }
        _ => None,
    }
}

fn sqlite_message(error: &rusqlite::Error) -> String {
    match error {
        rusqlite::Error::SqliteFailure(e, None) => e.to_string(),
        rusqlite::Error::SqliteFailure(_, Some(message)) => message.clone(),
        rusqlite::Error::SqlInputError { msg, .. } => msg.clone(),
        rusqlite::Error::ToSqlConversionFailure(e) => e.to_string(),
        other => other.to_string(),
    }
}

/// Port of `toFailure` for a raw SQLite error.
fn to_failure(error: &rusqlite::Error, mode: Mode, path: &str) -> Failure {
    let code = sqlite_code(error);
    let message = sqlite_message(error);
    if code == Some(SQLITE_FULL) {
        return Failure {
            kind: FailureKind::SizeLimit,
            message: "The shared database reached its 256 MB limit. Delete rows or tables that are no longer needed.".into(),
            sqlite_code: code,
        };
    }
    if mode == Mode::Write && code.is_some_and(|c| c & 0xff == SQLITE_READONLY) {
        return Failure {
            kind: FailureKind::Sqlite,
            message: "Nothing was saved, because CodeBot does not have permission to change the shared tables file or its Data folder. The user account that runs CodeBot needs permission to change that folder and the files in it.".into(),
            sqlite_code: code,
        };
    }
    if code == Some(SQLITE_BUSY) {
        return Failure {
            kind: FailureKind::Busy,
            message: "The shared database was busy with another statement. Try the call again."
                .into(),
            sqlite_code: code,
        };
    }
    if code == Some(SQLITE_INTERRUPT) {
        return Failure {
            kind: FailureKind::Internal,
            message: "That statement ran longer than allowed and was stopped. Nothing it was writing was saved. Narrow the query, add an index, or work in smaller batches.".into(),
            sqlite_code: code,
        };
    }
    if message.to_lowercase().contains("not authorized") {
        return Failure {
            kind: FailureKind::NotAuthorized,
            message: "SQLite refused part of this statement. ATTACH, DETACH, PRAGMA, VACUUM, extensions, and TEMP triggers are not available, and a table another agent created cannot be dropped, altered, or given a trigger.".into(),
            sqlite_code: code,
        };
    }
    redact(
        Failure {
            kind: FailureKind::Sqlite,
            message,
            sqlite_code: code,
        },
        path,
    )
}

fn utf16_len(text: &str) -> usize {
    text.encode_utf16().count()
}

fn truncate_utf16(text: &str, max: usize) -> Option<String> {
    if utf16_len(text) <= max {
        return None;
    }
    let mut units = 0;
    let mut out = String::new();
    for c in text.chars() {
        units += c.len_utf16();
        if units > max {
            break;
        }
        out.push(c);
    }
    out.push('…');
    Some(out)
}

fn cell_value(value: ValueRef<'_>, max_cell_chars: usize) -> Result<Value, Failure> {
    Ok(match value {
        ValueRef::Null => Value::Null,
        ValueRef::Integer(i) => {
            if (-MAX_SAFE_INTEGER..=MAX_SAFE_INTEGER).contains(&i) {
                json!(i)
            } else {
                // node:sqlite refuses integers beyond 2^53 unless readBigInts is on; keep that outcome.
                return Err(Failure::host(
                    FailureKind::Sqlite,
                    format!("Value is too large to be represented as a JavaScript number: {i}"),
                ));
            }
        }
        ValueRef::Real(f) => real_json(f),
        ValueRef::Text(bytes) => {
            let text = String::from_utf8_lossy(bytes);
            Value::String(
                truncate_utf16(&text, max_cell_chars).unwrap_or_else(|| text.into_owned()),
            )
        }
        ValueRef::Blob(bytes) => json!({ "blobBytes": bytes.len() }),
    })
}

/// JS prints integral doubles without a fraction or exponent and NaN/Infinity as null.
fn real_json(f: f64) -> Value {
    if f.is_finite() && f.fract() == 0.0 && f.abs() <= MAX_SAFE_INTEGER as f64 {
        return json!(f as i64);
    }
    Number::from_f64(f).map_or(Value::Null, Value::Number)
}

impl Host {
    pub fn new() -> Self {
        Host {
            open: HashMap::new(),
            auth: Arc::new(AuthState::default()),
            deadline: Arc::new(Deadline::default()),
        }
    }

    pub fn execute(&mut self, request: &Request) -> Result<Rows, Failure> {
        match request {
            Request::Close { database_path, .. } => {
                self.close_path(database_path);
                Ok(Rows::default())
            }
            Request::IntegrityCheck { database_path, .. } => check_integrity(database_path),
            Request::Statement(statement) => self.run_statement(statement),
        }
    }

    pub fn open_count(&self) -> usize {
        self.open.len()
    }

    fn run_statement(&mut self, request: &Statement) -> Result<Rows, Failure> {
        self.auth
            .begin(request.provision, &request.protected_tables);
        self.deadline.set(request.limits.deadline_ms.map(|ms| Instant::now() + Duration::from_millis(ms)));
        let mut result = self.attempt(request);
        if request.mode == Mode::Read
            && result
                .as_ref()
                .is_err_and(|f| f.sqlite_code == Some(SQLITE_READONLY_ROLLBACK))
        {
            result = self
                .roll_back_hot_journal(request)
                .and_then(|()| self.attempt(request));
        }
        if request.mode == Mode::Write
            && result
                .as_ref()
                .is_err_and(|f| f.sqlite_code.is_some_and(|c| c & 0xff == SQLITE_READONLY))
        {
            self.reopen_writable(request);
            result = self.attempt(request);
        }
        self.auth.end();
        self.deadline.set(None);
        result
    }

    fn attempt(&mut self, request: &Statement) -> Result<Rows, Failure> {
        let mode = request.mode;
        let path = request.database_path.clone();
        let fail = move |e: rusqlite::Error| to_failure(&e, mode, &path);
        self.open_database(request)?;
        let key = format!("{}:{}", mode_name(mode), request.database_path);
        let entry = self.open.get(&key).expect("just opened");
        let connection = &entry.connection;
        let mut batch = Batch::new(connection, &request.sql);
        let Some(mut statement) = batch.next().map_err(&fail)? else {
            return Err(Failure {
                kind: FailureKind::Sqlite,
                message: "No SQL statement was given.".into(),
                sqlite_code: None,
            });
        };
        for (index, parameter) in request.parameters.iter().enumerate() {
            let slot = index + 1;
            let bound = match parameter {
                Param::Null => statement.raw_bind_parameter(slot, rusqlite::types::Null),
                // JavaScript numbers always bound as SQLite REAL in the node:sqlite host; keep that.
                Param::Number(n) => statement.raw_bind_parameter(slot, *n),
                Param::Text(s) => statement.raw_bind_parameter(slot, s.as_str()),
            };
            bound.map_err(&fail)?;
        }
        let columns: Vec<String> = statement
            .column_names()
            .map(str::to_owned)
            .collect();
        if mode == Mode::Read {
            read_rows(
                &mut statement,
                columns,
                &request.limits,
                mode,
                &request.database_path,
            )
        } else {
            let mut rows = statement.raw_query();
            while rows.next().map_err(&fail)?.is_some() {}
            drop(rows);
            drop(statement);
            let rowid = connection.last_insert_rowid();
            Ok(Rows {
                columns: Vec::new(),
                rows: Vec::new(),
                truncated: false,
                changes: connection.changes(),
                last_insert_rowid: (-MAX_SAFE_INTEGER..=MAX_SAFE_INTEGER)
                    .contains(&rowid)
                    .then_some(rowid),
            })
        }
    }

    fn open_database(&mut self, request: &Statement) -> Result<(), Failure> {
        let key = format!("{}:{}", mode_name(request.mode), request.database_path);
        if let Some(entry) = self.open.get_mut(&key) {
            entry.last_used = Instant::now();
            return Ok(());
        }
        let path = &request.database_path;
        if !request.provision && !Path::new(path).exists() {
            return Err(Failure::host(
                FailureKind::Missing,
                format!(
                    "{} does not exist yet. Write something to it first.",
                    base_name(path)
                ),
            ));
        }
        let fail = |e: rusqlite::Error| to_failure(&e, request.mode, path);
        let flags = if request.mode == Mode::Read {
            OpenFlags::SQLITE_OPEN_READ_ONLY
        } else {
            OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_CREATE
        } | OpenFlags::SQLITE_OPEN_NO_MUTEX;
        let mut connection = Connection::open_with_flags(path, flags).map_err(fail)?;
        let limits = &request.limits;
        connection
            .busy_timeout(Duration::from_millis(limits.busy_timeout_ms))
            .map_err(fail)?;
        connection
            .set_db_config(DbConfig::SQLITE_DBCONFIG_ENABLE_FKEY, true)
            .map_err(fail)?;
        connection
            .set_db_config(DbConfig::SQLITE_DBCONFIG_DQS_DML, false)
            .map_err(fail)?;
        connection
            .set_db_config(DbConfig::SQLITE_DBCONFIG_DQS_DDL, false)
            .map_err(fail)?;
        check_schema_version(&connection, request.mode, path)?;
        connection
            .execute_batch("PRAGMA trusted_schema = OFF")
            .map_err(fail)?;
        connection
            .execute_batch(&format!(
                "PRAGMA max_page_count = {}",
                limits.max_page_count
            ))
            .map_err(fail)?;
        if limits.deadline_ms.is_some() {
            for (limit, value) in [
                (Limit::SQLITE_LIMIT_LENGTH, DEADLINE_MAX_VALUE_BYTES),
                (Limit::SQLITE_LIMIT_LIKE_PATTERN_LENGTH, DEADLINE_MAX_PATTERN_BYTES),
            ] {
                connection.set_limit(limit, value).map_err(fail)?;
            }
            let deadline = Arc::clone(&self.deadline);
            connection.progress_handler(DEADLINE_CHECK_STEPS, Some(move || deadline.passed())).map_err(fail)?;
        }
        let state = Arc::clone(&self.auth);
        connection
            .authorizer(Some(move |ctx: AuthContext<'_>| authorize(&state, ctx)))
            .map_err(fail)?;

        self.evict_oldest();
        self.open.insert(
            key,
            OpenDatabase {
                connection,
                last_used: Instant::now(),
            },
        );
        Ok(())
    }

    fn evict_oldest(&mut self) {
        while self.open.len() >= MAX_OPEN_DATABASES {
            let oldest = self
                .open
                .iter()
                .min_by_key(|(_, e)| e.last_used)
                .map(|(k, _)| k.clone());
            match oldest {
                Some(key) => {
                    self.open.remove(&key);
                }
                None => return,
            }
        }
    }

    fn close_path(&mut self, path: &str) {
        for mode in ["read", "write"] {
            self.open.remove(&format!("{mode}:{path}"));
        }
    }

    fn roll_back_hot_journal(&mut self, request: &Statement) -> Result<(), Failure> {
        let writable = Statement {
            mode: Mode::Write,
            ..request.clone()
        };
        self.open_database(&writable)?;
        let key = format!("write:{}", request.database_path);
        let connection = &self.open[&key].connection;
        connection
            .query_row("SELECT 1 FROM sqlite_master LIMIT 1", [], |_| Ok(()))
            .or_else(|e| {
                if matches!(e, rusqlite::Error::QueryReturnedNoRows) {
                    Ok(())
                } else {
                    Err(e)
                }
            })
            .map_err(|e| to_failure(&e, request.mode, &request.database_path))
    }

    fn reopen_writable(&mut self, request: &Statement) {
        self.close_path(&request.database_path);
        let path = Path::new(&request.database_path);
        let folder = path.parent().unwrap_or_else(|| Path::new("."));
        let mut targets = vec![(folder.to_path_buf(), 0o700u32)];
        for suffix in ["", "-journal", "-wal", "-shm"] {
            targets.push((format!("{}{suffix}", request.database_path).into(), 0o600));
        }
        for (target, owner_bits) in targets {
            repair_permissions(&target, owner_bits);
        }
    }
}

fn mode_name(mode: Mode) -> &'static str {
    if mode == Mode::Read { "read" } else { "write" }
}

#[cfg(unix)]
fn repair_permissions(path: &Path, owner_bits: u32) {
    use std::os::unix::fs::PermissionsExt;
    let Ok(metadata) = std::fs::metadata(path) else {
        return;
    };
    let mode = metadata.permissions().mode();
    let writable = if metadata.is_dir() {
        mode & owner_bits == owner_bits
    } else {
        std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(path)
            .is_ok()
    };
    if !writable {
        let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode | owner_bits));
    }
}

// Not Unix: `set_readonly(false)` only clears the read-only attribute (the lint's world-writable case is Unix).
#[cfg(not(unix))]
#[allow(clippy::permissions_set_readonly_false)]
fn repair_permissions(path: &Path, _owner_bits: u32) {
    if let Ok(metadata) = std::fs::metadata(path) {
        let mut permissions = metadata.permissions();
        if permissions.readonly() && !metadata.is_dir() {
            permissions.set_readonly(false);
            let _ = std::fs::set_permissions(path, permissions);
        }
    }
}

fn check_schema_version(connection: &Connection, mode: Mode, path: &str) -> Result<(), Failure> {
    let fail = |e: rusqlite::Error| to_failure(&e, mode, path);
    let version: i64 = connection
        .query_row("PRAGMA user_version", [], |r| r.get(0))
        .map_err(fail)?;
    if version > SCHEMA_VERSION {
        return Err(Failure::host(
            FailureKind::NewerSchema,
            format!(
                "A newer version of CodeBot made the shared tables file (schema {version}; this version reads {SCHEMA_VERSION}). Nothing was read or changed. Install the newer version of CodeBot to use the shared tables."
            ),
        ));
    }
    if mode == Mode::Write && version < SCHEMA_VERSION {
        connection
            .execute_batch(&format!("PRAGMA user_version = {SCHEMA_VERSION}"))
            .map_err(fail)?;
    }
    Ok(())
}

fn read_rows(
    statement: &mut rusqlite::Statement<'_>,
    columns: Vec<String>,
    limits: &Limits,
    mode: Mode,
    path: &str,
) -> Result<Rows, Failure> {
    let fail = |e: rusqlite::Error| to_failure(&e, mode, path);
    let mut out = Rows {
        columns,
        ..Rows::default()
    };
    let mut bytes = 0usize;
    let mut rows = statement.raw_query();
    while let Some(row) = rows.next().map_err(fail)? {
        if out.rows.len() >= limits.max_rows || bytes >= limits.max_result_bytes {
            out.truncated = true;
            break;
        }
        let mut cells = Vec::with_capacity(out.columns.len());
        for index in 0..out.columns.len() {
            cells.push(cell_value(
                row.get_ref(index).map_err(fail)?,
                limits.max_cell_chars,
            )?);
        }
        bytes += utf16_len(&Value::Array(cells.clone()).to_string());
        out.rows.push(cells);
    }
    Ok(out)
}

fn check_integrity(path: &str) -> Result<Rows, Failure> {
    let fail = |e: rusqlite::Error| {
        redact(
            Failure {
                kind: FailureKind::Sqlite,
                message: sqlite_message(&e),
                sqlite_code: sqlite_code(&e),
            },
            path,
        )
    };
    let connection = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .map_err(fail)?;
    connection
        .busy_timeout(Duration::from_millis(5_000))
        .map_err(fail)?;
    let mut statement = connection.prepare("PRAGMA quick_check(20)").map_err(fail)?;
    let mut rows = statement.query([]).map_err(fail)?;
    let mut out = Vec::new();
    while let Some(row) = rows.next().map_err(fail)? {
        out.push(vec![Value::String(row.get::<_, String>(0).map_err(fail)?)]);
    }
    Ok(Rows {
        columns: vec!["quick_check".into()],
        rows: out,
        ..Rows::default()
    })
}
