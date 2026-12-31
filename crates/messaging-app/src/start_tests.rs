use crate::app::{MessagingApp, MessagingAppConfig};
use crate::credentials::{CREDENTIAL_FILE, Values};
use codebot_db::endpoints::MainDb;
use codebot_messaging::direct::vault::{MemoryVault, TokenVault};
use codebot_messaging::history::MessagingHistoryStore as _;
use codebot_messaging::host::MessagingHost;
use codebot_messaging::js::{iso_from_ms, now_ms};
use codebot_messaging::types::{ContextEntry, Platform};
use std::path::Path;
use std::sync::Arc;

const DAY_MS: i64 = 24 * 60 * 60 * 1000;

fn app(folder: &Path) -> Arc<MessagingApp> {
    let (events, _) = tokio::sync::mpsc::channel(8);
    let vault = Arc::new(MemoryVault::default()) as Arc<dyn TokenVault>;
    MessagingApp::new(MessagingAppConfig {
        user_data: folder.to_path_buf(),
        services: codebot_app_services::AppServices::default(),
        db: Arc::new(MainDb::new(Some(folder.to_path_buf()))),
        host: Arc::new(MessagingHost::new(events, vault, None)),
        whatsapp: None,
        cipher: Arc::new(codebot_services::FakeCipher { persist: true }),
    })
}

#[tokio::test]
async fn saved_messages_stay_for_90_days() {
    let folder = tempfile::tempdir().unwrap();
    let app = app(folder.path());
    let connection = app.store().ensure_connection(Platform::Slack, "T1", "Work").unwrap().connection_id;
    let save = |id: &str, days: i64| {
        let entry = ContextEntry {
            id: id.into(),
            author_name: "Ann".into(),
            text: "hi".into(),
            sent_at: iso_from_ms(now_ms() - days * DAY_MS),
            files: None,
        };
        assert!(app.history().save(&connection, "chat", "thread", "ann", &entry, &entry.sent_at));
    };
    save("too old", 91);
    save("kept", 60);
    app.prune_history().await;
    let left: Vec<String> = app.history().latest(&connection, "chat", 10).into_iter().map(|row| row.entry.id).collect();
    assert_eq!(left, ["kept"]);
}

#[tokio::test]
async fn a_database_that_cannot_be_read_keeps_the_logins() {
    let folder = tempfile::tempdir().unwrap();
    let tokens = folder.path().join(CREDENTIAL_FILE);
    let first = app(folder.path());
    let known = first.store().ensure_connection(Platform::Slack, "T1", "Work").unwrap().connection_id;
    for id in [known.as_str(), "removed"] {
        first.credentials().set(id, Values::from([("botToken".into(), "token".into())])).await.unwrap();
    }
    drop(first);
    let saved = std::fs::read(&tokens).unwrap();

    let locked = tempfile::tempdir().unwrap();
    std::fs::create_dir(locked.path().join("codebot.db")).unwrap();
    std::fs::write(locked.path().join(CREDENTIAL_FILE), &saved).unwrap();
    let broken = app(locked.path());
    assert!(broken.store().try_connections().is_err());
    broken.start().await;
    assert_eq!(std::fs::read(locked.path().join(CREDENTIAL_FILE)).unwrap(), saved);
    broken.stop().await;

    let good = app(folder.path());
    good.start().await;
    assert_eq!(good.credentials().keys(), [known]);
    good.stop().await;
}
