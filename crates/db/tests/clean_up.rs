use codebot_db::provider_history::{compact_next_imported_rows, sha256_hex};
use codebot_db::schema::{DbError, with_transaction};
use codebot_db::store::CodeBotDb;
use rusqlite::params;

const NOW: &str = "2026-12-30T12:00:00.000Z";

fn database() -> (tempfile::TempDir, CodeBotDb) {
    let folder = tempfile::tempdir().unwrap();
    let db = CodeBotDb::open(folder.path()).unwrap();
    db.connection().execute_batch("PRAGMA foreign_keys = OFF").unwrap();
    (folder, db)
}

fn import(db: &CodeBotDb, session: &str, provider: &str, turn_imported: bool, items: usize) {
    let conn = db.connection();
    conn.execute(
        "INSERT INTO provider_history_imports (session_id, thread_id, provider, external_session_id, cursor_json, state, created_at, updated_at)
         VALUES (?, 't1', ?, ?, NULL, 'complete', ?, ?)",
        params![session, provider, session, NOW, NOW],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO provider_history_turns (session_id, turn_id, turn_status, turn_started_at, complete, imported, updated_at)
         VALUES (?, 'turn', 'completed', NULL, 1, ?, ?)",
        params![session, turn_imported, NOW],
    )
    .unwrap();
    for index in 0..items {
        conn.execute(
            "INSERT INTO provider_history_staging (session_id, turn_id, item_key, item_index, item_json, imported, updated_at)
             VALUES (?, 'turn', ?, ?, ?, 1, ?)",
            params![session, format!("item-{index}"), index as i64, item(index), NOW],
        )
        .unwrap();
    }
}

fn item(index: usize) -> String {
    format!("{{\"type\":\"agentMessage\",\"text\":\"answer {index}\"}}")
}

fn stored(db: &CodeBotDb, session: &str) -> Vec<String> {
    let conn = db.connection();
    let mut rows = conn.prepare("SELECT item_json FROM provider_history_staging WHERE session_id = ? ORDER BY item_index").unwrap();
    rows.query_map([session], |row| row.get(0)).unwrap().map(Result::unwrap).collect()
}

#[test]
fn imported_codex_and_claude_answers_become_hashes_and_all_others_stay() {
    let (_folder, db) = database();
    import(&db, "pi", "pi", true, 300);
    import(&db, "claude", "claude", true, 300);
    import(&db, "open", "codex", false, 3);
    import(&db, "codex", "codex", true, 2);
    let (mut after, mut rows, mut batches) = (0, 0, 0);
    while let Some(batch) = compact_next_imported_rows(&db, after).unwrap() {
        assert!(batch.through > after);
        after = batch.through;
        rows += batch.rows;
        batches += 1;
    }
    assert_eq!(rows, 302);
    assert!(batches >= 3);
    let hashes = |count: usize| (0..count).map(|index| format!("\"sha256:{}\"", sha256_hex(item(index).as_bytes()))).collect::<Vec<_>>();
    let texts = |count: usize| (0..count).map(item).collect::<Vec<_>>();
    assert_eq!(stored(&db, "claude"), hashes(300));
    assert_eq!(stored(&db, "codex"), hashes(2));
    assert_eq!(stored(&db, "pi"), texts(300));
    assert_eq!(stored(&db, "open"), texts(3));
    let mut again = 0;
    let mut after = 0;
    while let Some(batch) = compact_next_imported_rows(&db, after).unwrap() {
        after = batch.through;
        again += batch.rows;
    }
    assert_eq!(again, 0);
}

fn text_count(db: &CodeBotDb) -> i64 {
    db.connection().query_row("SELECT COUNT(*) FROM notes", [], |row| row.get(0)).unwrap()
}

#[test]
fn work_that_stops_inside_a_transaction_does_not_take_later_changes_with_it() {
    let (folder, db) = database();
    db.connection().execute_batch("CREATE TABLE notes (text TEXT)").unwrap();
    let write = |text: &str| db.connection().execute("INSERT INTO notes VALUES (?)", [text]).map_err(DbError::from);
    let stopped = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        with_transaction(db.connection(), || {
            write("outer")?;
            with_transaction(db.connection(), || {
                write("inner")?;
                if text_count(&db) > 0 {
                    panic!("stopped");
                }
                Ok(())
            })
        })
    }));
    assert!(stopped.is_err());
    assert!(db.connection().is_autocommit());
    write("later").unwrap();
    with_transaction(db.connection(), || write("last")).unwrap();
    drop(db);
    let db = CodeBotDb::open(folder.path()).unwrap();
    let mut rows = db.connection().prepare("SELECT text FROM notes ORDER BY rowid").unwrap();
    let texts: Vec<String> = rows.query_map([], |row| row.get(0)).unwrap().map(Result::unwrap).collect();
    assert_eq!(texts, ["later", "last"]);
}

#[test]
fn the_size_names_the_free_part_of_the_file() {
    let (_folder, db) = database();
    db.connection().execute_batch("CREATE TABLE filler (text TEXT); INSERT INTO filler VALUES (hex(randomblob(400000)))").unwrap();
    let full = db.size().unwrap();
    db.connection().execute_batch("DELETE FROM filler").unwrap();
    let emptied = db.size().unwrap();
    assert_eq!(emptied.bytes, full.bytes);
    assert!(emptied.free_bytes > full.free_bytes);
}
