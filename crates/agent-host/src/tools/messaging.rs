//! The messaging tools of the `codebot` namespace: `messaging_list_places`, `messaging_post`, `messaging_history`,
//! `messaging_remember` and `messaging_forget_memory` (`MessagingThreads.outboundTool` and `.tool`). The tools are
//! the runtime's [`MessagingTools`]; this module is their [`MessagingHost`] on the agent host.
//!
//! The host reads the messaging tables itself (the connections, the links, the pings and the facts of a connection).
//! The running chat apps (the places, the history and the posts of a connection, and whether its saved keys are
//! readable) are the app's messaging service: the core sets [`AppMessaging`] ([`set_app_messaging`]). Without it, a
//! connection "does not run now", as in a TypeScript app whose messaging service has not started.
use super::env::{Res, gap};
use super::host_env::HostEnv;
use super::request::ToolRequest;
use crate::host::AgentHost;
use crate::providers::BoxFuture as AppFuture;
use codebot_db::messaging_memory::{MESSAGING_MEMORY_LIMIT, MessagingMemoryStore};
use codebot_runtime::tools::net::messaging::{
    ConnectionRecord, HistoryFilter, MESSAGING_NOT_RUNNING, MessagingHost, MessagingLink, MessagingTools, PingInput,
};
use codebot_runtime::tools::net::{BoxFuture, NetCtx, NetHandler};
use codebot_runtime::tools::{ToolCall, ToolError};
use serde_json::{Value, json};
use std::sync::{Arc, PoisonError};

/// The app's messaging service as the agents' tools use it (`MessagingOutbound` and the history source of
/// `MessagingThreads`, `githubConnected` and `passwordManagerConnected` of the router's options).
pub trait AppMessaging: Send + Sync {
    /// `outbound.keysUnreadable(connectionId)`.
    fn keys_unreadable(&self, connection_id: &str) -> bool;
    /// `outbound.places(connectionId)`: `{ places, note? }` or `{ error }`.
    fn places(&self, connection_id: &str) -> AppFuture<Value>;
    /// `outbound.history(connectionId, placeId, limit, filter)`: `{ history }` or `{ error }`.
    fn history(&self, connection_id: &str, place_id: &str, limit: u64, filter: Value) -> AppFuture<Value>;
    /// `outbound.post(connectionId, { platformChannelId, replyThreadId }, markdown, files, embeds)`: `{ posted, ... }`
    /// or `{ error, failure }`. The text is redacted for a chat app before it goes out (`redactPostText`).
    fn post(
        &self,
        connection_id: &str,
        place_id: &str,
        reply_to: Option<&str>,
        markdown: &str,
        files: Vec<Value>,
        embeds: Vec<Value>,
    ) -> AppFuture<Value>;
    /// The history source (`recentMessages(link, scope, limit, filter)`) for the decoded link: the history, `None` when
    /// the connection does not run, the error text when the read failed.
    fn recent_messages(&self, link: Value, scope: &str, limit: u64, filter: Value) -> AppFuture<Result<Option<Value>, String>>;
    fn prompt_context(&self, link: Value, origin: Value) -> AppFuture<Result<Value, String>>;
    fn posts_as_owner(&self, connection_id: &str, platform_channel_id: &str) -> bool;
    fn mention(&self, mention: Value) -> AppFuture<String>;
    /// `githubConnector.mcpServer() !== null`.
    fn github_connected(&self) -> bool;
    /// `passwordManagerConnected(manager)`.
    fn password_manager_connected(&self, manager: &str) -> bool;
    /// `catalogPluginServers`: the MCP servers of the bundled plugin catalog (`loadCatalogPluginServers`). None when
    /// the app has no catalog folder.
    fn catalog_plugin_servers(&self) -> Vec<codebot_catalog::plugins::CatalogPluginServer> {
        Vec::new()
    }
}

/// Sets (or clears) the app's messaging service for the tools.
pub fn set_app_messaging(host: &AgentHost, messaging: Option<Arc<dyn AppMessaging>>) {
    *host.tools().messaging.write().unwrap_or_else(PoisonError::into_inner) = messaging;
}

pub(crate) fn app_messaging(host: &AgentHost) -> Option<Arc<dyn AppMessaging>> {
    host.tools().messaging.read().unwrap_or_else(PoisonError::into_inner).clone()
}

/// One messaging call (the gates of `#handleCodeBotTool` ran before): the answer, or the failure that the router words
/// for the model.
pub async fn handle(env: &HostEnv, request: &ToolRequest, params: &Value, sender: &str) -> Res<Value> {
    let Some(call) = ToolCall::from_json(params) else {
        return Err(ToolError::Failed("Invalid dynamic tool request.".to_string()));
    };
    let tools = MessagingTools::new(Arc::new(HostMessaging::new(env.host())));
    let ctx = NetCtx { call: &call, sender: Some(sender), cancel: &request.signal };
    match tools.handle(ctx).await? {
        Some(answer) => Ok(answer),
        None => gap("messaging.tool"),
    }
}

