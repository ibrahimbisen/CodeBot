//! Port of `src/backend/codebot-database-schema.ts` (migration runner) and `projects/project-schema.ts`.

use crate::migrations::{self, Migration};
use crate::project_migrations::PROJECT_MIGRATIONS;
use rusqlite::Connection;
use std::collections::BTreeMap;
use std::fmt;

pub const BASELINE_SCHEMA_VERSION: i64 = 8;
pub const PROJECT_SCHEMA_VERSION_TABLE: &str = "cb_schema_migrations";
/// English text of `error.backend.databaseIntegrity`.
pub const INTEGRITY_MESSAGE: &str = "CodeBot database failed its integrity check.";
pub const NO_ROOM_FOR_COPY_MESSAGE: &str = "Before this update changes your data, CodeBot makes a safety copy of it. The copy needs {needed} of free disk space, and your disk has less. Free some disk space, then try again.";
pub const OLD_COPIES_MESSAGE: &str = "These older copies of your data are in the data folder: {copies}.";

fn disk_size_text(bytes: u64) -> String {
    let megabytes = bytes.div_ceil(1_000_000);
    if megabytes < 1_000 {
        return format!("{megabytes} MB");
    }
    let tenths = megabytes.div_ceil(100);
    format!("{}.{} GB", tenths / 10, tenths % 10)
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OldCopy {
    pub name: String,
    pub bytes: u64,
}

#[derive(Debug)]
pub enum DbError {
    /// The database was written by a newer app (`NewerDatabaseError`).
    Newer { database: i64, supported: i64, project: bool },
    /// Message only, same text as the TS error.
    Message(String),
    Sqlite(rusqlite::Error),
    /// A migration failed: message `CodeBot database migration to version N failed.` plus the cause.
    MigrationFailed { version: i64, project: bool, cause: Box<DbError> },
    Io(std::io::Error),
    NoRoomForCopy { needed: u64, copies: Vec<OldCopy> },
    /// A memory selection error: `code` is budget, conflict, user-controlled, query or missing.
    Memory { code: &'static str, message: String },
}

impl fmt::Display for DbError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            DbError::Newer { database, supported, project: false } => write!(
                f,
                "CodeBot database version {database} is newer than this application supports ({supported})."
            ),
            DbError::Newer { database, supported, project: true } => write!(
                f,
                "CodeBot project tables version {database} are newer than this application supports ({supported})."
            ),
            DbError::Message(message) => f.write_str(message),
            DbError::Sqlite(error) => write!(f, "{error}"),
            DbError::MigrationFailed { version, project: false, .. } => {
                write!(f, "CodeBot database migration to version {version} failed.")
            }
            DbError::MigrationFailed { version, project: true, .. } => {
                write!(f, "CodeBot project table migration to version {version} failed.")
            }
            DbError::Io(error) => write!(f, "{error}"),
            DbError::NoRoomForCopy { needed, copies } => {
                f.write_str(&NO_ROOM_FOR_COPY_MESSAGE.replace("{needed}", &disk_size_text(*needed)))?;
                if copies.is_empty() {
                    return Ok(());
                }
                let list: Vec<String> = copies.iter().map(|copy| format!("{} ({})", copy.name, disk_size_text(copy.bytes))).collect();
                write!(f, "\n\n{}", OLD_COPIES_MESSAGE.replace("{copies}", &list.join(", ")))
            }
            DbError::Memory { message, .. } => f.write_str(message),
        }
    }
}

impl DbError {
    pub fn is_damaged(&self) -> bool {
        match self {
            DbError::Sqlite(error) => {
                matches!(error.sqlite_error_code(), Some(rusqlite::ErrorCode::NotADatabase | rusqlite::ErrorCode::DatabaseCorrupt))
            }
            DbError::MigrationFailed { cause, .. } => cause.is_damaged(),
            _ => false,
        }
    }
}

impl std::error::Error for DbError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            DbError::Sqlite(error) => Some(error),
            DbError::MigrationFailed { cause, .. } => Some(cause.as_ref()),
            DbError::Io(error) => Some(error),
            _ => None,
        }
    }
}

impl From<rusqlite::Error> for DbError {
    fn from(error: rusqlite::Error) -> Self {
        DbError::Sqlite(error)
    }
}

impl From<std::io::Error> for DbError {
    fn from(error: std::io::Error) -> Self {
        DbError::Io(error)
    }
}

pub type Result<T> = std::result::Result<T, DbError>;

#[derive(Default, Clone)]
pub struct MigrationOptions {
    /// ISO time stored in `schema_migrations.applied_at`; defaults to now.
    pub applied_at: Option<String>,
    pub closed_cleanly: bool,
    pub through_version: Option<i64>,
}

pub fn latest_schema_version() -> i64 {
    migrations::registry().last().map_or(BASELINE_SCHEMA_VERSION, |m| m.version)
}

