//! `BootRecovery.backfillProviderHistory()` and `BootRecovery.compactThreadEvents()` of
//! `src/backend/agent/boot-recovery.ts`, which `AgentService.onProvidersReady` forks after the boot reconcile.
//! [`start_event_compaction`] starts the second one, after it compacted the history that was imported before. Nothing starts [`backfill_provider_history`]: it reads the whole
//! history of every session from its provider again.
//!
//! They run on the agent thread outside the boot engine. TypeScript forks them and the drains go on while they wait
//! for a provider's history; a `runtime:boot.*` request would hold the agent engine (and with it every drain) for the
//! whole read. The database work runs on the agent thread in bounded batches with a pause between them, as the
//! TypeScript fibers run on the Electron main thread.
//!
//! Owner: AGENT-ENGINES.
use super::InlinePorts;
use super::history_import::{Import, ImportInput, ImportPorts};
use crate::error::{AgentError, AgentResult};
use crate::host::{AgentHost, ReportedError};
use crate::providers::{RuntimeClient, UNREADABLE_HISTORY};
use crate::providers::client::ClientFailure;
use codebot_db::provider_history;
use codebot_db::schema::now_iso;
use codebot_db::thread_misc::ProviderSessions;
use codebot_db::thread_replay;
use codebot_runtime::conversation_runtime::Target;
use codebot_runtime::host_ports::HostCall;
use codebot_runtime::provider_errors::{is_codex_missing_rollout, is_codex_rollout_pending};
use codebot_runtime::snapshot_cache::content_signature;
use serde_json::{Value, json};
use std::collections::{BTreeMap, HashSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError, Weak};
use std::time::Duration;

const COMPACTION_PAUSE: Duration = Duration::from_millis(20);
/// The pause between two batches of thread events, and the wait before the first one. TypeScript paused 5 ms and
/// started at once; a database that was not compacted for months has many batches, and chats go on between them.
const EVENT_COMPACTION_PAUSE: Duration = Duration::from_millis(50);
const EVENT_COMPACTION_DELAY: Duration = Duration::from_secs(60);
/// `THREAD_EVENT_COMPACTION_INTERVAL`.
const THREAD_EVENT_COMPACTION_INTERVAL: Duration = Duration::from_secs(6 * 60 * 60);

/// The backfill's part of the `BootRecovery` state (one per host).
#[derive(Default)]
pub struct HistoryState {
    /// `#historyCompacted`: the imported provider history was compacted once (reset when that failed).
    history_compacted: AtomicBool,
    /// `#threadEventsCompacted`: the six-hourly thread event compaction runs.
    thread_events_compacted: AtomicBool,
    /// The backfill's part of `#unreadableHistory` (`provider:externalSessionId`); the boot reconcile keeps its own
    /// (`BootRecovery::history_unreadable` of the runtime), which the backfill reads too.
    unreadable: Mutex<HashSet<String>>,
}

impl HistoryState {
    fn unreadable(&self) -> std::sync::MutexGuard<'_, HashSet<String>> {
        self.unreadable.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The old thread events of this host are compacted while it lives.
    pub fn compacts_thread_events(&self) -> bool {
        self.thread_events_compacted.load(Ordering::SeqCst)
    }
}

