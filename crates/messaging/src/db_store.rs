//! The messaging stores over `codebot-db` (feature `db`): the SQL of `messaging-store.ts` and
//! `messaging-history-store.ts` runs through the statement catalogue of `codebot_db::messaging` (`q`, with the
//! same positional arguments the TypeScript binds) and its multi-statement endpoints. Ids and the clock stay here,
//! like in the TypeScript. A failed statement is logged and reads as "nothing found" / "nothing changed".
use crate::history::{MessagingHistoryStore, ThreadedEntry, matches_history_filter};
use crate::js::now_iso;
use crate::store::{
    AllowedRole, AllowedSender, ConnectionChanges, ConnectionRecord, Link, LinkInput,
    MessagingStore, Ping, PingInput, SenderKind, StoreError,
};
use crate::types::{ContextEntry, HistoryFilter, InboundFile, Platform};
use codebot_db::endpoints::MainDb;
use codebot_db::messaging;
use codebot_db::store::CodeBotDb;
use serde_json::{Value, json};
use std::collections::HashSet;
use std::sync::{Arc, Mutex};

const LINK_LIST_LIMIT: i64 = 200;
const CONTEXT_MESSAGES: i64 = 200;
const RECENT_PAGE: usize = 200;

/// One database connection shared by both stores (a SQLite connection is used by one thread at a time).
#[derive(Clone)]
pub struct SharedDb(Connection);

#[derive(Clone)]
enum Connection {
    /// A connection of the stores' own.
    Own(Arc<Mutex<CodeBotDb>>),
    /// The app's one connection (`codebot.db` of the core, `MainDb`), opened at the first call.
    Main(Arc<MainDb>),
}

impl SharedDb {
    pub fn new(db: CodeBotDb) -> Self {
        Self(Connection::Own(Arc::new(Mutex::new(db))))
    }

    /// The stores over the app's main database (the app without TypeScript, `codebot-messaging-app`). It opens the
    /// file in the app data folder at the first call (`db:init`), if it is not open yet.
    pub fn over_main(db: Arc<MainDb>) -> Self {
        Self(Connection::Main(db))
    }

    fn call(&self, op: &str, input: &Value) -> Result<Value, StoreError> {
        match &self.0 {
            Connection::Own(db) => {
                let db = db.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
                messaging::call(&db, op, input).map_err(|e| StoreError::Failed(e.to_string()))
            }
            Connection::Main(main) => {
                if main.with_db(|_| ()).is_none() {
                    main.call("db:init", &Value::Null)
                        .map_err(|e| StoreError::Failed(e.message.clone()))?;
                }
                main.with_db(|db| messaging::call(db, op, input).map_err(|e| StoreError::Failed(e.to_string())))
                    .unwrap_or_else(|| Err(StoreError::Failed("The database is not open.".to_string())))
            }
        }
    }

    /// One catalogue statement: rows for `all`, a row or null for `get`, the change count for `run`.
    fn q(&self, op: &str, args: Vec<Value>) -> Value {
        self.try_q(op, args).unwrap_or_else(|error| {
            tracing::warn!(op, %error, "A messaging statement failed.");
            Value::Null
        })
    }

    fn try_q(&self, op: &str, args: Vec<Value>) -> Result<Value, StoreError> {
        self.call("q", &json!({"op": op, "args": args}))
    }
}

fn logged<T: Default>(op: &str, read: Result<T, StoreError>) -> T {
    read.unwrap_or_else(|error| {
        tracing::warn!(op, %error, "A messaging statement failed.");
        T::default()
    })
}

fn rows(value: Value) -> Vec<Value> {
    match value {
        Value::Array(list) => list,
        _ => Vec::new(),
    }
}

fn text(row: &Value, key: &str) -> String {
    row.get(key)
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string()
}

fn optional(row: &Value, key: &str) -> Option<String> {
    row.get(key).and_then(Value::as_str).map(str::to_string)
}

fn nullable(value: &Option<String>) -> Value {
    value.as_ref().map_or(Value::Null, |v| json!(v))
}

