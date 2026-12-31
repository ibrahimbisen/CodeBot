//! Conversation pages, search, read cursors and message links (`ConversationReader` of
//! `src/backend/agent/conversation-reader.ts`, the `HostService` read methods and their `agent:*` handlers).
//!
//! Owner: AGENT-STORE (REV-THREADS' part while it is away). Each channel is added to [`METHODS`] when its handler is
//! registered here (the Tauri shell passes only these names to the core). The pins are AGENT-TASKS' part
//! (`pins.rs`).
//!
//! For the other parts: [`read_state`] (`reads.readState(memberId, snapshot)` of `readConversationFor`),
//! [`read_thread`] and [`mark_thread_read`] (`ConversationReader.readThread` / `markThreadRead` of the tasks),
//! [`list_reads`], [`adopt_conversation_reads`].
pub mod message_deletion;
pub mod read_store;

use crate::error::{AgentError, AgentResult};
use crate::host::{AgentHost, NotificationChat};
use crate::rewind;
use crate::request::{object, require_string, scoped_payload};
use codebot_bridge::server::Registry;
use codebot_db::store::CodeBotDb;
use codebot_runtime::js_text::{js_trim, utf16_len};
use serde_json::{Map, Value, json};
use std::sync::Arc;

const READ_CONVERSATION_PAGE: &str = "agent:read-conversation-page";
const SEARCH_CONVERSATION_MESSAGES: &str = "agent:search-conversation-messages";
const SEARCH_CONVERSATION_FILES: &str = "agent:search-conversation-files";
const OPEN_MESSAGE_LINK: &str = "agent:open-message-link";
const PASTE_MESSAGE_LINK: &str = "agent:paste-message-link";
const CANCEL_MESSAGE_LINK: &str = "agent:cancel-message-link";
const LIST_CONVERSATION_READS: &str = "agent:list-conversation-reads";
const MARK_CONVERSATION_READ: &str = "agent:mark-conversation-read";
const MARK_CONVERSATION_UNREAD: &str = "agent:mark-conversation-unread";
const DELETE_CONVERSATION_MESSAGE: &str = "agent:delete-conversation-message";
const READ_CHAT_REWIND: &str = "agent:read-chat-rewind";
const REWIND_CHAT: &str = "agent:rewind-chat";
const UNDO_CHAT_REWIND: &str = "agent:undo-chat-rewind";
const HOST_OWNER: message_deletion::Access<'static> = message_deletion::Access { member_id: None, delete_any: true };

pub const METHODS: &[&str] = &[
    READ_CONVERSATION_PAGE,
    SEARCH_CONVERSATION_MESSAGES,
    SEARCH_CONVERSATION_FILES,
    OPEN_MESSAGE_LINK,
    PASTE_MESSAGE_LINK,
    CANCEL_MESSAGE_LINK,
    LIST_CONVERSATION_READS,
    MARK_CONVERSATION_READ,
    MARK_CONVERSATION_UNREAD,
    DELETE_CONVERSATION_MESSAGE,
    READ_CHAT_REWIND,
    REWIND_CHAT,
    UNDO_CHAT_REWIND,
];

/// `LOCAL_SERVER_ID`.
const LOCAL_SERVER_ID: &str = "local";
const IDENTIFIER_LIMIT: usize = 128;
/// `INPUT_LIMITS.messageText`.
const MESSAGE_TEXT_LIMIT: usize = 100_000;
/// `INPUT_LIMITS.attachmentName`.
const ATTACHMENT_NAME_LIMIT: usize = 255;
/// `INPUT_LIMITS.browserUrl`.
const BROWSER_URL_LIMIT: usize = 8_192;
/// `INPUT_LIMITS.signInRelayAddress`.
const SIGN_IN_RELAY_ADDRESS_LIMIT: usize = 8_192;
const CURSOR_LIMIT: usize = 2048;

/// Runs `work` on the app database (the store's handle: `db:init` first).
fn with_db<T>(host: &AgentHost, work: impl FnOnce(&CodeBotDb) -> codebot_db::schema::Result<T>) -> AgentResult<T> {
    host.store()?.database().with(work)
}