/// `backfillProviderHistory()`: imports the provider history of every session of every thread (`importProviderHistory`
/// with the history reader of the provider's client), refreshes the conversation of each, then compacts the imported
/// history once. A failed thread list or session read ends it (as the TypeScript defect does, without the
/// compaction); a failed import of one session is handled there and the next session goes on.
pub async fn backfill_provider_history(host: &Arc<AgentHost>) -> AgentResult<()> {
    for agent in backfill_threads(host).map_err(AgentError::new)? {
        let Some(thread_id) = text(&agent, "threadId").filter(|thread| !thread.is_empty()).map(str::to_string) else {
            continue;
        };
        let provider = text(&agent, "provider").unwrap_or_default().to_string();
        let (active, sessions) = database(host, |db| {
            let sessions = ProviderSessions::new(db);
            Ok((sessions.active(&thread_id, &provider)?, sessions.list(&thread_id)?))
        })
        .map_err(AgentError::new)?;
        let active_external = active.as_ref().and_then(|session| text(session, "externalSessionId")).map(str::to_string);
        for session in sessions {
            let session_id = text(&session, "id").unwrap_or_default().to_string();
            let retired = text(&session, "state") == Some("inactive");
            if retired {
                let imported = database(host, |db| provider_history::read_import_value(db.connection(), &session_id))
                    .map_err(AgentError::new)?;
                if !retired_session_needs_history_read(&imported, text(&session, "updatedAt").unwrap_or_default()) {
                    continue;
                }
            }
            let external = text(&session, "externalSessionId").unwrap_or_default().to_string();
            let session_provider = text(&session, "provider").unwrap_or_default().to_string();
            let is_active = active_external.as_deref() == Some(external.as_str());
            let client = if is_active {
                host.providers().history_client_for_agent(&agent)
            } else {
                host.providers().client_for(&session_provider)
            };
            let Some(client) = client else { continue };
            let history_key = format!("{session_provider}:{external}");
            if history_unreadable(host, &history_key) {
                continue;
            }
            let session = BackfillSession {
                agent: &agent,
                thread_id: &thread_id,
                session_id,
                provider: session_provider,
                external,
                retired,
                is_active,
            };
            if let Err(failure) = import_session(host, &session, &client).await {
                backfill_failed(host, &session, &history_key, &failure);
            }
        }
    }
    compact_imported_provider_history(host).await;
    Ok(())
}

/// `retiredSessionNeedsHistoryRead(imported, retiredAt)`: a retired session is read again until its history was
/// imported completely after it was retired.
fn retired_session_needs_history_read(imported: &Value, retired_at: &str) -> bool {
    text(imported, "state") != Some("complete") || text(imported, "updatedAt").unwrap_or_default() < retired_at
}

/// `threads()`: the agents, then the execution and the task threads that have an own thread id (registered with the
/// conversation as such), each as its agent with that `threadId`. The boot scope's answers (`store.list`, the hooks).
fn backfill_threads(host: &Arc<AgentHost>) -> Result<Vec<Value>, String> {
    let call = |name: &str, args: Vec<Value>| host.ports().handle(&HostCall::new("boot", None, name, args));
    let agents = call("store.list", Vec::new())?.as_array().cloned().unwrap_or_default();
    let mut threads = agents.clone();
    for (hook, kind) in [("hooks.executionThreads", "execution"), ("hooks.taskThreads", "task")] {
        for context in call(hook, Vec::new())?.as_array().cloned().unwrap_or_default() {
            let Some(agent) = agents.iter().find(|agent| text(agent, "id") == text(&context, "id")) else { continue };
            if text(agent, "threadId") == text(&context, "threadId") {
                continue;
            }
            let (id, thread) = (json!(text(agent, "id")), context.get("threadId").cloned().unwrap_or(Value::Null));
            match (kind, text(&context, "channelId").filter(|channel| !channel.is_empty())) {
                ("execution", Some(channel)) => call("conversation.registerChannelThread", vec![id, thread.clone(), json!(channel)])?,
                ("execution", None) => call("conversation.registerExecutionThread", vec![id, thread.clone()])?,
                _ => call("conversation.registerTaskThread", vec![id, thread.clone()])?,
            };
            let mut moved = agent.clone();
            if let Some(record) = moved.as_object_mut() {
                record.insert("threadId".into(), thread);
            }
            threads.push(moved);
        }
    }
    Ok(threads)
}

/// `#unreadableHistory.has(historyKey)`: in the backfill's set or in the boot reconcile's.
fn history_unreadable(host: &Arc<AgentHost>, history_key: &str) -> bool {
    if host.engine_routes().history().unreadable().contains(history_key) {
        return true;
    }
    let Ok(engines) = host.engines() else { return false };
    engines.boot_read(&mut InlinePorts { host, scope: "boot" }, |boot, _| boot.history_unreadable(history_key))
}

/// One provider session of a thread to import.
struct BackfillSession<'a> {
    agent: &'a Value,
    thread_id: &'a str,
    session_id: String,
    provider: String,
    external: String,
    retired: bool,
    /// The active session of the agent's provider on this thread (its history client and `threadParams`).
    is_active: bool,
}