fn connection_of(row: &Value) -> Option<ConnectionRecord> {
    let platform = match row.get("platform").and_then(Value::as_str)? {
        "slack" => Platform::Slack,
        "discord" => Platform::Discord,
        "telegram" => Platform::Telegram,
        "whatsapp" => Platform::Whatsapp,
        _ => return None,
    };
    Some(ConnectionRecord {
        connection_id: text(row, "connection_id"),
        platform,
        workspace_id: text(row, "workspace_id"),
        workspace_name: text(row, "workspace_name"),
        enabled: row.get("enabled").and_then(Value::as_i64) == Some(1),
        bot_user_id: optional(row, "bot_user_id"),
        app_id: optional(row, "app_id"),
        orchestrator_agent_id: optional(row, "orchestrator_agent_id"),
        last_error_code: optional(row, "last_error_code"),
    })
}

fn link_of(row: &Value) -> Link {
    Link {
        link_id: text(row, "link_id"),
        connection_id: text(row, "connection_id"),
        agent_id: text(row, "agent_id"),
        platform_channel_id: text(row, "platform_channel_id"),
        thread_key: text(row, "thread_key"),
        is_direct: row.get("is_direct").and_then(Value::as_i64) == Some(1),
        thread_id: text(row, "thread_id"),
        title: text(row, "title"),
        history_cursor: optional(row, "history_cursor"),
        updated_at: text(row, "updated_at"),
    }
}

pub struct DbMessagingStore {
    db: SharedDb,
}

impl DbMessagingStore {
    pub fn new(db: SharedDb) -> Self {
        Self { db }
    }
}

impl MessagingStore for DbMessagingStore {
    fn connections(&self) -> Vec<ConnectionRecord> {
        logged("connections", self.try_connections())
    }

    fn try_connections(&self) -> Result<Vec<ConnectionRecord>, StoreError> {
        let found = rows(self.db.try_q("connections", vec![])?);
        Ok(found.iter().filter_map(connection_of).collect())
    }

    fn try_connection_ids(&self) -> Result<HashSet<String>, StoreError> {
        let found = rows(self.db.try_q("connections", vec![])?);
        Ok(found
            .iter()
            .map(|row| text(row, "connection_id"))
            .collect())
    }

    fn connection_for_workspace(
        &self,
        platform: Platform,
        workspace_id: &str,
    ) -> Option<ConnectionRecord> {
        logged(
            "connectionForWorkspace",
            self.try_connection_for_workspace(platform, workspace_id),
        )
    }

    fn try_connection_for_workspace(
        &self,
        platform: Platform,
        workspace_id: &str,
    ) -> Result<Option<ConnectionRecord>, StoreError> {
        let args = vec![json!(platform.as_str()), json!(workspace_id)];
        let row = self.db.try_q("connectionForWorkspace", args)?;
        Ok(connection_of(&row))
    }

    fn connection(&self, connection_id: &str) -> Option<ConnectionRecord> {
        logged("connection", self.try_connection(connection_id))
    }

    fn try_connection(&self, connection_id: &str) -> Result<Option<ConnectionRecord>, StoreError> {
        let row = self.db.try_q("connection", vec![json!(connection_id)])?;
        Ok(connection_of(&row))
    }

    fn ensure_connection(
        &self,
        platform: Platform,
        workspace_id: &str,
        workspace_name: &str,
    ) -> Result<ConnectionRecord, StoreError> {
        if let Some(existing) = self.connection_for_workspace(platform, workspace_id) {
            return Ok(existing);
        }
        let now = now_iso();
        let id = format!("messaging-{}", uuid::Uuid::new_v4());
        self.db.try_q(
            "insertConnection",
            vec![
                json!(id),
                json!(platform.as_str()),
                json!(workspace_id),
                json!(workspace_name),
                json!(now),
                json!(now),
            ],
        )?;
        self.connection_for_workspace(platform, workspace_id)
            .ok_or_else(|| StoreError::Failed("The messaging connection was not stored.".into()))
    }