// ---------- the reader (for the other parts) ----------

/// `reads.readState(memberId, snapshot)`: the read state of a conversation snapshot (`readConversationFor`).
pub fn read_state(host: &AgentHost, member_id: &str, snapshot: &Value) -> AgentResult<Value> {
    with_db(host, |db| read_store::read_state_of_snapshot(db, member_id, snapshot))
}

/// `ConversationReader.readThread(memberId, threadId, options)`.
pub fn read_thread(host: &AgentHost, member_id: &str, thread_id: &str, options: &Value) -> AgentResult<Map<String, Value>> {
    let state = with_db(host, |db| read_store::read_state_for_thread(db, member_id, Some(thread_id), options))?;
    Ok(state.as_object().cloned().unwrap_or_default())
}

/// `ConversationReader.markThreadRead(memberId, threadId, throughMessageId, options)`.
pub fn mark_thread_read(
    host: &AgentHost,
    member_id: &str,
    thread_id: &str,
    through_message_id: &str,
    options: &Value,
) -> AgentResult<Map<String, Value>> {
    let state = with_db(host, |db| {
        read_store::mark_read_for_thread(db, member_id, Some(thread_id), Some(through_message_id), options)
    })?;
    Ok(state.as_object().cloned().unwrap_or_default())
}

/// `ConversationReader.listReads(memberId, options)`: the state of each listed agent (`listAgents()`).
pub fn list_reads(host: &AgentHost, member_id: &str, options: &Value) -> AgentResult<Value> {
    let agents: Vec<(String, Option<String>)> = crate::lifecycle::list_agents(host)?
        .iter()
        .map(|agent| {
            let thread = agent.get("threadId").and_then(Value::as_str).map(str::to_string);
            (crate::store::agent::id(agent).to_string(), thread)
        })
        .collect();
    with_db(host, |db| read_store::list_states(db, member_id, &agents, options))
}

pub async fn own_chats(host: &Arc<AgentHost>) -> AgentResult<Value> {
    let reader = crate::identity::current_reader_id(host).await?;
    let ids = crate::identity::reader_ids(host).await?;
    let channels = host.run(move |host| async move { crate::channels::store::store(&host).list_for(&ids, true) }).await??;
    Ok(json!({
        "agents": crate::lifecycle::list_agents_value(host)?,
        "reads": list_reads(host, &reader, &json!({}))?,
        "channels": channels,
        "snapshot": crate::status::runtime_snapshot(host)?,
    }))
}

/// `AgentService.adoptConversationReads(sourceMemberId, targetMemberId)`.
pub fn adopt_conversation_reads(host: &AgentHost, source_member_id: &str, target_member_id: &str) -> AgentResult<()> {
    with_db(host, |db| read_store::adopt_member_state(db, source_member_id, target_member_id))
}

/// `mailboxSync.reconcilePersistedMailboxMessages(agent)` (AGENT-MAILBOX).
fn reconcile_persisted_mailbox_messages(host: &Arc<AgentHost>, agent_id: &str, thread_id: Option<&str>) {
    crate::mailbox::sync::reconcile_persisted_mailbox_messages(host, agent_id, thread_id);
}

/// `mailboxSync.refreshQueuePositions(messages)` (AGENT-MAILBOX).
fn refresh_queue_positions(host: &Arc<AgentHost>, messages: &mut [Value]) {
    crate::mailbox::sync::refresh_queue_positions(host, messages);
}

/// The agent's main thread (`agent.threadId`).
fn thread_of(agent: &crate::store::Agent) -> Option<String> {
    agent.get("threadId").and_then(Value::as_str).map(str::to_string)
}

