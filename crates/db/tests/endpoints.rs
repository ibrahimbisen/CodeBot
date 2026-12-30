//! The `db:*` endpoint layer and the pre-upgrade backup, on temp folders only.
use codebot_db::backup::{backup_before_upgrade, backup_with_free_space};
use codebot_db::endpoints::{METHODS, MainDb};
use codebot_db::schema::{DbError, latest_schema_version};
use codebot_db::store::CodeBotDb;
use serde_json::json;
use std::path::Path;
use std::time::Duration;

fn copies_in(folder: &Path) -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(folder)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .filter(|name| name.starts_with("codebot.db.") && !name.ends_with("-shm"))
        .collect();
    names.sort();
    names
}

fn change(folder: &Path, sql: &str) {
    let conn = rusqlite::Connection::open(folder.join("codebot.db")).unwrap();
    conn.execute_batch(sql).unwrap();
}

fn needs_its_last_migration(folder: &Path) {
    drop(CodeBotDb::open(folder).unwrap());
    change(folder, &format!("DELETE FROM schema_migrations WHERE version = {}", latest_schema_version()));
}

fn count(database: &Path, sql: &str) -> i64 {
    rusqlite::Connection::open(database).unwrap().query_row(sql, [], |row| row.get(0)).unwrap()
}

#[test]
fn backup_copies_only_a_database_that_needs_migrating() {
    let dir = tempfile::tempdir().unwrap();
    assert!(backup_before_upgrade(dir.path(), "1.0.0").unwrap().is_none());
    drop(CodeBotDb::open(dir.path()).unwrap());
    assert!(backup_before_upgrade(dir.path(), "1.0.0").unwrap().is_none());
    needs_its_last_migration(dir.path());
    let copy = backup_before_upgrade(dir.path(), "1.0.0/beta 2").unwrap().expect("a copy");
    assert!(copy.ends_with("codebot.db.before-update-1.0.0_beta_2"));
    assert!(backup_before_upgrade(dir.path(), "1.0.0/beta 2").unwrap().is_none());
    drop(CodeBotDb::open_for_app(dir.path(), "1.0.1").unwrap());
    assert!(dir.path().join("codebot.db.before-update-1.0.1").is_file());
    let newest = format!("SELECT COUNT(*) FROM schema_migrations WHERE version = {}", latest_schema_version());
    assert_eq!(count(&copy, &newest), 0);
    assert_eq!(count(&dir.path().join("codebot.db"), &newest), 1);
}

#[test]
fn the_copy_before_an_update_is_one_file_with_the_newest_changes() {
    let dir = tempfile::tempdir().unwrap();
    needs_its_last_migration(dir.path());
    let running = rusqlite::Connection::open(dir.path().join("codebot.db")).unwrap();
    running.execute_batch("PRAGMA wal_autocheckpoint = 0; CREATE TABLE newest (id INTEGER); INSERT INTO newest VALUES (7);").unwrap();
    assert!(std::fs::metadata(dir.path().join("codebot.db-wal")).unwrap().len() > 0);
    let copy = backup_before_upgrade(dir.path(), "2.0.0").unwrap().expect("a copy");
    assert_eq!(copies_in(dir.path()), ["codebot.db.before-update-2.0.0"]);
    assert_eq!(count(&copy, "SELECT id FROM newest"), 7);
    drop(running);
}

#[test]
fn a_copy_that_was_cut_off_is_made_again() {
    let dir = tempfile::tempdir().unwrap();
    needs_its_last_migration(dir.path());
    std::fs::write(dir.path().join("codebot.db.before-update-2.0.0.part"), "half").unwrap();
    std::fs::write(dir.path().join("codebot.db.before-update-2.0.0.part-wal"), "half").unwrap();
    drop(CodeBotDb::open_for_app(dir.path(), "2.0.0").unwrap());
    assert_eq!(copies_in(dir.path()), ["codebot.db.before-update-2.0.0"]);
    assert_eq!(count(&dir.path().join("codebot.db.before-update-2.0.0"), "SELECT COUNT(*) FROM schema_migrations WHERE version = 8"), 1);
}