    fn update_connection(&self, connection_id: &str, changes: ConnectionChanges) {
        let changed = |value: &Option<Option<String>>| {
            [
                json!(i64::from(value.is_some())),
                nullable(&value.clone().flatten()),
            ]
        };
        let mut args = vec![
            json!(i64::from(changes.enabled.is_some())),
            json!(i64::from(changes.enabled.unwrap_or_default())),
            json!(i64::from(changes.workspace_name.is_some())),
            json!(changes.workspace_name.unwrap_or_default()),
        ];
        args.extend(changed(&changes.bot_user_id));
        args.extend(changed(&changes.app_id));
        args.extend(changed(&changes.orchestrator_agent_id));
        args.extend(changed(&changes.last_error_code));
        args.extend([json!(now_iso()), json!(connection_id)]);
        self.db.q("changeConnection", args);
    }

    fn allowed_roles(&self, connection_id: &str) -> Vec<AllowedRole> {
        logged("allowedRoles", self.try_allowed_roles(connection_id))
    }

    fn try_allowed_roles(&self, connection_id: &str) -> Result<Vec<AllowedRole>, StoreError> {
        let found = rows(self.db.try_q("allowedRoles", vec![json!(connection_id)])?);
        Ok(found
            .iter()
            .map(|row| AllowedRole {
                id: text(row, "role_id"),
                name: text(row, "role_name"),
            })
            .collect())
    }

    fn replace_allowed_roles(&self, connection_id: &str, roles: &[AllowedRole]) {
        let roles: Vec<Value> = roles
            .iter()
            .map(|r| json!({"id": r.id, "name": r.name}))
            .collect();
        if let Err(error) = self.db.call(
            "replaceAllowedRoles",
            &json!({"connectionId": connection_id, "roles": roles, "now": now_iso()}),
        ) {
            tracing::warn!(%error, "Replacing the allowed roles failed.");
        }
    }

    fn allowed_senders(&self, connection_id: &str) -> Vec<AllowedSender> {
        rows(self.db.q("allowedSenders", vec![json!(connection_id)]))
            .iter()
            .filter_map(|row| {
                let kind = match row.get("kind").and_then(Value::as_str)? {
                    "contact" => SenderKind::Contact,
                    "group" => SenderKind::Group,
                    _ => return None,
                };
                Some(AllowedSender {
                    id: text(row, "sender_id"),
                    kind,
                    name: text(row, "name"),
                    read_only: text(row, "mode") == "read",
                })
            })
            .collect()
    }

    fn set_allowed_sender_read_only(
        &self,
        connection_id: &str,
        sender_id: &str,
        read_only: bool,
    ) -> bool {
        let mode = if read_only { "read" } else { "reply" };
        self.db
            .q(
                "setSenderMode",
                vec![json!(mode), json!(connection_id), json!(sender_id)],
            )
            .as_i64()
            .unwrap_or(0)
            > 0
    }

    fn add_allowed_sender(&self, connection_id: &str, id: &str, kind: SenderKind, name: &str) {
        let kind = match kind {
            SenderKind::Contact => "contact",
            SenderKind::Group => "group",
        };
        self.db.q(
            "addSender",
            vec![
                json!(connection_id),
                json!(id),
                json!(kind),
                json!(name),
                json!(now_iso()),
            ],
        );
    }

    fn remove_allowed_sender(&self, connection_id: &str, sender_id: &str) {
        self.db
            .q("removeSender", vec![json!(connection_id), json!(sender_id)]);
    }

    fn save_pings(&self, input: &PingInput) {
        let payload = json!({
            "connectionId": input.connection_id, "platformChannelId": input.platform_channel_id, "threadKey": input.thread_key,
            "userIds": input.user_ids, "agentId": input.agent_id, "text": input.text, "now": now_iso(),
        });
        if let Err(error) = self.db.call("savePings", &payload) {
            tracing::warn!(%error, "Saving the pings failed.");
        }
    }

    fn pings(&self, connection_id: &str, platform_channel_id: &str, thread_key: &str) -> Vec<Ping> {
        logged(
            "pings",
            self.try_pings(connection_id, platform_channel_id, thread_key),
        )
    }

    fn try_pings(
        &self,
        connection_id: &str,
        platform_channel_id: &str,
        thread_key: &str,
    ) -> Result<Vec<Ping>, StoreError> {
        let args = vec![
            json!(connection_id),
            json!(platform_channel_id),
            json!(thread_key),
        ];
        let found = rows(self.db.try_q("pings", args)?);
        Ok(found
            .iter()
            .map(|row| Ping {
                user_id: text(row, "user_id"),
                agent_id: text(row, "agent_id"),
                text: text(row, "text"),
                created_at: text(row, "created_at"),
            })
            .collect())
    }

