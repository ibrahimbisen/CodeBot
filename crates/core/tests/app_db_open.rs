//! M2 (CORE3): the app core opens `codebot.db` at its start, before any group asks for it, with the app's version
//! (Electron main: `startRustMainDb({ userData, appVersion })` of `src/main/application-services.ts`). Before, the first
//! opener was a task that a group spawned, so a group's `db:init` without a version could come first and name the
//! backup before an upgrade after the crate's version.
use codebot_core::{Services, ServicesConfig};
use std::path::Path;

fn app_core(data: &Path, version: &str) -> Services {
    codebot_core::channels::use_test_keys(None);
    Services::register_with(
        ServicesConfig::with_shared_folders(vec![]).with_user_data(data.to_path_buf()).with_app_version(version),
    )
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_app_core_opens_the_database_at_its_start() {
    let data = tempfile::tempdir().unwrap();
    let services = app_core(data.path(), "9.9.9-test");
    // At once: no call was made, no task had to run.
    assert!(data.path().join("codebot.db").is_file());
    services.background.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_backup_before_an_upgrade_has_the_apps_version() {
    let data = tempfile::tempdir().unwrap();
    {
        // A database that needs its migrations (no schema of the app yet).
        let old = rusqlite::Connection::open(data.path().join("codebot.db")).unwrap();
        old.execute_batch("CREATE TABLE legacy (id INTEGER PRIMARY KEY); INSERT INTO legacy DEFAULT VALUES;").unwrap();
    }
    let services = app_core(data.path(), "9.9.9-test");
    assert!(data.path().join("codebot.db.before-update-9.9.9-test").is_file());
    let crate_version = format!("codebot.db.before-update-{}", env!("CARGO_PKG_VERSION"));
    assert!(!data.path().join(crate_version).exists());
    services.background.shutdown().await;
}