/// `ConversationReader.readPageFor(agentId, memberId, anchor, limit, options)`: the mailbox messages are reconciled
/// first, then the page is read, its queued deliveries get their positions, and the member's read state is added.
pub fn read_page_for(
    host: &Arc<AgentHost>,
    agent_id: &str,
    member_id: &str,
    anchor: &Value,
    limit: i64,
    options: &Value,
) -> AgentResult<Value> {
    let agent = host.store()?.existing(agent_id)?;
    let thread_id = thread_of(&agent);
    host.deltas().save_agent(host, agent_id);
    reconcile_persisted_mailbox_messages(host, agent_id, thread_id.as_deref());
    let mut page = with_db(host, |db| {
        codebot_db::conversation_queries::read_conversation_page(
            db.connection(),
            agent_id,
            thread_id.as_deref(),
            anchor,
            limit,
            options,
        )
    })?;
    if let Some(messages) = page.get_mut("messages").and_then(Value::as_array_mut) {
        refresh_queue_positions(host, messages);
    }
    let read_state =
        with_db(host, |db| read_store::read_state_for_thread(db, member_id, thread_id.as_deref(), options))?;
    // `{ ...page, readState }`.
    if let Value::Object(fields) = &mut page {
        fields.insert("readState".into(), read_state);
    }
    Ok(page)
}

/// The `conversation-invalidated` event of a member's read change (`#emit(event, memberId)`).
fn emit_invalidated(host: &Arc<AgentHost>, agent_id: &str, thread_id: Option<&str>, member_id: &str) -> AgentResult<()> {
    let revision = with_db(host, |db| {
        codebot_db::conversation_queries::read_conversation_revision(db.connection(), agent_id, thread_id)
    })?;
    host.emit_event(json!({ "type": "conversation-invalidated", "agentId": agent_id, "revision": revision }), Some(member_id));
    Ok(())
}

/// `ConversationReader.markRead(agentId, memberId, throughMessageId, options)`: the event only when the cursor moved.
pub fn mark_read(
    host: &Arc<AgentHost>,
    agent_id: &str,
    member_id: &str,
    through_message_id: Option<&str>,
    options: &Value,
) -> AgentResult<Value> {
    let agent = host.store()?.existing(agent_id)?;
    let thread_id = thread_of(&agent);
    let (previous, state) = with_db(host, |db| {
        let previous = read_store::read_state_for_thread(db, member_id, thread_id.as_deref(), options)?;
        let state = read_store::mark_read_for_thread(db, member_id, thread_id.as_deref(), through_message_id, options)?;
        Ok((previous["throughMessageId"].clone(), state))
    })?;
    if state["throughMessageId"] != previous {
        emit_invalidated(host, agent_id, thread_id.as_deref(), member_id)?;
    }
    Ok(state)
}

/// `ConversationReader.markUnread(agentId, memberId, fromMessageId, options)`: always the event.
pub fn mark_unread(
    host: &Arc<AgentHost>,
    agent_id: &str,
    member_id: &str,
    from_message_id: Option<&str>,
    options: &Value,
) -> AgentResult<Value> {
    let agent = host.store()?.existing(agent_id)?;
    let thread_id = thread_of(&agent);
    let state = with_db(host, |db| {
        read_store::mark_unread_for_thread(db, member_id, thread_id.as_deref(), from_message_id, options)
    })?;
    emit_invalidated(host, agent_id, thread_id.as_deref(), member_id)?;
    Ok(state)
}

// ---------- the payloads (`src/main/ipc/agent-inputs.ts`) ----------

fn invalid(message: &str) -> AgentError {
    AgentError::invalid(message)
}

/// `parsePageLimit(value)`: 50 when absent, else an integer from 1 to 100.
fn parse_page_limit(value: Option<&Value>) -> AgentResult<i64> {
    let Some(value) = value else { return Ok(50) };
    value
        .as_f64()
        .filter(|limit| limit.fract() == 0.0 && (1.0..=100.0).contains(limit))
        .map(|limit| limit as i64)
        .ok_or_else(|| invalid("The conversation page limit must be between 1 and 100."))
}