    fn link(&self, link_id: &str) -> Option<Link> {
        let row = self.db.q("link", vec![json!(link_id)]);
        (!row.is_null()).then(|| link_of(&row))
    }

    fn link_by_key(
        &self,
        connection_id: &str,
        platform_channel_id: &str,
        thread_key: &str,
    ) -> Option<Link> {
        logged(
            "linkByKey",
            self.try_link_by_key(connection_id, platform_channel_id, thread_key),
        )
    }

    fn try_link_by_key(
        &self,
        connection_id: &str,
        platform_channel_id: &str,
        thread_key: &str,
    ) -> Result<Option<Link>, StoreError> {
        let args = vec![
            json!(connection_id),
            json!(platform_channel_id),
            json!(thread_key),
        ];
        let row = self.db.try_q("linkByKey", args)?;
        Ok((!row.is_null()).then(|| link_of(&row)))
    }

    fn link_for_thread(&self, thread_id: &str) -> Option<Link> {
        let row = self.db.q("linkForThread", vec![json!(thread_id)]);
        (!row.is_null()).then(|| link_of(&row))
    }

    fn links(&self, agent_id: &str) -> Vec<Link> {
        rows(
            self.db
                .q("links", vec![json!(agent_id), json!(LINK_LIST_LIMIT)]),
        )
        .iter()
        .map(link_of)
        .collect()
    }

    fn execution_threads(&self) -> Vec<(String, String)> {
        rows(self.db.q("executionThreads", vec![]))
            .iter()
            .map(|row| (text(row, "agent_id"), text(row, "thread_id")))
            .collect()
    }

    fn ensure_link(&self, input: &LinkInput) -> Result<Link, StoreError> {
        if let Some(existing) = self.link_by_key(
            &input.connection_id,
            &input.platform_channel_id,
            &input.thread_key,
        ) {
            return Ok(existing);
        }
        let link_id = format!("messaging-link-{}", uuid::Uuid::new_v4());
        let thread_id = format!("codebot-thread-{}", uuid::Uuid::new_v4());
        self.db.call(
            "ensureLink",
            &json!({
                "commandId": format!("messaging-thread:{link_id}"), "linkId": link_id, "threadId": thread_id,
                "connectionId": input.connection_id, "agentId": input.agent_id, "platformChannelId": input.platform_channel_id,
                "threadKey": input.thread_key, "isDirect": input.is_direct, "title": input.title, "now": now_iso(),
            }),
        )?;
        self.link(&link_id)
            .ok_or_else(|| StoreError::Failed("The messaging thread was not stored.".into()))
    }

    fn touch(&self, link_id: &str, history_cursor: Option<&str>) {
        match history_cursor {
            None => self.db.q("touch", vec![json!(now_iso()), json!(link_id)]),
            Some(cursor) => self.db.q(
                "touchCursor",
                vec![json!(now_iso()), json!(cursor), json!(link_id)],
            ),
        };
    }

    fn delete_for_agent(&self, agent_id: &str) -> Result<Vec<String>, StoreError> {
        let payload = json!({"agentId": agent_id, "commandId": format!("messaging-agent-deleted:{agent_id}:{}", uuid::Uuid::new_v4()), "now": now_iso()});
        // `Invalid messaging delete result.` when the answer is not a list, like the TS store.
        match self.db.call("deleteForAgent", &payload)? {
            Value::Array(ids) => Ok(ids.iter().map(|id| id.as_str().map_or_else(|| id.to_string(), str::to_string)).collect()),
            _ => Err(StoreError::Failed("Invalid messaging delete result.".to_string())),
        }
    }

    fn restore_orchestrator(&self, agent_id: &str, connection_ids: &[String]) {
        for connection_id in connection_ids {
            if self
                .connection(connection_id)
                .is_some_and(|c| c.orchestrator_agent_id.is_none())
            {
                self.update_connection(
                    connection_id,
                    ConnectionChanges {
                        orchestrator_agent_id: Some(Some(agent_id.to_string())),
                        ..ConnectionChanges::default()
                    },
                );
            }
        }
    }