#[test]
fn a_copy_that_is_not_good_stops_the_update_and_does_not_stay() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("codebot.db"), "no database".repeat(400)).unwrap();
    let Err(error) = CodeBotDb::open_for_app(dir.path(), "2.0.0") else { panic!("damaged data opened") };
    assert!(error.is_damaged());
    assert!(copies_in(dir.path()).is_empty());
    assert_eq!(std::fs::read(dir.path().join("codebot.db")).unwrap(), "no database".repeat(400).as_bytes());
}

#[test]
fn a_full_disk_stops_the_update_before_a_copy_starts() {
    let dir = tempfile::tempdir().unwrap();
    needs_its_last_migration(dir.path());
    let error = backup_with_free_space(dir.path(), "2.0.0", |_| Some(1_000_000)).unwrap_err();
    let DbError::NoRoomForCopy { needed } = error else { panic!("another error: {error}") };
    assert!(needed > std::fs::metadata(dir.path().join("codebot.db")).unwrap().len());
    assert!(copies_in(dir.path()).is_empty());
    assert!(DbError::NoRoomForCopy { needed: 4_720_000_000 }.to_string().contains("needs 4.8 GB of free disk space"));
    assert!(DbError::NoRoomForCopy { needed: 70_000_000 }.to_string().contains("needs 70 MB of free disk space"));
    assert!(backup_with_free_space(dir.path(), "2.0.0", |_| Some(needed)).unwrap().is_some());
}

#[test]
fn a_second_try_of_an_update_copies_again_only_after_new_work() {
    let dir = tempfile::tempdir().unwrap();
    needs_its_last_migration(dir.path());
    assert!(backup_before_upgrade(dir.path(), "2.0.0").unwrap().is_some());
    assert!(backup_before_upgrade(dir.path(), "2.0.0").unwrap().is_none());
    change(dir.path(), "DELETE FROM sqlite_sequence WHERE name = 'orchestration_events'; INSERT INTO sqlite_sequence (name, seq) VALUES ('orchestration_events', 300)");
    let second = backup_before_upgrade(dir.path(), "2.0.0").unwrap().expect("a second copy");
    assert!(second.ends_with("codebot.db.before-update-2.0.0_2"));
    assert!(backup_before_upgrade(dir.path(), "2.0.0").unwrap().is_none());
    assert_eq!(copies_in(dir.path()).len(), 2);
}

#[test]
fn a_good_update_keeps_two_new_copies_and_every_copy_of_an_older_version() {
    let dir = tempfile::tempdir().unwrap();
    needs_its_last_migration(dir.path());
    let made = std::time::SystemTime::now() - Duration::from_secs(1_000);
    for (index, name) in ["before-update-0.1.0", "before-update-0.2.0", "before-update-0.3.0", "pre-rust-0.0.1", "pre-rust-0.0.1-wal"].iter().enumerate() {
        let file = std::fs::File::create(dir.path().join(format!("codebot.db.{name}"))).unwrap();
        file.set_modified(made + Duration::from_secs(index as u64)).unwrap();
    }
    drop(CodeBotDb::open_for_app(dir.path(), "1.0.0").unwrap());
    assert_eq!(
        copies_in(dir.path()),
        ["codebot.db.before-update-0.3.0", "codebot.db.before-update-1.0.0", "codebot.db.pre-rust-0.0.1", "codebot.db.pre-rust-0.0.1-wal"]
    );
}

#[test]
fn a_change_of_the_project_tables_gets_a_copy_too() {
    let dir = tempfile::tempdir().unwrap();
    drop(CodeBotDb::open(dir.path()).unwrap());
    change(dir.path(), "DELETE FROM cb_schema_migrations WHERE version = (SELECT MAX(version) FROM cb_schema_migrations)");
    assert!(backup_before_upgrade(dir.path(), "2.0.0").unwrap().is_some());
}

