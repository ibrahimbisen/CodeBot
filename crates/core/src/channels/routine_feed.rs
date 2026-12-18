//! `routineFeed` (`IPC_ENDPOINTS.routineFeed`), owner WF-PORT. Electron: `src/main/ipc/routine-feed-handlers.ts`. The
//! feed server, its document and its handlers are in `codebot_workflow_app::routine_feed`.
//!
//! How to add a channel: `crates/tauri-shell/tools/tauri-ipc.md`, "How to add a channel".
use super::{Context, Group, SECRET_STORAGE_UNAVAILABLE};
use codebot_bridge::server::Registry;
use codebot_services::Cipher;
use codebot_services::secret_cipher::AppCipher;
use codebot_workflow_app::db::Database;
use codebot_workflow_app::fail::{Failure, Outcome};
use codebot_workflow_app::routine_feed::server::{FEED_FILE, FeedCipher, RoutineFeedServer};
use codebot_workflow_app::routine_feed::{self, AppFeedSource};
use std::sync::Arc;

pub const GROUP: Group = Group {
    name: "routineFeed",
    requests: &["routine-feed:get", "routine-feed:create", "routine-feed:remove"],
    remote: &[],
    events: &[],
    register,
};

/// `TEARDOWN_ORDER.routineFeed` of application-services.ts.
const TEARDOWN_ORDER: f64 = 104.0;

/// The app's secret cipher (`secretCipher`) for the feed token.
struct FeedSecrets(AppCipher);

/// The cipher throws `new Error(text)`: the reference comes from the text (`Failure::text`).
impl FeedCipher for FeedSecrets {
    fn encrypt(&self, plain: &str) -> Outcome<Vec<u8>> {
        self.0.encrypt(plain).map_err(|error| Failure::text(error.message))
    }

    fn decrypt(&self, sealed: &[u8]) -> Outcome<String> {
        self.0.decrypt(sealed).map_err(|error| Failure::text(error.message))
    }

    /// `registerSecretValue(token)` of `#open` (RP-017).
    fn register_secret(&self, token: &str) {
        codebot_runtime::redaction::register_secret_value(token, false);
    }
}

fn register(registry: &mut Registry, context: &Context) {
    let db = Database::new(Arc::clone(&context.db), context.user_data.clone(), context.app_version.clone());
    let document = AppFeedSource::new(db, context.services.clone()).document();
    let server = RoutineFeedServer::new(
        context.user_data.join(FEED_FILE),
        Arc::new(FeedSecrets(context.cipher(SECRET_STORAGE_UNAVAILABLE))),
        document,
    );
    routine_feed::register(registry, &server);
    // Electron opens the stored feed when the services start (`routineFeed.start()`).
    let starting = Arc::clone(&server);
    tokio::spawn(async move { starting.start().await });
    context.on_shutdown(TEARDOWN_ORDER, "the routine feed", move || async move { server.stop().await });
}