/// Why the import of one session failed.
enum BackfillFailure {
    /// The history read failed.
    Read(ClientFailure),
    /// Another step failed (`threadParams`, the database, a delivery lookup, the conversation refresh).
    Step(String),
}

impl BackfillFailure {
    /// The read failed as an `AppServerError` (`{kind, code, message}` of the provider errors).
    fn app_server_error(&self) -> Option<Value> {
        match self {
            Self::Read(ClientFailure::Rpc { code, message, .. }) => {
                Some(json!({ "kind": "AppServerError", "code": code, "message": message }))
            }
            // A missing rollout comes as an unreadable history with its message (`thread not loaded:` is -32600).
            Self::Read(ClientFailure::Other(text)) => text
                .strip_prefix(UNREADABLE_HISTORY)
                .map(|message| json!({ "kind": "AppServerError", "code": -32600, "message": message.trim_start() })),
            _ => None,
        }
    }

    /// `missingHistory(cause)`: a missing Codex rollout (a missing Pi session has no Rust client yet).
    fn missing_history(&self) -> bool {
        self.app_server_error().is_some_and(|error| is_codex_missing_rollout(&error))
    }

    /// `unreadableHistory(failure)`: a line too long for the reader, or a missing history.
    fn unreadable(&self) -> bool {
        matches!(self, Self::Read(ClientFailure::Other(text)) if text.starts_with(UNREADABLE_HISTORY)) || self.missing_history()
    }

    fn rollout_pending(&self) -> bool {
        self.app_server_error().is_some_and(|error| is_codex_rollout_pending(&error))
    }

    fn timed_out(&self) -> bool {
        matches!(self, Self::Read(failure) if failure.is_timeout())
    }

    fn reported(&self) -> ReportedError {
        match self {
            Self::Read(failure) => ReportedError::error(failure.message(), None),
            Self::Step(message) => ReportedError::error(message.clone(), None),
        }
    }
}

/// The body of one session: `threadParams` for the active session, the import with the client's history reader, and
/// the refresh of the thread's conversation.
async fn import_session(host: &Arc<AgentHost>, session: &BackfillSession<'_>, client: &crate::ports::SharedClient) -> Result<(), BackfillFailure> {
    let params = if session.is_active {
        super::thread_calls::thread_params(host, session.agent, client, &session.external)
            .await
            .map_err(|error| BackfillFailure::Step(error.message))?
    } else {
        json!({ "threadId": session.external })
    };
    let Some(reader) = host.providers().runtime_client(client).filter(|reader| reader.members().read_history) else {
        return Ok(());
    };
    let cwd = match params.get("cwd").and_then(Value::as_str) {
        Some(cwd) => Some(cwd.to_string()),
        None => super::workspace::agent_working_directory(host, session.agent).as_str().map(str::to_string),
    };
    let call = |name: &str, args: Vec<Value>| host.ports().handle(&HostCall::new("boot", None, name, args));
    let thread = json!(session.thread_id);
    let quiet_teammate_thread = !is_true(&call("conversation.isExecutionThread", vec![thread.clone()]).map_err(BackfillFailure::Step)?)
        || is_true(&call("hooks.isRoutineThread", vec![thread]).map_err(BackfillFailure::Step)?);
    let input = ImportInput {
        session_id: session.session_id.clone(),
        provider: session.provider.clone(),
        external_session_id: session.external.clone(),
        agent_id: text(session.agent, "id").unwrap_or_default().to_string(),
        public_thread_id: session.thread_id.to_string(),
        cwd,
        retired: session.retired,
        quiet_teammate_thread,
        now_ms: chrono_now_ms(),
    };
    import_provider_history(host, reader.as_ref(), input).await?;
    refresh_backfilled_conversation(host, text(session.agent, "id").unwrap_or_default(), session.thread_id)
        .map_err(BackfillFailure::Step)
}