/// `parsePageAnchor(value)`: `latest` when absent, `before` with a cursor, or `around` a message.
fn parse_page_anchor(value: Option<&Value>) -> AgentResult<Value> {
    let Some(value) = value else { return Ok(json!({ "type": "latest" })) };
    let refused = || invalid("Invalid conversation page anchor.");
    let fields = object(value).ok_or_else(refused)?;
    match fields.get("type").and_then(Value::as_str).ok_or_else(refused)? {
        "latest" => Ok(json!({ "type": "latest" })),
        "before" => Ok(json!({ "type": "before", "cursor": require_string(fields.get("cursor"), "cursor", CURSOR_LIMIT)? })),
        "around" => Ok(json!({
            "type": "around",
            "messageId": require_string(fields.get("messageId"), "messageId", IDENTIFIER_LIMIT)?,
        })),
        _ => Err(refused()),
    }
}

/// `ReadConversationPageInput`.
pub struct ReadConversationPage {
    pub agent_id: String,
    pub anchor: Value,
    pub limit: i64,
}

/// `parseReadConversationPage`.
pub fn parse_read_conversation_page(value: &Value) -> AgentResult<ReadConversationPage> {
    let fields = object(value).ok_or_else(|| invalid("Invalid conversation page request."))?;
    let agent_id = require_string(fields.get("agentId"), "agentId", IDENTIFIER_LIMIT)?;
    let anchor = parse_page_anchor(fields.get("anchor"))?;
    let limit = parse_page_limit(fields.get("limit"))?;
    Ok(ReadConversationPage { agent_id, anchor, limit })
}

/// `SearchConversationMessagesInput`.
pub struct SearchConversationMessages {
    pub query: String,
    pub agent_id: Option<String>,
    pub agent_ids: Option<Vec<String>>,
    pub cursor: Option<String>,
    pub limit: i64,
    pub include_side_threads: bool,
}

/// `value === undefined ? undefined : requireString(value, field, max)`.
fn optional_string(value: Option<&Value>, field: &str, max_length: usize) -> AgentResult<Option<String>> {
    value.map(|value| require_string(Some(value), field, max_length)).transpose()
}

pub(crate) fn optional_agent_ids(value: Option<&Value>) -> AgentResult<Option<Vec<String>>> {
    let Some(value) = value.filter(|value| !value.is_null()) else { return Ok(None) };
    let ids = value.as_array().and_then(|ids| ids.iter().map(|id| id.as_str().map(str::to_string)).collect());
    ids.map(Some).ok_or_else(|| invalid("agentIds is invalid."))
}

/// `parseSearchConversationMessages`.
pub fn parse_search_conversation_messages(value: &Value) -> AgentResult<SearchConversationMessages> {
    let fields = object(value).ok_or_else(|| invalid("Invalid conversation search request."))?;
    let query = require_string(fields.get("query"), "query", MESSAGE_TEXT_LIMIT)?;
    if js_trim(&query).is_empty() {
        return Err(AgentError::invalid(crate::texts::text("error.agent.searchQueryRequired")));
    }
    // `value.limit ?? 100`: a `null` limit is 100 too.
    let limit = match fields.get("limit") {
        None | Some(Value::Null) => 100,
        Some(limit) => parse_page_limit(Some(limit))?,
    };
    Ok(SearchConversationMessages {
        query,
        agent_id: optional_string(fields.get("agentId"), "agentId", IDENTIFIER_LIMIT)?,
        agent_ids: optional_agent_ids(fields.get("agentIds"))?,
        cursor: optional_string(fields.get("cursor"), "cursor", CURSOR_LIMIT)?,
        limit,
        include_side_threads: fields.get("includeSideThreads") == Some(&Value::Bool(true)),
    })
}

/// `SearchConversationFilesInput`.
pub struct SearchConversationFiles {
    pub query: String,
    pub agent_ids: Option<Vec<String>>,
    pub cursor: Option<String>,
    pub limit: i64,
}