/// A fixed "now" for parity replays (`set_test_now_millis`); `i64::MIN` means the system clock.
static TEST_NOW_MILLIS: std::sync::atomic::AtomicI64 = std::sync::atomic::AtomicI64::new(i64::MIN);

/// Pins the clock of [`now_millis`] (and so [`now_iso`]) for the whole process, or gives it back to the system clock
/// with `None`. Only for tests that replay TypeScript recordings made with a fake clock; the app never sets it.
#[doc(hidden)]
pub fn set_test_now_millis(millis: Option<i64>) {
    TEST_NOW_MILLIS.store(millis.unwrap_or(i64::MIN), std::sync::atomic::Ordering::SeqCst);
}

/// `Date.now()`.
pub fn now_millis() -> i64 {
    match TEST_NOW_MILLIS.load(std::sync::atomic::Ordering::SeqCst) {
        i64::MIN => std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_millis() as i64,
        pinned => pinned,
    }
}

/// `new Date().toISOString()`.
pub fn now_iso() -> String {
    iso_from_millis(now_millis())
}

/// `new Date(ms).toISOString()`: UTC, milliseconds, `Z`.
pub fn iso_from_millis(ms: i64) -> String {
    let secs = ms.div_euclid(1000);
    let millis = ms.rem_euclid(1000);
    let (days, rem) = (secs.div_euclid(86_400), secs.rem_euclid(86_400));
    // civil-from-days (Howard Hinnant)
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let year = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = if month <= 2 { year + 1 } else { year };
    format!("{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}.{millis:03}Z", rem / 3600, rem % 3600 / 60, rem % 60)
}

/// `Date.parse` for the `toISOString` shape `YYYY-MM-DDTHH:MM:SS.mmmZ` (what the app stores).
pub fn parse_iso_millis(text: &str) -> Option<i64> {
    let b = text.as_bytes();
    if b.len() != 24 || b[4] != b'-' || b[7] != b'-' || b[10] != b'T' || b[13] != b':' || b[16] != b':' || b[19] != b'.' || b[23] != b'Z' {
        return None;
    }
    let n = |range: std::ops::Range<usize>| text.get(range)?.parse::<i64>().ok();
    let (y, m, d) = (n(0..4)?, n(5..7)?, n(8..10)?);
    let (h, mi, s, ms) = (n(11..13)?, n(14..16)?, n(17..19)?, n(20..23)?);
    let y2 = if m <= 2 { y - 1 } else { y };
    let era = y2.div_euclid(400);
    let yoe = y2.rem_euclid(400);
    let mp = if m > 2 { m - 3 } else { m + 9 };
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;
    Some(((days * 24 + h) * 60 + mi) * 60_000 + s * 1000 + ms)
}

fn has_existing_schema(db: &Connection) -> Result<bool> {
    Ok(db
        .prepare("SELECT 1 FROM sqlite_master WHERE type = 'table' AND name NOT LIKE 'sqlite_%' LIMIT 1")?
        .exists([])?)
}

fn table_exists(db: &Connection, name: &str) -> Result<bool> {
    Ok(db.prepare("SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = ?")?.exists([name])?)
}

fn read_versions(db: &Connection, table: &str) -> Result<Vec<i64>> {
    if !table_exists(db, table)? {
        return Ok(Vec::new());
    }
    let mut statement = db.prepare(&format!("SELECT version FROM {table} ORDER BY version"))?;
    let rows = statement.query_map([], |row| row.get::<_, i64>(0))?;
    Ok(rows.collect::<std::result::Result<Vec<_>, _>>()?)
}

pub fn read_applied_versions(db: &Connection) -> Result<Vec<i64>> {
    read_versions(db, "schema_migrations")
}

fn latest_applied_version(versions: &[i64]) -> i64 {
    versions.iter().rev().find(|v| **v >= BASELINE_SCHEMA_VERSION).copied().unwrap_or(BASELINE_SCHEMA_VERSION - 1)
}

pub(crate) fn newest_versions(db: &Connection) -> Result<(Option<i64>, Option<i64>)> {
    let newest = |table: &str| Ok::<_, DbError>(read_versions(db, table)?.last().copied());
    Ok((newest("schema_migrations")?, newest(PROJECT_SCHEMA_VERSION_TABLE)?))
}

pub fn needs_migration(db: &Connection) -> Result<bool> {
    if !has_existing_schema(db)? {
        return Ok(true);
    }
    let current = latest_applied_version(&read_applied_versions(db)?);
    if migrations::registry().iter().any(|m| m.version > current) {
        return Ok(true);
    }
    let project = read_versions(db, PROJECT_SCHEMA_VERSION_TABLE)?.last().copied().unwrap_or(0);
    Ok(PROJECT_MIGRATIONS.iter().any(|m| m.version > project))
}