    fn thread_ids_for_agent(&self, agent_id: &str) -> Vec<String> {
        rows(self.db.q("threadIdsForAgent", vec![json!(agent_id)]))
            .iter()
            .map(|row| text(row, "thread_id"))
            .collect()
    }
}

/// `decodeFiles`: an entry with a wrong type is dropped.
fn decode_files(json: &str) -> Vec<InboundFile> {
    let Ok(Value::Array(items)) = serde_json::from_str::<Value>(json) else {
        return Vec::new();
    };
    items
        .iter()
        .filter_map(|item| {
            let object = item.as_object()?;
            let string = |key: &str| object.get(key).and_then(Value::as_str).map(str::to_string);
            Some(InboundFile {
                id: string("id")?,
                name: string("name")?,
                mime_type: string("mimeType")?,
                size: object.get("size").filter(|v| v.is_number())?.as_f64()? as u64,
                url: string("url")?,
                path: string("path"),
            })
        })
        .collect()
}

fn entry_of(row: &Value) -> ContextEntry {
    let files = decode_files(&text(row, "files_json"));
    ContextEntry {
        id: text(row, "message_id"),
        author_name: text(row, "author_name"),
        text: text(row, "text"),
        sent_at: text(row, "sent_at"),
        files: (!files.is_empty()).then_some(files),
    }
}

fn file_paths(value: Value) -> Vec<String> {
    rows(value)
        .iter()
        .flat_map(|row| decode_files(&text(row, "files_json")))
        .filter_map(|f| f.path)
        .collect()
}

pub struct DbHistoryStore {
    db: SharedDb,
}

impl DbHistoryStore {
    pub fn new(db: SharedDb) -> Self {
        Self { db }
    }

    fn files(
        &self,
        connection_id: &str,
        channel: &str,
        message_id: &str,
    ) -> Option<Vec<InboundFile>> {
        let row = self.db.q(
            "hFiles",
            vec![json!(connection_id), json!(channel), json!(message_id)],
        );
        (!row.is_null()).then(|| decode_files(&text(&row, "files_json")))
    }
}

impl MessagingHistoryStore for DbHistoryStore {
    fn save(
        &self,
        connection_id: &str,
        platform_channel_id: &str,
        thread_key: &str,
        author_id: &str,
        entry: &ContextEntry,
        saved_at: &str,
    ) -> bool {
        let files = serde_json::to_string(&entry.files.clone().unwrap_or_default())
            .unwrap_or_else(|_| "[]".into());
        self.db
            .q(
                "hSave",
                vec![
                    json!(connection_id),
                    json!(platform_channel_id),
                    json!(entry.id),
                    json!(thread_key),
                    json!(author_id),
                    json!(entry.author_name),
                    json!(entry.text),
                    json!(entry.sent_at),
                    json!(files),
                    json!(saved_at),
                ],
            )
            .as_i64()
            .unwrap_or(0)
            > 0
    }

    fn between(
        &self,
        connection_id: &str,
        platform_channel_id: &str,
        thread_key: &str,
        after_id: Option<&str>,
        before_id: &str,
    ) -> Vec<ContextEntry> {
        let seq_of = |message_id: Option<&str>| -> Option<i64> {
            let row = self.db.q(
                "hSeq",
                vec![
                    json!(connection_id),
                    json!(platform_channel_id),
                    json!(message_id?),
                    json!(thread_key),
                ],
            );
            row.get("seq").and_then(Value::as_i64)
        };
        let after = seq_of(after_id).unwrap_or(0);
        let before = seq_of(Some(before_id)).unwrap_or(9_007_199_254_740_991);
        let mut found: Vec<ContextEntry> = rows(self.db.q(
            "hBetween",
            vec![
                json!(connection_id),
                json!(platform_channel_id),
                json!(thread_key),
                json!(after),
                json!(before),
                json!(CONTEXT_MESSAGES),
            ],
        ))
        .iter()
        .map(entry_of)
        .collect();
        found.reverse();
        found
    }

