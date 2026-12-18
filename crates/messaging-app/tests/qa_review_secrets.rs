//! REVIEW-PORT checks of the secrets that the messaging app keeps. The bugs are in
//! `69bec9a41:docs/rust-migration/status/review-port.md`.
use std::collections::HashMap;
use std::sync::Arc;

use codebot_app_services::AppServices;
use codebot_messaging::direct::driver::DirectClientOptions;
use codebot_messaging::direct::vault::MemoryVault;
use codebot_messaging::direct::DirectOrigins;
use codebot_messaging::history::{MemoryHistoryStore, MessagingHistoryStore};
use codebot_messaging::host::MessagingHost;
use codebot_messaging::store::{MemoryMessagingStore, MessagingStore};
use codebot_messaging_app::credentials::{CREDENTIAL_FILE, CredentialStore};
use codebot_messaging_app::{MessagingApp, MessagingAppConfig};
use codebot_services::FakeCipher;

/// RP-017 (MSG3): Electron's `MessagingCredentialStore` gives every saved token of a connection (all values but the
/// display names) to the process-wide redaction of `@codebot/logging` (`registerSecretValue`,
/// src/main/messaging-credential-store.ts:25), when it loads the file and when it saves. The Rust app gives them only to
/// its own `Redactor` (`crates/messaging-app/src/app.rs:122`, the sink of `CredentialStore`). The Tauri shell redacts
/// main.log and browser text with the process registry (`codebot_runtime::redaction::redact_text`,
/// `tauri-shell/src/features/logs.rs:86`, `browser.rs:218`), so a Slack, Discord or Telegram bot token that shows in a
/// log line or a page stays readable there.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn rp017_saved_messaging_tokens_are_redacted_in_the_process() {
    let folder = tempfile::tempdir().unwrap();
    // A value that no built-in pattern of `redaction.rs` hides (a Slack `xoxb-` or Telegram `123:ABC` token would be
    // hidden by the patterns alone): a Discord bot token or a Slack signing secret has no such pattern.
    let token = "qa-review-discord-bot-token-7Hq2Lm";
    // A credential file as the app saves it (the same cipher), made without any secret sink.
    let saved = CredentialStore::new(folder.path().join(CREDENTIAL_FILE), Arc::new(FakeCipher { persist: true }), None);
    saved.load();
    let values: HashMap<String, String> =
        [("botToken".to_owned(), token.to_owned()), ("chatTitle".to_owned(), "Team chat".to_owned())].into();
    saved.set("connection-1", values).await.unwrap();

    // The app loads the file when it is made (`credentials.load()`).
    let (events, mut host_events) = tokio::sync::mpsc::channel(8);
    tokio::spawn(async move { while host_events.recv().await.is_some() {} });
    let origins = DirectOrigins {
        slack_api: "http://127.0.0.1:9".into(),
        discord_api: "http://127.0.0.1:9".into(),
        discord_gateway: "ws://127.0.0.1:9".into(),
        telegram_api: "http://127.0.0.1:9".into(),
    };
    let host = Arc::new(MessagingHost::with_settings(
        events,
        Arc::new(MemoryVault::default()),
        None,
        origins,
        DirectClientOptions::default(),
    ));
    let config = MessagingAppConfig {
        user_data: folder.path().to_path_buf(),
        services: AppServices::default(),
        db: Arc::new(codebot_db::endpoints::MainDb::new(None)),
        host,
        whatsapp: None,
        cipher: Arc::new(FakeCipher { persist: true }),
    };
    let _app = MessagingApp::with_stores(
        config,
        Arc::new(MemoryMessagingStore::default()) as Arc<dyn MessagingStore>,
        Arc::new(MemoryHistoryStore::new()) as Arc<dyn MessagingHistoryStore>,
    );

    let shown = codebot_runtime::redaction::redact_text(&format!("the bot answered with {token}"));
    assert!(!shown.contains(token), "the saved messaging token is not redacted in the process: {shown}");
}