fn validate_registry(registry: &[&Migration]) -> Result<()> {
    for (expected, migration) in (BASELINE_SCHEMA_VERSION..).zip(registry.iter()) {
        if migration.version != expected {
            return Err(DbError::Message(format!(
                "CodeBot database migrations must be contiguous from version {BASELINE_SCHEMA_VERSION}; expected {expected}."
            )));
        }
    }
    Ok(())
}

fn validate_applied_versions(versions: &[i64], latest: i64) -> Result<()> {
    let newest = versions.last().copied().unwrap_or(0);
    if newest > latest {
        return Err(DbError::Newer { database: newest, supported: latest, project: false });
    }
    let applied: Vec<i64> = versions.iter().copied().filter(|v| *v >= BASELINE_SCHEMA_VERSION).collect();
    if applied.is_empty() {
        return Ok(());
    }
    for version in BASELINE_SCHEMA_VERSION..=newest {
        if !applied.contains(&version) {
            return Err(DbError::Message(format!("CodeBot database migration history is missing version {version}.")));
        }
    }
    Ok(())
}

pub struct OpenTransaction<'a> {
    db: &'a Connection,
    nested: bool,
}

impl<'a> OpenTransaction<'a> {
    pub fn begin(db: &'a Connection) -> rusqlite::Result<Self> {
        let nested = !db.is_autocommit();
        db.execute_batch(if nested { "SAVEPOINT codebot_savepoint" } else { "BEGIN IMMEDIATE" })?;
        Ok(Self { db, nested })
    }

    pub fn commit(self) -> rusqlite::Result<()> {
        self.db.execute_batch(if self.nested { "RELEASE codebot_savepoint" } else { "COMMIT" })?;
        std::mem::forget(self);
        Ok(())
    }
}

impl Drop for OpenTransaction<'_> {
    fn drop(&mut self) {
        if !self.db.is_autocommit() {
            let _ = self.db.execute_batch(if self.nested {
                "ROLLBACK TO codebot_savepoint; RELEASE codebot_savepoint"
            } else {
                "ROLLBACK"
            });
        }
    }
}

pub fn with_transaction<T>(db: &Connection, work: impl FnOnce() -> Result<T>) -> Result<T> {
    let open = OpenTransaction::begin(db)?;
    let value = work()?;
    open.commit()?;
    Ok(value)
}

fn foreign_key_violations(db: &Connection) -> Result<BTreeMap<String, i64>> {
    let mut counts = BTreeMap::new();
    let mut statement = db.prepare("PRAGMA foreign_key_check")?;
    let mut rows = statement.query([])?;
    while let Some(row) = rows.next()? {
        let table: String = row.get("table")?;
        let parent: String = row.get("parent")?;
        *counts.entry(format!("{table} -> {parent}")).or_insert(0) += 1;
    }
    Ok(counts)
}

fn assert_foreign_keys(db: &Connection, before: &BTreeMap<String, i64>) -> Result<BTreeMap<String, i64>> {
    let violations = foreign_key_violations(db)?;
    let added: Vec<(&String, i64)> = violations
        .iter()
        .map(|(reference, count)| (reference, count - before.get(reference).copied().unwrap_or(0)))
        .filter(|(_, count)| *count > 0)
        .collect();
    if !added.is_empty() {
        let total: i64 = added.iter().map(|(_, c)| c).sum();
        let references = added.iter().map(|(r, _)| r.as_str()).collect::<Vec<_>>().join(", ");
        return Err(DbError::Message(format!(
            "CodeBot database migration produced {total} foreign-key violation(s) in {references}."
        )));
    }
    Ok(violations)
}

fn run_migration(
    db: &Connection,
    migration: &Migration,
    applied_at: &str,
    before: &BTreeMap<String, i64>,
) -> Result<BTreeMap<String, i64>> {
    if migration.disable_foreign_keys {
        db.execute_batch("PRAGMA foreign_keys = OFF")?;
    }
    let result = with_transaction(db, || {
        (migration.up)(db, applied_at)?;
        db.execute(
            "INSERT INTO schema_migrations(version, applied_at) VALUES (?, ?)",
            rusqlite::params![migration.version, applied_at],
        )?;
        assert_foreign_keys(db, before)
    });
    if migration.disable_foreign_keys {
        db.execute_batch("PRAGMA foreign_keys = ON")?;
    }
    result
}

pub(crate) fn quick_check(db: &Connection) -> Result<()> {
    let mut statement = db.prepare("PRAGMA quick_check(20)")?;
    let problems: Vec<String> =
        statement.query_map([], |row| row.get::<_, String>(0))?.collect::<std::result::Result<_, _>>()?;
    assert_quick_check_result(&problems)
}