/// `importProviderHistory(...)` over the host: the database, the mailbox and the hooks are its ports, the fragments
/// come from `reader.readHistory(request)`. Between two fragments the agent thread runs other work.
async fn import_provider_history(host: &Arc<AgentHost>, reader: &dyn RuntimeClient, input: ImportInput) -> Result<Value, BackfillFailure> {
    let redactor = host.parts().redactor();
    let mut ports = HostImportPorts { host, agent_id: input.agent_id.clone() };
    let (mut import, request) = Import::begin(&mut ports, input).map_err(BackfillFailure::Step)?;
    let fragments = match reader.read_history(request).await {
        Ok(fragments) => fragments,
        Err(failure) => {
            import.read_failed(&mut ports);
            return Err(BackfillFailure::Read(failure));
        }
    };
    for fragment in fragments.as_array().map_or(&[][..], Vec::as_slice) {
        match import.consume(&mut ports, &redactor, fragment) {
            Ok(true) => tokio::task::yield_now().await,
            Ok(false) => break,
            Err(error) => {
                import.read_failed(&mut ports);
                return Err(BackfillFailure::Step(error));
            }
        }
    }
    import.finish(&mut ports).map_err(BackfillFailure::Step)
}

/// The `catch` of one session: a retired session or an unreadable history is not read again in this run; the
/// conversation is refreshed with what was imported; a timeout is only logged, a missing history or a rollout that is
/// not written yet is quiet, anything else is reported (`provider_history_backfill_pending`).
fn backfill_failed(host: &Arc<AgentHost>, session: &BackfillSession<'_>, history_key: &str, failure: &BackfillFailure) {
    if session.retired || failure.unreadable() {
        host.engine_routes().history().unreadable().insert(history_key.to_string());
    }
    let agent_id = text(session.agent, "id").unwrap_or_default();
    if let Err(error) = refresh_backfilled_conversation(host, agent_id, session.thread_id) {
        host.emit_error("provider_history_backfill_pending", &ReportedError::error(error, None), Some(agent_id), None, None);
    }
    if failure.timed_out() {
        tracing::warn!(target: "boot-recovery", provider = %session.provider, agent_id, "A provider history read timed out.");
        return;
    }
    if !(failure.missing_history() || failure.rollout_pending()) {
        host.emit_error("provider_history_backfill_pending", &failure.reported(), Some(agent_id), None, None);
    }
}

/// `#refreshBackfilledConversation(agentId, threadId)`: the latest 100 stored messages become the agent's snapshot
/// (merged into the live one while a turn runs), published when its content changed.
fn refresh_backfilled_conversation(host: &Arc<AgentHost>, agent_id: &str, thread_id: &str) -> Result<(), String> {
    let page = database(host, |db| {
        codebot_db::conversation_queries::read_conversation_page(
            db.connection(),
            agent_id,
            Some(thread_id),
            &json!({ "type": "latest" }),
            100,
            &json!({}),
        )
    })?;
    let persisted = json!({
        "agentId": page["agentId"],
        "threadId": page["threadId"],
        "activeTurnId": page["activeTurnId"],
        "revision": page["revision"],
        "messages": page["messages"],
    });
    host.conversation().with(host, |runtime| -> Result<(), String> {
        let live = runtime.loaded_snapshot(agent_id).cloned();
        let next = match &live {
            Some(live) if live.get("activeTurnId").is_some_and(truthy) => crate::conversation::merge_conversation_snapshots(&persisted, live),
            _ => persisted,
        };
        let previous_signature = live.as_ref().map(content_signature);
        runtime.set_snapshot(agent_id, &next);
        let target = Target::Agent(agent_id.to_string());
        let (mut published, cached) = match runtime.loaded_snapshot(agent_id).cloned() {
            Some(cached) => (cached, true),
            None => (next, false),
        };
        let signature = content_signature(&published);
        if live.is_some() && previous_signature.as_deref() == Some(signature.as_str()) {
            return Ok(());
        }
        runtime.publish_conversation(&mut published, Some(&signature))?;
        if cached {
            runtime.edit_snapshot(&target, |snapshot| *snapshot = published);
        }
        Ok(())
    })?
}

/// The ports of `importProviderHistory` on the host (the names and arguments of `engine_routes::history_import`).
struct HostImportPorts<'a> {
    host: &'a Arc<AgentHost>,
    agent_id: String,
}