/// A statement of the messaging catalogue (`db:messaging.q`) or one of its endpoints.
pub(super) fn db_call(host: &AgentHost, op: &str, input: &Value) -> Result<Value, String> {
    host.with_db(|db| codebot_db::messaging::call(db, op, input).map_err(|error| error.to_string()))
        .map_err(|error| error.message)?
}

fn query(host: &AgentHost, statement: &str, args: Value) -> Result<Value, String> {
    db_call(host, "q", &json!({ "op": statement, "args": args }))
}

fn text(row: &Value, column: &str) -> String {
    row.get(column).and_then(Value::as_str).unwrap_or_default().to_string()
}

/// A connection row of `projection_messaging_connections`, as `decodeConnection` reads it.
pub(super) struct ConnectionRow {
    pub connection_id: String,
    pub platform: String,
    pub workspace_name: String,
    pub enabled: bool,
    pub orchestrator_agent_id: Option<String>,
    pub last_error_code: Option<String>,
}

/// `messaging.store.connections()`. A failed read is logged and gives no connections.
pub(super) fn connections(host: &AgentHost) -> Vec<ConnectionRow> {
    let rows = match query(host, "connections", json!([])) {
        Ok(Value::Array(rows)) => rows,
        Ok(_) => Vec::new(),
        Err(error) => {
            tracing::warn!(%error, "The messaging connections could not be read.");
            Vec::new()
        }
    };
    rows.iter()
        .map(|row| ConnectionRow {
            connection_id: text(row, "connection_id"),
            platform: text(row, "platform"),
            workspace_name: text(row, "workspace_name"),
            enabled: row.get("enabled").and_then(Value::as_f64) == Some(1.0),
            orchestrator_agent_id: row.get("orchestrator_agent_id").and_then(Value::as_str).map(str::to_string),
            last_error_code: row.get("last_error_code").and_then(Value::as_str).map(str::to_string),
        })
        .collect()
}

/// [`MessagingHost`] on the agent host.
struct HostMessaging {
    host: Arc<AgentHost>,
    app: Option<Arc<dyn AppMessaging>>,
}

impl HostMessaging {
    fn new(host: &Arc<AgentHost>) -> Self {
        Self { host: Arc::clone(host), app: app_messaging(host) }
    }

    fn env(&self) -> HostEnv {
        HostEnv::detached(&self.host)
    }

    /// The stored link row of the thread, decoded (`decodeLink`).
    fn link(&self, statement: &str, key: &str) -> Option<Value> {
        let row = query(&self.host, statement, json!([key]))
            .inspect_err(|error| tracing::warn!(%error, "A messaging link could not be read."))
            .ok()?;
        super::host_env::decode_link(&row).inspect_err(|error| tracing::warn!(%error, "A messaging link is invalid.")).ok()?
    }

    fn memories<T>(&self, work: impl FnOnce(&MessagingMemoryStore<'_>) -> Result<T, String>) -> Result<T, String> {
        self.host.with_db(|db| work(&MessagingMemoryStore::new(db))).map_err(|error| error.message)?
    }
}

impl MessagingHost for HostMessaging {
    fn public_thread_id(&self, agent_id: &str, thread_id: &str) -> String {
        use super::env::ToolEnv;
        self.env().public_thread_id(agent_id, thread_id).unwrap_or_else(|_| thread_id.to_string())
    }

    fn link_for_thread(&self, thread_id: &str) -> Option<MessagingLink> {
        let link = self.link("linkForThread", thread_id)?;
        Some(MessagingLink {
            link_id: text(&link, "linkId"),
            agent_id: text(&link, "agentId"),
            connection_id: text(&link, "connectionId"),
            is_direct: link.get("isDirect") == Some(&Value::Bool(true)),
        })
    }

    fn turn_serves_external_chat(&self, agent_id: &str, turn_id: &str) -> bool {
        self.env().mailbox(|mailbox| mailbox.turn_serves_external_chat(agent_id, turn_id))
    }

    fn connections(&self) -> Vec<ConnectionRecord> {
        connections(&self.host)
            .into_iter()
            .map(|row| ConnectionRecord {
                connection_id: row.connection_id,
                platform: row.platform,
                workspace_name: row.workspace_name,
                enabled: row.enabled,
            })
            .collect()
    }

    fn has_outbound(&self) -> bool {
        self.app.is_some()
    }

    fn outbound_places<'a>(&'a self, connection_id: &'a str) -> BoxFuture<'a, Value> {
        Box::pin(async move {
            match &self.app {
                Some(app) => app.places(connection_id).await,
                None => json!({ "error": MESSAGING_NOT_RUNNING }),
            }
        })
    }