pub fn assert_quick_check_result(problems: &[String]) -> Result<()> {
    if problems.len() == 1 && problems[0] == "ok" {
        return Ok(());
    }
    Err(DbError::Message(INTEGRITY_MESSAGE.to_string()))
}

/// `migrateCodeBotDatabase`: bring `db` to the latest (or `through_version`) schema.
pub fn migrate_codebot_database(db: &Connection, options: &MigrationOptions) -> Result<()> {
    let registry = migrations::registry();
    validate_registry(&registry)?;
    let applied_at = options.applied_at.clone().unwrap_or_else(now_iso);
    let is_new = !has_existing_schema(db)?;
    let applied = read_applied_versions(db)?;
    validate_applied_versions(&applied, latest_schema_version())?;
    let current = latest_applied_version(&applied);
    let through = options.through_version.unwrap_or_else(latest_schema_version);
    let pending: Vec<&&Migration> = registry.iter().filter(|m| m.version > current && m.version <= through).collect();
    let mut violations: Option<BTreeMap<String, i64>> = None;

    for migration in &pending {
        let before = match violations.take() {
            Some(v) => v,
            None => foreign_key_violations(db)?,
        };
        match run_migration(db, migration, &applied_at, &before) {
            Ok(next) => violations = Some(next),
            Err(error) => {
                return Err(DbError::MigrationFailed { version: migration.version, project: false, cause: Box::new(error) });
            }
        }
        if migration.vacuum_after_commit && !is_new {
            // A failed VACUUM is only a warning in TS.
            let _ = db
                .execute_batch("PRAGMA wal_checkpoint(TRUNCATE)")
                .and_then(|_| db.execute_batch("VACUUM"))
                .and_then(|_| db.execute_batch("PRAGMA wal_checkpoint(TRUNCATE)"));
        }
    }
    if !pending.is_empty() || !options.closed_cleanly {
        quick_check(db)?;
    }
    Ok(())
}

fn project_foreign_key_violations(db: &Connection) -> Result<i64> {
    let tables: Vec<String> = {
        let mut statement =
            db.prepare("SELECT name FROM sqlite_master WHERE type = 'table' AND name GLOB 'cb_*' ORDER BY name")?;
        statement.query_map([], |row| row.get::<_, String>(0))?.collect::<std::result::Result<_, _>>()?
    };
    let mut count = 0;
    for table in tables {
        let mut statement = db.prepare(&format!("PRAGMA foreign_key_check(\"{}\")", table.replace('"', "\"\"")))?;
        count += statement.query([])?.mapped(|_| Ok(())).count() as i64;
    }
    Ok(count)
}

/// `migrateProjectTables`.
pub fn migrate_project_tables(db: &Connection, applied_at: Option<&str>) -> Result<()> {
    let applied_at = applied_at.map_or_else(now_iso, str::to_string);
    let applied = read_versions(db, PROJECT_SCHEMA_VERSION_TABLE)?;
    let latest = PROJECT_MIGRATIONS.last().map_or(0, |m| m.version);
    let newest = applied.last().copied().unwrap_or(0);
    if newest > latest {
        return Err(DbError::Newer { database: newest, supported: latest, project: true });
    }
    for version in 1..=newest {
        if !applied.contains(&version) {
            return Err(DbError::Message(format!("CodeBot project table migration history is missing version {version}.")));
        }
    }
    if applied.iter().any(|v| *v < 1) {
        return Err(DbError::Message("CodeBot project tables contain an invalid migration version.".to_string()));
    }
    let pending: Vec<_> = PROJECT_MIGRATIONS.iter().filter(|m| m.version > newest).collect();
    for migration in &pending {
        let outcome = with_transaction(db, || {
            db.execute_batch(&format!(
                "CREATE TABLE IF NOT EXISTS {PROJECT_SCHEMA_VERSION_TABLE} (
    version INTEGER PRIMARY KEY,
    name TEXT NOT NULL,
    applied_at TEXT NOT NULL
  )"
            ))?;
            let before = project_foreign_key_violations(db)?;
            db.execute_batch(migration.sql)?;
            db.execute(
                &format!("INSERT INTO {PROJECT_SCHEMA_VERSION_TABLE}(version, name, applied_at) VALUES (?, ?, ?)"),
                rusqlite::params![migration.version, migration.name, applied_at],
            )?;
            let added = project_foreign_key_violations(db)? - before;
            if added > 0 {
                return Err(DbError::Message(format!(
                    "CodeBot project table migration produced {added} foreign-key violation(s)."
                )));
            }
            Ok(())
        });
        if let Err(error) = outcome {
            return Err(DbError::MigrationFailed { version: migration.version, project: true, cause: Box::new(error) });
        }
    }
    if !pending.is_empty() {
        quick_check(db)?;
    }
    Ok(())
}
