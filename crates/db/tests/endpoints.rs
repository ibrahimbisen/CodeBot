//! The `db:*` endpoint layer and the pre-upgrade backup, on temp folders only.
use codebot_db::backup::{backup_before_upgrade, backup_with_free_space};
use codebot_db::endpoints::{METHODS, MainDb};
use codebot_db::schema::{DbError, OldCopy, latest_schema_version};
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
    assert_eq!(copies_in(dir.path()), ["codebot.db.before-update-1.0.0_beta_2"]);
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
    let DbError::NoRoomForCopy { needed, copies } = error else { panic!("another error: {error}") };
    assert!(copies.is_empty());
    assert!(needed > std::fs::metadata(dir.path().join("codebot.db")).unwrap().len());
    assert!(copies_in(dir.path()).is_empty());
    let text = |needed: u64| DbError::NoRoomForCopy { needed, copies: Vec::new() }.to_string();
    assert!(text(4_720_000_000).contains("needs 4.8 GB of free disk space"));
    assert!(text(70_000_000).ends_with("Free some disk space, then try again.") && text(70_000_000).contains("needs 70 MB of free disk space"));
    assert!(backup_with_free_space(dir.path(), "2.0.0", |_| Some(needed)).unwrap().is_some());
}

#[test]
fn a_full_disk_names_the_older_copies_and_deletes_none() {
    let dir = tempfile::tempdir().unwrap();
    needs_its_last_migration(dir.path());
    for (name, bytes) in [("codebot.db.pre-rust-0.1.0", 3_000_000), ("codebot.db.before-update-0.2.0", 5_000_000), ("codebot.db.other", 9)] {
        std::fs::write(dir.path().join(name), vec![0; bytes]).unwrap();
    }
    let error = backup_with_free_space(dir.path(), "2.0.0", |_| Some(1_000_000)).unwrap_err();
    assert!(error.to_string().ends_with(
        "\n\nThese older copies of your data are in the data folder: codebot.db.before-update-0.2.0 (5 MB), codebot.db.pre-rust-0.1.0 (3 MB)."
    ));
    let DbError::NoRoomForCopy { copies, .. } = error else { panic!("another error") };
    assert_eq!(copies[0], OldCopy { name: "codebot.db.before-update-0.2.0".into(), bytes: 5_000_000 });
    assert_eq!(copies_in(dir.path()).len(), 3);
}

#[test]
fn updates_that_failed_leave_at_most_two_copies() {
    let dir = tempfile::tempdir().unwrap();
    needs_its_last_migration(dir.path());
    std::fs::write(dir.path().join("codebot.db.pre-rust-0.1.0"), "old").unwrap();
    for number in 1..=4 {
        change(dir.path(), &format!("DELETE FROM sqlite_sequence WHERE name = 'orchestration_events'; INSERT INTO sqlite_sequence (name, seq) VALUES ('orchestration_events', {number})"));
        let copy = backup_before_upgrade(dir.path(), &format!("2.0.{number}")).unwrap().expect("a copy");
        assert!(copy.is_file());
        assert!(backup_before_upgrade(dir.path(), "3.0.0").unwrap().is_none(), "the same data is copied one time");
    }
    assert_eq!(copies_in(dir.path()), ["codebot.db.before-update-2.0.3", "codebot.db.before-update-2.0.4", "codebot.db.pre-rust-0.1.0"]);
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
    change(dir.path(), "UPDATE sqlite_sequence SET seq = 200 WHERE name = 'orchestration_events'");
    assert!(backup_before_upgrade(dir.path(), "2.0.0").unwrap().is_some(), "fewer events are other data");
    change(dir.path(), "DELETE FROM cb_schema_migrations WHERE version = (SELECT MAX(version) FROM cb_schema_migrations)");
    assert!(backup_before_upgrade(dir.path(), "2.0.0").unwrap().is_some(), "another version is other data");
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

fn damage_a_table_that_no_start_reads(folder: &Path) {
    use std::io::{Seek, SeekFrom, Write};
    change(folder, "CREATE TABLE filler (text TEXT); INSERT INTO filler VALUES (hex(randomblob(40000)))");
    let database = folder.join("codebot.db");
    let root = count(&database, "SELECT rootpage FROM sqlite_master WHERE name = 'filler'");
    let page = count(&database, "PRAGMA page_size");
    let mut file = std::fs::OpenOptions::new().write(true).open(&database).unwrap();
    file.seek(SeekFrom::Start(((root - 1) * page) as u64)).unwrap();
    file.write_all(&[0xff; 100]).unwrap();
    file.sync_all().unwrap();
}

#[test]
fn a_start_checks_the_database_only_after_a_stop_without_a_quit() {
    let dir = tempfile::tempdir().unwrap();
    let wal = dir.path().join("codebot.db-wal");
    let first = MainDb::new(Some(dir.path().to_path_buf()));
    first.call("db:init", &json!({})).unwrap();
    assert!(first.close(Duration::from_secs(5)));
    assert!(!wal.exists());
    damage_a_table_that_no_start_reads(dir.path());
    assert!(!wal.exists());
    for start in 1..=2 {
        drop(CodeBotDb::open_for_app(dir.path(), "1.0.0").unwrap_or_else(|error| panic!("start {start} checked the database: {error}")));
        assert!(!wal.exists());
    }
    std::fs::write(&wal, "").unwrap();
    let Err(error) = CodeBotDb::open_for_app(dir.path(), "1.0.0") else { panic!("the start after a stop did not check the database") };
    assert_eq!(error.to_string(), "CodeBot database failed its integrity check.");
    assert!(wal.exists());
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
