use super::{Migration, Result};
use rusqlite::Connection;

pub const V70_THREAD_REWIND_SQL: &str = r#"
  CREATE TABLE IF NOT EXISTS projection_thread_rewinds (
    rewind_id TEXT PRIMARY KEY CHECK(length(rewind_id) > 0),
    thread_id TEXT NOT NULL REFERENCES projection_threads(thread_id) ON DELETE CASCADE,
    agent_id TEXT NOT NULL,
    target_message_id TEXT NOT NULL,
    state TEXT NOT NULL CHECK(state IN ('open', 'superseded', 'used', 'undone')),
    message_count INTEGER NOT NULL,
    detail_json TEXT NOT NULL CHECK(json_valid(detail_json)),
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL
  );
  CREATE INDEX IF NOT EXISTS projection_thread_rewinds_thread ON projection_thread_rewinds(thread_id, state);
  CREATE TABLE IF NOT EXISTS projection_rewound_messages (
    rewind_id TEXT NOT NULL REFERENCES projection_thread_rewinds(rewind_id) ON DELETE CASCADE,
    message_id TEXT NOT NULL,
    ordinal INTEGER NOT NULL,
    message_json TEXT NOT NULL CHECK(json_valid(message_json)),
    PRIMARY KEY(rewind_id, message_id)
  );
"#;

fn up(db: &Connection, _applied_at: &str) -> Result<()> {
    db.execute_batch(V70_THREAD_REWIND_SQL)?;
    Ok(())
}

pub static MIGRATION: Migration = Migration {
    version: 70,
    name: "thread-rewinds",
    disable_foreign_keys: false,
    vacuum_after_commit: false,
    up,
};