impl HostImportPorts<'_> {
    fn mailbox<T>(&self, query: impl FnOnce(&mut crate::mailbox::MailboxStore) -> AgentResult<T>) -> Result<T, String> {
        self.host.mailbox().with(query).map_err(|error| error.message)
    }

    fn port(&self, scope: &'static str, name: &str, args: Vec<Value>) -> Result<Value, String> {
        self.host.ports().handle(&HostCall::new(scope, None, name, args))
    }
}

impl ImportPorts for HostImportPorts<'_> {
    fn call(&mut self, name: &str, args: &[Value]) -> Result<Value, String> {
        let arg = |index: usize| args.get(index).cloned().unwrap_or(Value::Null);
        let arg_text = |index: usize| args.get(index).and_then(Value::as_str).unwrap_or_default().to_string();
        let now = now_iso();
        match name {
            "database.ensureProviderHistoryImport" => {
                let input = with_keys(arg(0), [("now", json!(now))]);
                database(self.host, |db| provider_history::ensure_import(db, &input))
            }
            "database.stageProviderHistoryFragment" => {
                let given = arg(0);
                let cursor = given.get("cursor").cloned();
                let mut input = json!({ "sessionId": given["sessionId"], "fragment": given["fragment"], "cursorGiven": cursor.is_some(), "now": now });
                if let Some(cursor) = cursor {
                    input["cursor"] = cursor;
                }
                database(self.host, |db| provider_history::stage_fragment(db, &input))
            }
            "database.dropCompactedProviderHistoryItems" => {
                let input = json!({ "sessionId": arg(0), "turnId": arg(1) });
                database(self.host, |db| provider_history::drop_compacted_items(db, &input)).map(|()| Value::Null)
            }
            "database.stagedProviderHistoryItems" => {
                let input = arg(0);
                database(self.host, |db| provider_history::read_staged_items(db.connection(), &input))
            }
            "database.markProviderHistoryImportState" => {
                let mut input = json!({ "sessionId": arg(0), "state": arg(1), "cursorGiven": args.len() > 2, "now": now });
                if let Some(cursor) = args.get(2) {
                    input["cursor"] = cursor.clone();
                }
                database(self.host, |db| provider_history::mark_import_state(db, &input)).map(|()| Value::Null)
            }
            "database.importProviderHistoryMessages" => {
                let input = import_messages_input(&arg(0), &now);
                database(self.host, |db| provider_history::import_messages(db, &input)).map(|()| Value::Null)
            }
            "mailbox.q" => {
                let input = json!({ "op": arg(0), "args": arg(1) });
                database(self.host, |db| codebot_db::mailbox::call(db, "q", &input))
            }
            "findDelivery" => {
                let (agent, id) = (self.agent_id.clone(), arg_text(0));
                self.mailbox(|store| store.delivery_for_provider_message(&agent, &id)).map(Option::unwrap_or_default)
            }
            "findMessageDelivery" => {
                let (agent, id) = (self.agent_id.clone(), arg_text(0));
                self.mailbox(|store| store.delivery_for_message(&id, &agent)).map(Option::unwrap_or_default)
            }
            // `#hooks.quietRoutineDelivery(deliveryId)` (REV-BD). Asked in the `boot` scope: `turns` is serial, and a
            // call with no request there would drop the context of a running turn.
            "quietRoutineDelivery" => self.port("boot", "hooks.quietRoutineDelivery", vec![arg(0)]),
            "continuesQuietRun" => {
                let Some(request) = codebot_runtime::quiet_runs::answered_request_id(&arg(0)) else { return Ok(json!(false)) };
                let agent = self.agent_id.clone();
                let Some(run) = self.mailbox(|store| store.routine_delivery_of_request(&agent, &request))? else {
                    return Ok(json!(false));
                };
                let delivery = run.get("delivery").and_then(|delivery| delivery.get("id")).cloned().unwrap_or(Value::Null);
                // `#routines.quietRunForDelivery(deliveryId)` (REV-BD).
                self.port("boot", "hooks.quietRunDelivery", vec![delivery])
            }
            "requestAnswered" => {
                let id = arg_text(0);
                self.mailbox(|store| Ok(store.has_own_reply_from(&id) || store.has_sent_result_for(&id))).map(Value::Bool)
            }
            "followsUpOwnAnswer" => {
                let delivery = arg(0);
                self.mailbox(|store| Ok(store.follows_up_own_answer(&delivery))).map(Value::Bool)
            }
            other => Err(format!("The provider history import has no port {other}.")),
        }
    }
}