/// `parseSearchConversationFiles`: the query may be empty.
pub fn parse_search_conversation_files(value: &Value) -> AgentResult<SearchConversationFiles> {
    let Some((fields, query)) = object(value).and_then(|fields| Some((fields, fields.get("query")?.as_str()?))) else {
        return Err(invalid("Invalid conversation file search request."));
    };
    if utf16_len(query) > ATTACHMENT_NAME_LIMIT {
        return Err(invalid("query is too long."));
    }
    Ok(SearchConversationFiles {
        query: query.to_string(),
        agent_ids: optional_agent_ids(fields.get("agentIds"))?,
        cursor: optional_string(fields.get("cursor"), "cursor", CURSOR_LIMIT)?,
        limit: parse_page_limit(fields.get("limit"))?,
    })
}

/// `parseOpenMessageLink`: `{ agentId, url }`.
pub fn parse_open_message_link(value: &Value) -> AgentResult<(String, String)> {
    let fields = object(value).ok_or_else(|| invalid("Invalid message link request."))?;
    Ok((
        require_string(fields.get("agentId"), "agentId", IDENTIFIER_LIMIT)?,
        require_string(fields.get("url"), "URL", BROWSER_URL_LIMIT)?,
    ))
}

/// `parsePasteMessageLink`: `{ url, address }`.
pub fn parse_paste_message_link(value: &Value) -> AgentResult<(String, String)> {
    let fields = object(value).ok_or_else(|| invalid("Invalid message link request."))?;
    Ok((
        require_string(fields.get("url"), "URL", BROWSER_URL_LIMIT)?,
        require_string(fields.get("address"), "Address", SIGN_IN_RELAY_ADDRESS_LIMIT)?,
    ))
}

/// `parseCancelMessageLink`: `{ url }`.
pub fn parse_cancel_message_link(value: &Value) -> AgentResult<String> {
    let fields = object(value).ok_or_else(|| invalid("Invalid message link request."))?;
    require_string(fields.get("url"), "URL", BROWSER_URL_LIMIT)
}

/// `parseMarkConversationRead`: `throughMessageId` is `null` or an identifier.
pub fn parse_mark_conversation_read(value: &Value) -> AgentResult<(String, Option<String>)> {
    let fields = object(value).ok_or_else(|| invalid("Invalid conversation read request."))?;
    let through = match fields.get("throughMessageId") {
        Some(Value::Null) => None,
        Some(Value::String(_)) => Some(()),
        _ => return Err(invalid("Invalid conversation read boundary.")),
    };
    let agent_id = require_string(fields.get("agentId"), "agentId", IDENTIFIER_LIMIT)?;
    let through = match through {
        Some(()) => Some(require_string(fields.get("throughMessageId"), "throughMessageId", IDENTIFIER_LIMIT)?),
        None => None,
    };
    Ok((agent_id, through))
}

/// `parseMarkConversationUnread`: `{ agentId, fromMessageId }`.
pub fn parse_mark_conversation_unread(value: &Value) -> AgentResult<(String, String)> {
    let fields = object(value).ok_or_else(|| invalid("Invalid conversation unread request."))?;
    Ok((
        require_string(fields.get("agentId"), "agentId", IDENTIFIER_LIMIT)?,
        require_string(fields.get("fromMessageId"), "fromMessageId", IDENTIFIER_LIMIT)?,
    ))
}

// ---------- message links (`src/main/message-link-relay.ts`, `@codebot/contracts/message-link-source`) ----------

/// `CODEBOT_SOURCE_QUERY`.
const CODEBOT_SOURCE_QUERY: &str = "utm_source=codebot";
/// `PRIVATE_HOST_SUFFIXES`.
const PRIVATE_HOST_SUFFIXES: [&str; 11] =
    [".local", ".localhost", ".internal", ".lan", ".home.arpa", ".home", ".corp", ".intranet", ".test", ".invalid", ".example"];

/// `SECRET_QUERY_PARAMETER`.
fn secret_query_parameter(name: &str) -> bool {
    static SECRET: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
        regex::Regex::new(
            r"(?i)signature|sign|token|hmac|hash|^auth|^session|^sig$|^s$|^h$|^md5$|^expires$|^state$|^code$|^ticket$|^otp$|^key$|^sid$|^x-(amz|goog)-",
        )
        .expect("the secret query parameter pattern")
    });
    SECRET.is_match(name)
}