    fn latest(
        &self,
        connection_id: &str,
        platform_channel_id: &str,
        limit: usize,
    ) -> Vec<ThreadedEntry> {
        let mut found: Vec<ThreadedEntry> = rows(self.db.q(
            "hLatest",
            vec![
                json!(connection_id),
                json!(platform_channel_id),
                json!(limit),
            ],
        ))
        .iter()
        .map(|row| ThreadedEntry {
            entry: entry_of(row),
            thread_key: text(row, "thread_key"),
        })
        .collect();
        found.reverse();
        found
    }

    fn recent(
        &self,
        connection_id: &str,
        platform_channel_id: &str,
        thread_key: Option<&str>,
        limit: usize,
        filter: &HistoryFilter,
    ) -> Vec<ContextEntry> {
        let mut found: Vec<ContextEntry> = Vec::new();
        let mut offset = 0usize;
        'pages: loop {
            let input = json!({
                "connectionId": connection_id, "platformChannelId": platform_channel_id, "threadKey": thread_key,
                "before": filter.before, "limit": RECENT_PAGE, "offset": offset,
            });
            let page = match self.db.call("historyRecent", &input) {
                Ok(page) => rows(page),
                Err(error) => {
                    tracing::warn!(%error, "Reading the recent messages failed.");
                    break;
                }
            };
            for row in &page {
                let message = entry_of(row);
                if found.len() >= limit
                    && found
                        .last()
                        .is_some_and(|last| last.sent_at != message.sent_at)
                {
                    break 'pages;
                }
                if matches_history_filter(&message, filter) {
                    found.push(message);
                }
            }
            if page.len() < RECENT_PAGE {
                break;
            }
            offset += RECENT_PAGE;
        }
        found.reverse();
        found
    }

    fn save_file_path(
        &self,
        connection_id: &str,
        platform_channel_id: &str,
        message_id: &str,
        file_id: &str,
        path: &str,
        size: u64,
    ) -> bool {
        let Some(files) = self.files(connection_id, platform_channel_id, message_id) else {
            return false;
        };
        if !files.iter().any(|f| f.id == file_id) {
            return false;
        }
        let updated: Vec<InboundFile> = files
            .into_iter()
            .map(|mut file| {
                if file.id == file_id {
                    file.path = Some(path.to_string());
                    file.size = size;
                }
                file
            })
            .collect();
        let json = serde_json::to_string(&updated).unwrap_or_else(|_| "[]".into());
        self.db
            .q(
                "hSetFiles",
                vec![
                    json!(json),
                    json!(connection_id),
                    json!(platform_channel_id),
                    json!(message_id),
                ],
            )
            .as_i64()
            .unwrap_or(0)
            > 0
    }

    fn saved_file(
        &self,
        connection_id: &str,
        platform_channel_id: &str,
        message_id: &str,
        file_id: &str,
    ) -> Option<String> {
        self.files(connection_id, platform_channel_id, message_id)?
            .into_iter()
            .find(|f| f.id == file_id)?
            .path
    }

    fn prune(&self, saved_before: &str) -> Vec<String> {
        file_paths(self.db.q("hPrune", vec![json!(saved_before)]))
    }

    fn forget_message(
        &self,
        connection_id: &str,
        platform_channel_id: &str,
        message_id: &str,
        author_id: &str,
    ) -> Vec<String> {
        file_paths(self.db.q(
            "hForgetMessage",
            vec![
                json!(connection_id),
                json!(platform_channel_id),
                json!(message_id),
                json!(author_id),
            ],
        ))
    }

    fn edit_message(
        &self,
        connection_id: &str,
        platform_channel_id: &str,
        message_id: &str,
        author_id: &str,
        text: &str,
    ) {
        self.db.q(
            "hEdit",
            vec![
                json!(text),
                json!(connection_id),
                json!(platform_channel_id),
                json!(message_id),
                json!(author_id),
            ],
        );
    }

    fn trim_files(&self, connection_id: &str, max_bytes: u64) -> Vec<String> {
        match self.db.call(
            "historyTrimFiles",
            &json!({"connectionId": connection_id, "maxBytes": max_bytes}),
        ) {
            Ok(Value::Array(paths)) => paths
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_string)
                .collect(),
            _ => Vec::new(),
        }
    }

    fn forget(&self, connection_id: &str) -> Vec<String> {
        file_paths(self.db.q("hForget", vec![json!(connection_id)]))
    }
}