#[test]
fn a_quit_closes_the_database_so_that_the_next_start_does_not_check_it() {
    let dir = tempfile::tempdir().unwrap();
    let main = MainDb::new(Some(dir.path().to_path_buf()));
    main.call("db:memory.createManual", &json!({ "agentId": "a", "text": "likes tea" })).unwrap();
    let wal = dir.path().join("codebot.db-wal");
    assert!(wal.exists());
    assert!(main.close(Duration::from_secs(5)));
    assert!(!wal.exists());
    assert_eq!(main.call("db:memory.count", &json!({ "agentId": "a" })).unwrap_err().message, "The database is closed.");
    assert!(main.with_db(|_| ()).is_none());
    assert!(!wal.exists());
    assert!(main.close(Duration::ZERO));
    let next = MainDb::new(Some(dir.path().to_path_buf()));
    assert_eq!(next.call("db:memory.count", &json!({ "agentId": "a" })).unwrap(), json!(1));
}

#[test]
fn a_quit_does_not_close_the_database_inside_a_transaction() {
    let dir = tempfile::tempdir().unwrap();
    let main = MainDb::new(Some(dir.path().to_path_buf()));
    main.call("db:init", &json!({})).unwrap();
    std::thread::scope(|scope| {
        let (begun, wait_for_begin) = std::sync::mpsc::channel();
        let (end, wait_for_end) = std::sync::mpsc::channel::<()>();
        let main = &main;
        let writer = scope.spawn(move || {
            main.leased(|| {
                begun.send(()).unwrap();
                wait_for_end.recv().unwrap();
                main.call("db:memory.createManual", &json!({ "agentId": "a", "text": "likes tea" })).unwrap();
            });
        });
        wait_for_begin.recv().unwrap();
        assert!(!main.close(Duration::from_millis(30)));
        end.send(()).unwrap();
        writer.join().unwrap();
        assert!(main.close(Duration::from_secs(5)));
    });
}

#[test]
fn every_listed_method_is_known_and_unknown_ones_are_refused() {
    let dir = tempfile::tempdir().unwrap();
    let main = MainDb::new(Some(dir.path().to_path_buf()));
    main.call("db:init", &json!({})).unwrap();
    for method in METHODS {
        // Empty params are invalid for every method except the argument-free ones, never "not found".
        if let Err(error) = main.call(method, &json!({})) {
            assert_ne!(error.code, codebot_db::endpoints::METHOD_NOT_FOUND, "{method}");
        }
    }
    assert_eq!(main.call("db:memory.nope", &json!({})).unwrap_err().code, codebot_db::endpoints::METHOD_NOT_FOUND);
    assert_eq!(main.call("db:memory.list", &json!({ "agent": 1 })).unwrap_err().code, codebot_db::endpoints::INVALID_PARAMS);
}

#[test]
fn memory_errors_carry_their_reason_and_the_first_call_opens_the_database() {
    let dir = tempfile::tempdir().unwrap();
    let main = MainDb::new(Some(dir.path().to_path_buf()));
    assert!(!dir.path().join("codebot.db").exists());
    let made = main.call("db:memory.createManual", &json!({ "agentId": "a", "text": "likes tea" })).unwrap();
    assert!(dir.path().join("codebot.db").is_file());
    let id = made["id"].as_str().unwrap().to_string();
    let error = main
        .call(
            "db:memory.setInclusions",
            &json!({ "agentId": "a", "actor": "user", "changes": [{ "memoryId": id, "inclusion": "essential", "expectedRevision": 99 }] }),
        )
        .unwrap_err();
    assert_eq!(error.reason.as_deref(), Some("conflict"));
    let state = main
        .call(
            "db:memory.setInclusions",
            &json!({ "agentId": "a", "actor": "user", "changes": [{ "memoryId": id, "inclusion": "essential", "expectedRevision": 0 }] }),
        )
        .unwrap();
    assert_eq!(state["selections"][0]["inclusion"], "essential");
    assert_eq!(state["selections"][0]["userControlled"], true);
    // saveAutomatic: an expectedUpdatedAt that does not match gives null; null (explicit) means "no row before".
    let stale = main
        .call("db:memory.saveAutomatic", &json!({ "agentId": "a", "memoryId": id, "text": "x", "sourceTurnId": "t", "expectedUpdatedAt": "1999" }))
        .unwrap();
    assert!(stale.is_null());
}