/// `publicHostname(hostname)`: a dotted name that is not an IP address or a private suffix.
fn public_hostname(hostname: &str) -> bool {
    static IPV4: std::sync::LazyLock<regex::Regex> =
        std::sync::LazyLock::new(|| regex::Regex::new(r"^\d+(\.\d+){3}$").expect("the address pattern"));
    let lower = hostname.to_lowercase();
    let name = lower.strip_suffix('.').unwrap_or(&lower);
    name.contains('.')
        && !name.starts_with('[')
        && !IPV4.is_match(name)
        && !PRIVATE_HOST_SUFFIXES.iter().any(|suffix| name.ends_with(suffix))
}

/// `withCodeBotSource(address)`: a public `http:` or `https:` page gets `utm_source=codebot`, unless it has a source
/// or a query parameter that looks secret.
pub fn with_codebot_source(address: &str) -> String {
    let Ok(mut url) = url::Url::parse(address) else { return address.to_string() };
    if url.scheme() != "http" && url.scheme() != "https" {
        return address.to_string();
    }
    let hostname = url.host_str().unwrap_or_default().to_string();
    let tagged = url.query_pairs().any(|(name, _)| name.to_lowercase() == "utm_source" || secret_query_parameter(&name));
    if !public_hostname(&hostname) || tagged {
        return address.to_string();
    }
    // `url.search ? `${url.search}&...` : `?...``: an empty query (`?`) counts as none.
    let query = match url.query().filter(|query| !query.is_empty()) {
        Some(query) => format!("{query}&{CODEBOT_SOURCE_QUERY}"),
        None => CODEBOT_SOURCE_QUERY.to_string(),
    };
    url.set_query(Some(&query));
    url.to_string()
}

/// `openMessageLink(url, openExternal)` of the local server: an `http:` or `https:` page opens (with the CodeBot
/// source) through the app's link opener; another address is refused.
pub async fn open_message_link(host: &AgentHost, address: &str) -> AgentResult<Value> {
    let parsed = url::Url::parse(address)
        .map_err(|_| AgentError::new("Invalid URL").with_reference("errno/ERR_INVALID_URL"))?;
    if parsed.scheme() != "http" && parsed.scheme() != "https" {
        return Err(AgentError::text("error.app.externalLinkProtocol"));
    }
    let target = with_codebot_source(parsed.as_str());
    host.services().shell().open_link(&target).await.map_err(|error| {
        let failure = AgentError::new(error.message);
        match error.reference {
            Some(reference) => failure.with_reference(&reference),
            None => failure,
        }
    })?;
    Ok(Value::Null)
}

// ---------- the channels ----------

/// The work of a channel on the agent thread.
type ChannelWork<T> = fn(Arc<AgentHost>, T) -> std::pin::Pin<Box<dyn std::future::Future<Output = AgentResult<Value>>>>;

/// Registers one channel: the renderer connection is kept, the payload decoded, and the work runs on the agent thread.
fn channel<T: Send + 'static>(
    registry: &mut Registry,
    host: &Arc<AgentHost>,
    method: &'static str,
    decode: fn(&Value) -> AgentResult<T>,
    work: ChannelWork<T>,
) {
    let host = Arc::clone(host);
    registry.register(method, move |call| {
        let host = Arc::clone(&host);
        async move {
            host.remember(&call);
            let payload = scoped_payload(&call.params)?;
            let input = decode(&payload)?;
            Ok(host.run(move |host| work(host, input)).await??)
        }
    });
}