/// The input of `db:threads.providerHistory.importMessages` (`importProviderHistoryMessages` of `codebot-database.ts`):
/// one upsert per message, each with its own command and activity id.
fn import_messages_input(given: &Value, now: &str) -> Value {
    let upserts: Vec<Value> = given["messages"]
        .as_array()
        .map_or(&[][..], Vec::as_slice)
        .iter()
        .map(|message| {
            let mut upsert = json!({
                "agentId": given["agentId"],
                "threadId": given["threadId"],
                "message": message,
                "eventType": "provider-history.message-imported",
                "commandId": format!("conversation:provider-history.message-imported:{}", uuid::Uuid::new_v4()),
                "activityId": uuid::Uuid::new_v4().to_string(),
                "now": now,
            });
            if let Some(detail) = given.get("detail") {
                upsert["detail"] = detail.clone();
            }
            upsert
        })
        .collect();
    let mut input = json!({
        "sessionId": given["sessionId"],
        "turnId": given["turnId"],
        "complete": given["complete"],
        "compact": given.get("compact").and_then(Value::as_bool).unwrap_or(false),
        "now": now,
        "upserts": upserts,
    });
    if let Some(through) = given.get("throughItemIndex") {
        input["throughItemIndex"] = through.clone();
    }
    input
}

fn with_keys<const N: usize>(mut value: Value, keys: [(&str, Value); N]) -> Value {
    if let Some(record) = value.as_object_mut() {
        for (key, item) in keys {
            record.insert(key.to_string(), item);
        }
    }
    value
}

fn text<'a>(value: &'a Value, key: &str) -> Option<&'a str> {
    value.get(key).and_then(Value::as_str)
}

fn is_true(value: &Value) -> bool {
    value.as_bool() == Some(true)
}

/// JavaScript truthiness of a JSON value.
fn truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(flag) => *flag,
        Value::Number(number) => number.as_f64().is_some_and(|n| n != 0.0 && !n.is_nan()),
        Value::String(text) => !text.is_empty(),
        _ => true,
    }
}

/// `Date.now()`.
fn chrono_now_ms() -> f64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0.0, |elapsed| elapsed.as_millis() as f64)
}

async fn compact_imported_provider_history(host: &Arc<AgentHost>) {
    let state = host.engine_routes().history();
    if state.history_compacted.swap(true, Ordering::SeqCst) {
        return;
    }
    let (mut rows, mut bytes, mut after) = (0_i64, 0_i64, 0_i64);
    loop {
        match database(host, |db| provider_history::compact_next_imported_rows(db, after)) {
            Ok(Some(batch)) => {
                rows += batch.rows;
                bytes += batch.bytes;
                after = batch.through;
            }
            Ok(None) => {
                if rows > 0 {
                    tracing::info!(target: "boot-recovery", rows, bytes, "Compacted imported provider history.");
                }
                return;
            }
            Err(error) => {
                state.history_compacted.store(false, Ordering::SeqCst);
                tracing::warn!(target: "boot-recovery", error = %error, "Could not compact imported provider history.");
                return;
            }
        }
        tokio::time::sleep(COMPACTION_PAUSE).await;
    }
}

fn log_database_size(host: &Arc<AgentHost>) {
    if let Ok(size) = database(host, |db| db.size()) {
        tracing::info!(target: "thread-event-compaction", bytes = size.bytes, free_bytes = size.free_bytes, "The size of the app database.");
    }
}

/// `compactThreadEvents()`: the old thread events are compacted soon and every six hours after, while the host lives. A
/// second call does nothing.
pub fn start_event_compaction(host: &Arc<AgentHost>) {
    if host.engine_routes().history().thread_events_compacted.swap(true, Ordering::SeqCst) {
        return;
    }
    host.spawn(|host| {
        let host = Arc::downgrade(&host);
        async move {
            tokio::time::sleep(EVENT_COMPACTION_DELAY).await;
            compact_thread_events(host).await;
        }
    });
}