    fn outbound_history<'a>(
        &'a self,
        connection_id: &'a str,
        place_id: &'a str,
        limit: u64,
        filter: &'a HistoryFilter,
    ) -> BoxFuture<'a, Value> {
        Box::pin(async move {
            match &self.app {
                Some(app) => app.history(connection_id, place_id, limit, filter.to_json()).await,
                None => json!({ "error": MESSAGING_NOT_RUNNING }),
            }
        })
    }

    fn outbound_post<'a>(
        &'a self,
        connection_id: &'a str,
        place_id: &'a str,
        reply_to: Option<&'a str>,
        markdown: &'a str,
        files: Vec<Value>,
        embeds: &'a [Value],
    ) -> BoxFuture<'a, Value> {
        Box::pin(async move {
            match &self.app {
                Some(app) => app.post(connection_id, place_id, reply_to, markdown, files, embeds.to_vec()).await,
                None => json!({ "error": MESSAGING_NOT_RUNNING, "failure": "not-running" }),
            }
        })
    }

    /// The router's `openFiles(paths)`: `#attachments.openSources(agentId, paths, { allowAnyReadablePath: false })`,
    /// each file at most `ATTACHMENT_LIMITS.fileBytes`, as `MessagingAnswerFile` values. The files are closed after.
    fn open_files<'a>(&'a self, agent_id: &'a str, paths: &'a [String]) -> BoxFuture<'a, Result<Vec<Value>, String>> {
        Box::pin(async move {
            let host = Arc::clone(&self.host);
            let (agent_id, paths) = (agent_id.to_string(), paths.to_vec());
            let sources = tokio::task::spawn_blocking(move || super::attachments::open_sources(&host, &agent_id, &paths))
                .await
                .map_err(|error| error.to_string())??;
            let limit = crate::mailbox::files::MAX_FILE_BYTES;
            let mut files = Vec::with_capacity(sources.len());
            for source in &sources {
                let name = std::path::Path::new(&source.path)
                    .file_name()
                    .map(|name| name.to_string_lossy().into_owned())
                    .unwrap_or_default();
                let size = source.file.metadata().map_err(|error| error.to_string())?.len();
                if size > limit {
                    return Err(format!("{name} is larger than {limit} bytes."));
                }
                let mime_type = crate::mailbox::names::attachment_mime_type_for_name(&name);
                files.push(json!({ "name": name, "path": source.path, "mimeType": mime_type }));
            }
            Ok(files)
        })
    }

    fn link_by_key_exists(&self, connection_id: &str, place_id: &str, thread_key: &str) -> bool {
        query(&self.host, "linkByKey", json!([connection_id, place_id, thread_key])).is_ok_and(|row| !row.is_null())
    }

    fn ping_count(&self, connection_id: &str, place_id: &str, thread_key: &str) -> usize {
        query(&self.host, "pings", json!([connection_id, place_id, thread_key]))
            .ok()
            .and_then(|rows| rows.as_array().map(Vec::len))
            .unwrap_or(0)
    }

    fn save_pings(&self, input: PingInput) -> Result<(), String> {
        let saved = db_call(
            &self.host,
            "savePings",
            &json!({
                "connectionId": input.connection_id,
                "platformChannelId": input.platform_channel_id,
                "threadKey": input.thread_key,
                "userIds": input.user_ids,
                "agentId": input.agent_id,
                "text": input.text,
            }),
        );
        if let Err(error) = &saved {
            tracing::warn!(%error, "A ping was not recorded.");
        }
        saved.map(drop)
    }

    fn has_history_source(&self) -> bool {
        self.app.is_some()
    }

    fn read_link_history<'a>(
        &'a self,
        link: &'a MessagingLink,
        scope: &'a str,
        limit: u64,
        filter: &'a HistoryFilter,
    ) -> BoxFuture<'a, Result<Option<Value>, String>> {
        Box::pin(async move {
            let Some(app) = &self.app else { return Ok(None) };
            let Some(stored) = self.link("link", &link.link_id) else {
                return Err("The messaging link is gone.".to_string());
            };
            app.recent_messages(stored, scope, limit, filter.to_json()).await
        })
    }

    fn save_memory(
        &self,
        connection_id: &str,
        text: &str,
        memory_id: Option<&str>,
        source_turn_id: &str,
        command_id: &str,
    ) -> Result<String, String> {
        self.memories(|store| {
            store.save_from_tool(connection_id, text, memory_id, source_turn_id, command_id).map_err(|error| error.to_string())
        })
    }

    fn memory_count(&self, connection_id: &str) -> usize {
        self.memories(|store| store.count(connection_id).map_err(|error| error.to_string())).unwrap_or(0)
    }

    fn memory_limit(&self) -> usize {
        MESSAGING_MEMORY_LIMIT
    }

    fn delete_memory(&self, connection_id: &str, memory_id: &str) -> bool {
        self.memories(|store| store.delete(connection_id, memory_id).map_err(|error| error.to_string()))
            .inspect_err(|error| tracing::warn!(%error, "A messaging memory could not be deleted."))
            .unwrap_or(false)
    }
}
