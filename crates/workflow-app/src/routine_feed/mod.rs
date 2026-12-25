//! The `routineFeed` channels (src/main/ipc/routine-feed-handlers.ts): the calendar feed of the routines
//! ([`server::RoutineFeedServer`]), its document ([`calendar::feed_document`]) and its iCalendar text ([`ics`]).
pub mod calendar;
pub mod ics;
pub mod server;

use crate::db::{Database, text};
use crate::fail::{Failure, Outcome};
use crate::js;
use calendar::{FeedSource, feed_document};
use codebot_app_services::AppServices;
use codebot_bridge::protocol::RpcError;
use codebot_bridge::server::{Call, Registry};
use serde_json::Value;
use server::{FeedDocument, RoutineFeedServer};
use std::sync::Arc;

/// The request channels (`handler`: no payload).
pub const METHODS: &[&str] = &["routine-feed:get", "routine-feed:create", "routine-feed:remove"];
/// No events.
pub const EVENTS: &[&str] = &[];

/// The reads of the feed: the agent service of `codebot_app_services` and the channel store in `codebot.db`.
pub struct AppFeedSource {
    db: Database,
    services: AppServices,
    runtime: tokio::runtime::Handle,
}

impl AppFeedSource {
    /// Must be called inside a tokio runtime.
    pub fn new(db: Database, services: AppServices) -> Self {
        Self { db, services, runtime: tokio::runtime::Handle::current() }
    }

    /// `localRoutineFeedDocument(service, translate)`.
    pub fn document(self) -> FeedDocument {
        Arc::new(move |agent_id| feed_document(&self, agent_id.as_deref(), js::now_ms()))
    }
}

/// True for the failure of a read of `projection_channels` before the agent service made the table.
fn no_channel_table(failure: &Failure) -> bool {
    failure.message.contains("no such table: projection_channels")
}

impl FeedSource for AppFeedSource {
    fn agents(&self) -> Outcome<Vec<Value>> {
        let agents = self.services.agents();
        self.runtime.block_on(agents.list_agents()).map_err(Failure::from)
    }

    fn open_channel_ids(&self) -> Outcome<Vec<String>> {
        let rows = match self.db.all("SELECT channel_id FROM projection_channels ORDER BY rowid", Vec::new()) {
            Ok(rows) => rows,
            Err(failure) if no_channel_table(&failure) => return Ok(Vec::new()),
            Err(failure) => return Err(failure),
        };
        let archived = self.db.all(
            "SELECT channel_id FROM projection_channels WHERE json_extract(channel_json, '$.archived') = 1",
            Vec::new(),
        )?;
        let archived: Vec<String> =
            archived.iter().map(|row| crate::db::required_string(row, "channel_id")).collect::<Outcome<_>>()?;
        let mut ids = Vec::new();
        for row in &rows {
            let id = crate::db::required_string(row, "channel_id")?;
            if !archived.contains(&id) {
                ids.push(id);
            }
        }
        Ok(ids)
    }

    fn channel_name(&self, channel_id: &str) -> Outcome<String> {
        let row = self
            .db
            .get("SELECT channel_json FROM projection_channels WHERE channel_id = ?", vec![text(channel_id)])?
            .ok_or_else(|| Failure::text(crate::text::text("error.backend.channelNotFound")))?;
        let channel = codebot_db::line_json::parse_stored(&crate::db::required_string(&row, "channel_json")?)
            .map_err(|error| Failure::text(error.to_string()))?;
        let title = js::trim(channel["title"].as_str().unwrap_or_default());
        Ok(if title.is_empty() { channel["name"].as_str().unwrap_or_default().to_owned() } else { title.to_owned() })
    }

    fn agent_routines(&self, agent_id: &str) -> Outcome<Vec<Value>> {
        let agents = self.services.agents();
        self.runtime.block_on(agents.list_routines(agent_id)).map_err(Failure::from)
    }

    fn channel_routines(&self, channel_id: &str) -> Outcome<Vec<Value>> {
        let agents = self.services.agents();
        self.runtime.block_on(agents.list_channel_routines(channel_id)).map_err(Failure::from)
    }
}

/// Registers [`METHODS`] on `server`.
pub fn register(registry: &mut Registry, server: &Arc<RoutineFeedServer>) {
    for method in METHODS {
        let server = Arc::clone(server);
        registry.register(method, move |call: Call| {
            let server = Arc::clone(&server);
            async move {
                match call.method.as_str() {
                    "routine-feed:get" => Ok(server.status().await),
                    "routine-feed:create" => server.create().await.map_err(RpcError::from),
                    _ => server.remove().await.map_err(RpcError::from),
                }
            }
        });
    }
}