async fn compact_thread_events(host: Weak<AgentHost>) {
    loop {
        let Some(strong) = host.upgrade() else { return };
        compact_imported_provider_history(&strong).await;
        compact_thread_events_once(&strong).await;
        log_database_size(&strong);
        drop(strong);
        tokio::time::sleep(THREAD_EVENT_COMPACTION_INTERVAL).await;
    }
}

/// The result of one `compactThreadEvents(database)` run (`ThreadEventCompactionResult`).
#[derive(Debug, Default, PartialEq)]
pub struct EventCompaction {
    pub threads: i64,
    pub events: i64,
    pub rewritten: i64,
    pub deleted: i64,
    pub bytes_before: i64,
    pub bytes_after: i64,
    pub batches: i64,
    pub failed_threads: BTreeMap<String, i64>,
}

impl EventCompaction {
    /// Adds one batch; false when the batch says the run is done.
    pub fn add(&mut self, batch: &Value) -> bool {
        if batch.get("done").and_then(Value::as_bool) == Some(true) {
            return false;
        }
        self.batches += 1;
        self.events += number(batch, "events");
        self.rewritten += number(batch, "rewritten");
        self.deleted += number(batch, "deleted");
        self.bytes_before += number(batch, "bytesBefore");
        self.bytes_after += number(batch, "bytesAfter");
        if batch.get("completedThread").and_then(Value::as_bool) == Some(true) {
            self.threads += 1;
        }
        if let Some(thread) = batch.get("failedThread").and_then(Value::as_str) {
            *self.failed_threads.entry(thread.to_string()).or_insert(0) += 1;
        }
        true
    }
}

/// `#compactThreadEventsOnce()`: batches of `compactThreadEvents()` (`db:threads.replay.compactNext`) until done; a
/// failure ends the run with a warning (the loop goes on).
async fn compact_thread_events_once(host: &Arc<AgentHost>) {
    let mut result = EventCompaction::default();
    loop {
        let batch = database(host, |db| thread_replay::compact_next(db, &json!({ "now": now_iso() })));
        let batch = match batch {
            Ok(batch) => batch,
            Err(_) => {
                // TS logs only `cause.name` (an `Error`).
                tracing::warn!(target: "thread-event-compaction", name = "Error", "Could not compact old thread events.");
                return;
            }
        };
        if !result.add(&batch) {
            if result.rewritten > 0 || result.deleted > 0 || !result.failed_threads.is_empty() {
                tracing::info!(target: "thread-event-compaction", result = ?result, "Compacted old thread events.");
            }
            return;
        }
        tokio::time::sleep(EVENT_COMPACTION_PAUSE).await;
    }
}

/// A database call of these routes: the open database, its error as text.
fn database<T>(host: &Arc<AgentHost>, work: impl FnOnce(&codebot_db::store::CodeBotDb) -> codebot_db::schema::Result<T>) -> Result<T, String> {
    match host.with_db(work) {
        Ok(Ok(value)) => Ok(value),
        Ok(Err(error)) => Err(crate::store::db_failure(error).message),
        Err(error) => Err(error.message),
    }
}