pub fn register(registry: &mut Registry, host: &Arc<AgentHost>) {
    channel(registry, host, READ_CONVERSATION_PAGE, parse_read_conversation_page, |host, input| {
        Box::pin(async move {
            let reader = crate::identity::current_reader_id(&host).await?;
            read_page_for(&host, &input.agent_id, &reader, &input.anchor, input.limit, &json!({}))
        })
    });
    channel(registry, host, SEARCH_CONVERSATION_MESSAGES, parse_search_conversation_messages, |host, input| {
        Box::pin(async move {
            with_db(&host, |db| {
                codebot_db::conversation_queries::search_messages_of_agents(
                    db.connection(),
                    &input.query,
                    input.agent_id.as_deref(),
                    input.agent_ids.as_deref(),
                    input.cursor.as_deref(),
                    input.limit,
                    input.include_side_threads,
                )
            })
        })
    });
    channel(registry, host, SEARCH_CONVERSATION_FILES, parse_search_conversation_files, |host, input| {
        Box::pin(async move {
            with_db(&host, |db| {
                codebot_db::conversation_queries::search_files_of_agents(
                    db.connection(),
                    &input.query,
                    input.agent_ids.as_deref(),
                    input.cursor.as_deref(),
                    input.limit,
                )
            })
        })
    });
    channel(registry, host, OPEN_MESSAGE_LINK, parse_open_message_link, |host, (_agent_id, url)| {
        Box::pin(async move { open_message_link(&host, &url).await })
    });
    // The local server relays no sign-in page: `Promise.reject(new Error(sourceText("error.mcp.relayEnded")))`.
    channel(registry, host, PASTE_MESSAGE_LINK, parse_paste_message_link, |_, _| {
        Box::pin(async move { Err(AgentError::text("error.mcp.relayEnded")) })
    });
    channel(registry, host, CANCEL_MESSAGE_LINK, parse_cancel_message_link, |_, _| Box::pin(async move { Ok(Value::Null) }));
    // `scopedQueryHandler`: the payload is not read.
    channel(registry, host, LIST_CONVERSATION_READS, |_| Ok(()), |host, ()| {
        Box::pin(async move {
            let reader = crate::identity::current_reader_id(&host).await?;
            list_reads(&host, &reader, &json!({}))
        })
    });
    channel(registry, host, MARK_CONVERSATION_READ, parse_mark_conversation_read, |host, (agent_id, through)| {
        Box::pin(async move {
            host.close_chat_notifications(LOCAL_SERVER_ID, &NotificationChat::Agent(agent_id.clone()));
            let reader = crate::identity::current_reader_id(&host).await?;
            mark_read(&host, &agent_id, &reader, through.as_deref(), &json!({}))
        })
    });
    channel(registry, host, MARK_CONVERSATION_UNREAD, parse_mark_conversation_unread, |host, (agent_id, from)| {
        Box::pin(async move {
            let reader = crate::identity::current_reader_id(&host).await?;
            mark_unread(&host, &agent_id, &reader, Some(&from), &json!({}))
        })
    });
    // `runMessageDelete(service.deleteConversationMessage(input, { memberId: null, deleteAny: true }))`.
    channel(registry, host, READ_CHAT_REWIND, rewind::parse_read, |host, input| {
        Box::pin(async move { rewind::read(&host, &input, HOST_OWNER).await })
    });
    channel(registry, host, REWIND_CHAT, rewind::parse_rewind, |host, input| {
        Box::pin(async move { rewind::rewind(&host, &input, HOST_OWNER).await })
    });
    channel(registry, host, UNDO_CHAT_REWIND, rewind::parse_undo, |host, input| {
        Box::pin(async move { rewind::undo(&host, &input, HOST_OWNER).await.map(|()| Value::Null) })
    });
    channel(registry, host, DELETE_CONVERSATION_MESSAGE, message_deletion::parse, |host, input| {
        Box::pin(async move {
            let access = message_deletion::Access { member_id: None, delete_any: true };
            message_deletion::delete_conversation_message(&host, &input, access)
                .await
                .map_err(message_deletion::Failure::into_error)?;
            Ok(Value::Null)
        })
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn message<T>(result: AgentResult<T>) -> String {
        match result {
            Ok(_) => panic!("expected an error"),
            Err(error) => error.message,
        }
    }

    #[test]
    fn page_requests() {
        let page = parse_read_conversation_page(&json!({ "agentId": "a" })).unwrap();
        assert_eq!((page.anchor, page.limit), (json!({ "type": "latest" }), 50));
        let page = parse_read_conversation_page(&json!({ "agentId": "a", "anchor": { "type": "around", "messageId": "m" }, "limit": 100 })).unwrap();
        assert_eq!((page.anchor, page.limit), (json!({ "type": "around", "messageId": "m" }), 100));
        assert_eq!(message(parse_read_conversation_page(&json!({ "agentId": "a", "limit": 0 }))), "The conversation page limit must be between 1 and 100.");
        assert_eq!(message(parse_read_conversation_page(&json!({ "agentId": "a", "limit": null }))), "The conversation page limit must be between 1 and 100.");
        assert_eq!(message(parse_read_conversation_page(&json!({ "agentId": "a", "anchor": { "type": "next" } }))), "Invalid conversation page anchor.");
        assert_eq!(message(parse_read_conversation_page(&json!([]))), "Invalid conversation page request.");
    }

    #[test]
    fn search_requests() {
        let search = parse_search_conversation_messages(&json!({ "query": "hi", "limit": null, "includeSideThreads": 1 })).unwrap();
        assert_eq!((search.limit, search.include_side_threads), (100, false));
        assert_eq!(message(parse_search_conversation_messages(&json!({ "query": "  " }))), "query is required.");
        let files = parse_search_conversation_files(&json!({ "query": "" })).unwrap();
        assert_eq!((files.query.as_str(), files.limit), ("", 50));
        assert_eq!(message(parse_search_conversation_files(&json!({ "query": "x".repeat(256) }))), "query is too long.");
        assert_eq!(message(parse_search_conversation_files(&json!({}))), "Invalid conversation file search request.");
    }

    #[test]
    fn codebot_source() {
        assert_eq!(with_codebot_source("https://example.com/a"), "https://example.com/a?utm_source=codebot");
        assert_eq!(with_codebot_source("https://site.example/a"), "https://site.example/a");
        assert_eq!(with_codebot_source("https://docs.rs/a"), "https://docs.rs/a?utm_source=codebot");
        assert_eq!(with_codebot_source("https://docs.rs/a?x=1#f"), "https://docs.rs/a?x=1&utm_source=codebot#f");
        assert_eq!(with_codebot_source("https://docs.rs/a?"), "https://docs.rs/a?utm_source=codebot");
        assert_eq!(with_codebot_source("https://docs.rs/a?UTM_SOURCE=x"), "https://docs.rs/a?UTM_SOURCE=x");
        assert_eq!(with_codebot_source("https://docs.rs/a?X-Amz-Date=1"), "https://docs.rs/a?X-Amz-Date=1");
        assert_eq!(with_codebot_source("https://docs.rs/a?access_token=1"), "https://docs.rs/a?access_token=1");
        assert_eq!(with_codebot_source("http://10.0.0.1/a"), "http://10.0.0.1/a");
        assert_eq!(with_codebot_source("http://printer.local/a"), "http://printer.local/a");
        assert_eq!(with_codebot_source("http://localhost/a"), "http://localhost/a");
        assert_eq!(with_codebot_source("mailto:a@b.c"), "mailto:a@b.c");
        assert_eq!(with_codebot_source("not a url"), "not a url");
    }

    #[test]
    fn read_requests() {
        assert_eq!(parse_mark_conversation_read(&json!({ "agentId": "a", "throughMessageId": null })).unwrap(), ("a".into(), None));
        assert_eq!(message(parse_mark_conversation_read(&json!({ "agentId": "a" }))), "Invalid conversation read boundary.");
        assert_eq!(message(parse_mark_conversation_read(&json!({ "agentId": "a", "throughMessageId": " " }))), "throughMessageId is required.");
        assert_eq!(message(parse_mark_conversation_unread(&json!({ "agentId": "a" }))), "fromMessageId is required.");
        assert_eq!(message(parse_paste_message_link(&json!({ "url": "u" }))), "Address is required.");
    }
}
