//! Frozen CodeBot database migrations (ports of `src/backend/migrations/NNNN-*.ts`).
//!
//! Rule (same as the TS side): a shipped migration is never edited. Add a new file `mNNNN.rs`
//! and append it to `registry()`. SQL text is copied byte for byte from the TS file, because
//! `sqlite_master.sql` keeps the exact text and the schema parity test compares it.

use rusqlite::{Connection, OptionalExtension};

pub type Result<T> = rusqlite::Result<T>;

/// One migration. `up` runs inside one transaction together with the `schema_migrations` marker.
pub struct Migration {
    pub version: i64,
    pub name: &'static str,
    pub disable_foreign_keys: bool,
    pub vacuum_after_commit: bool,
    pub up: fn(&Connection, &str) -> Result<()>,
}

/// True when `table` has a column called `column` (`PRAGMA table_info`).
pub fn column_exists(db: &Connection, table: &str, column: &str) -> Result<bool> {
    let mut statement = db.prepare(&format!("PRAGMA table_info({table})"))?;
    let mut rows = statement.query([])?;
    while let Some(row) = rows.next()? {
        let name: String = row.get("name")?;
        if name == column {
            return Ok(true);
        }
    }
    Ok(false)
}

/// The `CREATE` text SQLite stored for a table, or `None` when the table does not exist.
pub fn table_sql(db: &Connection, name: &str) -> Result<Option<String>> {
    db.query_row("SELECT sql FROM sqlite_master WHERE type = 'table' AND name = ?1", [name], |row| row.get(0))
        .optional()
}

mod m0008;
mod m0009;
mod m0010;
mod m0011;
mod m0012;
mod m0013;
mod m0014;
mod m0015;
mod m0016;
mod m0017;
mod m0018;
mod m0019;
mod m0020;
mod m0021;
mod m0022;
mod m0023;
mod m0024;
mod m0025;
mod m0026;
mod m0027;
mod m0028;
mod m0029;
mod m0030;
mod m0031;
mod m0032;
mod m0033;
mod m0034;
mod m0035;
mod m0036;
mod m0037;
mod m0038;
mod m0039;
mod m0040;
mod m0041;
mod m0042;
mod m0043;
mod m0044;
mod m0045;
mod m0046;
mod m0047;
mod m0048;
mod m0049;
mod m0050;
mod m0051;
mod m0052;
mod m0053;
mod m0054;
mod m0055;
mod m0056;
mod m0057;
mod m0058;
mod m0059;
mod m0060;
mod m0061;
mod m0062;
mod m0063;
mod m0064;
mod m0065;
mod m0066;
mod m0067;
mod m0068;
mod m0069;
mod m0070;

/// All migrations, in version order, from the frozen v8 baseline up.
pub fn registry() -> Vec<&'static Migration> {
    vec![
        &m0008::MIGRATION,
        &m0009::MIGRATION,
        &m0010::MIGRATION,
        &m0011::MIGRATION,
        &m0012::MIGRATION,
        &m0013::MIGRATION,
        &m0014::MIGRATION,
        &m0015::MIGRATION,
        &m0016::MIGRATION,
        &m0017::MIGRATION,
        &m0018::MIGRATION,
        &m0019::MIGRATION,
        &m0020::MIGRATION,
        &m0021::MIGRATION,
        &m0022::MIGRATION,
        &m0023::MIGRATION,
        &m0024::MIGRATION,
        &m0025::MIGRATION,
        &m0026::MIGRATION,
        &m0027::MIGRATION,
        &m0028::MIGRATION,
        &m0029::MIGRATION,
        &m0030::MIGRATION,
        &m0031::MIGRATION,
        &m0032::MIGRATION,
        &m0033::MIGRATION,
        &m0034::MIGRATION,
        &m0035::MIGRATION,
        &m0036::MIGRATION,
        &m0037::MIGRATION,
        &m0038::MIGRATION,
        &m0039::MIGRATION,
        &m0040::MIGRATION,
        &m0041::MIGRATION,
        &m0042::MIGRATION,
        &m0043::MIGRATION,
        &m0044::MIGRATION,
        &m0045::MIGRATION,
        &m0046::MIGRATION,
        &m0047::MIGRATION,
        &m0048::MIGRATION,
        &m0049::MIGRATION,
        &m0050::MIGRATION,
        &m0051::MIGRATION,
        &m0052::MIGRATION,
        &m0053::MIGRATION,
        &m0054::MIGRATION,
        &m0055::MIGRATION,
        &m0056::MIGRATION,
        &m0057::MIGRATION,
        &m0058::MIGRATION,
        &m0059::MIGRATION,
        &m0060::MIGRATION,
        &m0061::MIGRATION,
        &m0062::MIGRATION,
        &m0063::MIGRATION,
        &m0064::MIGRATION,
        &m0065::MIGRATION,
        &m0066::MIGRATION,
        &m0067::MIGRATION,
        &m0068::MIGRATION,
        &m0069::MIGRATION,
        &m0070::MIGRATION,
    ]
}