fn number(value: &Value, key: &str) -> i64 {
    value.get(key).and_then(Value::as_i64).unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The `catch` of `backfillProviderHistory`: which failures are unreadable (not read again), which are quiet
    /// (`missingHistory`, `isCodexRolloutPending`), and a timeout (only logged).
    #[test]
    fn the_failure_classes_follow_the_typescript_catch() {
        let read = |failure: ClientFailure| BackfillFailure::Read(failure);
        let rpc = |code: i64, message: &str| read(ClientFailure::Rpc { code, message: message.into(), data: None });
        // (failure, unreadable, quiet, timed out)
        let cases = [
            (read(ClientFailure::Other(format!("{UNREADABLE_HISTORY} Codex sent a message over 32 MB."))), true, false, false),
            (read(ClientFailure::Other(format!("{UNREADABLE_HISTORY} thread not loaded: abc"))), true, true, false),
            (
                read(ClientFailure::Other(format!("{UNREADABLE_HISTORY} invalid paginated history lineage for t1: missing source rollout"))),
                true,
                true,
                false,
            ),
            (rpc(-32600, "thread t1 is not materialized yet"), false, true, false),
            (rpc(-32601, "list_turns is not supported yet"), false, true, false),
            (rpc(-32603, "internal error"), false, false, false),
            (read(ClientFailure::Timeout { provider_name: "Codex".into(), method: "thread/read".into() }), false, false, true),
            (BackfillFailure::Step("SQLITE_FULL: database or disk is full".into()), false, false, false),
        ];
        for (index, (failure, unreadable, quiet, timed_out)) in cases.iter().enumerate() {
            assert_eq!(failure.unreadable(), *unreadable, "case {index}: unreadable");
            assert_eq!(failure.missing_history() || failure.rollout_pending(), *quiet, "case {index}: quiet");
            assert_eq!(failure.timed_out(), *timed_out, "case {index}: timeout");
        }
    }

    /// `retiredSessionNeedsHistoryRead(imported, retiredAt)`.
    #[test]
    fn a_retired_session_is_read_until_it_was_imported_after_it_retired() {
        let at = "2026-01-02T00:00:00.000Z";
        assert!(retired_session_needs_history_read(&Value::Null, at));
        assert!(retired_session_needs_history_read(&json!({ "state": "pending", "updatedAt": "2026-01-03T00:00:00.000Z" }), at));
        assert!(retired_session_needs_history_read(&json!({ "state": "complete", "updatedAt": "2026-01-01T00:00:00.000Z" }), at));
        assert!(!retired_session_needs_history_read(&json!({ "state": "complete", "updatedAt": at }), at));
    }

    /// The input of `db:threads.providerHistory.importMessages` as `importProviderHistoryMessages` builds it.
    #[test]
    fn the_import_messages_input_has_one_upsert_per_message() {
        let given = json!({
            "sessionId": "s1", "turnId": "t1", "agentId": "a1", "threadId": "th1",
            "messages": [{ "id": "m1" }, { "id": "m2" }], "complete": true, "detail": { "provider": "codex" },
        });
        let input = import_messages_input(&given, "2026-01-01T00:00:00.000Z");
        assert_eq!(input["compact"], json!(false));
        assert!(input.get("throughItemIndex").is_none());
        let upserts = input["upserts"].as_array().unwrap();
        assert_eq!(upserts.len(), 2);
        assert_eq!(upserts[1]["message"], json!({ "id": "m2" }));
        assert_eq!(upserts[0]["detail"], json!({ "provider": "codex" }));
        assert_eq!(upserts[0]["eventType"], json!("provider-history.message-imported"));
        assert!(upserts[0]["commandId"].as_str().unwrap().starts_with("conversation:provider-history.message-imported:"));
        assert_ne!(upserts[0]["activityId"], upserts[1]["activityId"]);
    }

    /// `compactThreadEvents(database)` of `thread-event-compaction-run.ts`: the sums of the batches until `done`.
    #[test]
    fn the_event_compaction_result_sums_the_batches() {
        let mut result = EventCompaction::default();
        let batches = [
            json!({ "done": false, "events": 3, "rewritten": 1, "deleted": 2, "bytesBefore": 100, "bytesAfter": 40, "completedThread": false, "failedThread": null }),
            json!({ "done": false, "events": 1, "rewritten": 0, "deleted": 0, "bytesBefore": 0, "bytesAfter": 0, "completedThread": true, "failedThread": null }),
            json!({ "done": false, "events": 0, "rewritten": 0, "deleted": 0, "bytesBefore": 0, "bytesAfter": 0, "completedThread": false, "failedThread": "Error" }),
            json!({ "done": false, "events": 0, "rewritten": 0, "deleted": 0, "bytesBefore": 0, "bytesAfter": 0, "completedThread": false, "failedThread": "Error" }),
        ];
        for batch in &batches {
            assert!(result.add(batch));
        }
        assert!(!result.add(&json!({ "done": true })));
        let expected = EventCompaction {
            threads: 1,
            events: 4,
            rewritten: 1,
            deleted: 2,
            bytes_before: 100,
            bytes_after: 40,
            batches: 4,
            failed_threads: BTreeMap::from([("Error".to_string(), 2)]),
        };
        assert_eq!(result, expected);
    }
}
