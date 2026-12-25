//! The `store.database.*` ports of the engines: `CodeBotDatabase` (`src/backend/codebot-database.ts`) as the turn loop,
//! the drain scheduler, boot recovery and the thread lifecycle reach it.
//!
//! Each answer runs on the agent thread (as better-sqlite3 runs on the Electron main thread) and calls the same
//! `codebot_db` function as the `db:*` method that the TypeScript facade calls when the threads and usage areas are on
//! Rust (`provider-sessions.ts`, `conversation-queries.ts`, `agent-history-queries.ts`, `conversation-writer.ts`,
//! `db-usage.ts`), with the values that the facade adds (ids, times, costs). A database error is the error text that
//! `CodeBotDatabase` throws.
//!
//! [`register_ports`] answers them in one scope; each route calls it for its scopes (`turns`: RT-WIRE3; `drain`,
//! `boot`, `threads`: AGENT-ENGINES).
//!
//! Owner: AGENT-ENGINES.
use super::PortRequest;
use crate::host::AgentHost;
use codebot_db::conversation_queries as queries;
use codebot_db::conversation_writer as writer;
use codebot_db::pricing::{UsageTokens, estimate_usage_cost};
use codebot_db::schema::{DbError, now_iso};
use codebot_db::store::CodeBotDb;
use codebot_db::thread_misc::{self, ProviderSessions};
use codebot_db::usage::{AgentUsage, SkillLoadSample};
use serde_json::{Map, Value, json};
use std::sync::{Arc, Weak};

/// Every port of this part (for coverage checks).
pub const PORTS: &[&str] = &[
    "store.database.activeProviderSession",
    "store.database.activeProviderSessionThreads",
    "store.database.bindProviderSession",
    "store.database.deactivateProviderSessions",
    "store.database.listExternalSessionIds",
    "store.database.listProviderSessionIds",
    "store.database.listProviderSessions",
    "store.database.persistConversationChanges",
    "store.database.readActiveTurnId",
    "store.database.readAgentHistory",
    "store.database.readConversationMessages",
    "store.database.readConversationMessagesOfItemType",
    "store.database.readConversationRecoveryMessages",
    "store.database.readConversationRuntime",
    "store.database.readRunningTurnIds",
    "store.database.usage.readTurnTotals",
    "store.database.usage.recordSkillLoad",
    "store.database.usage.turnModel",
    "store.database.useThreadRewind",
];

type DbAnswer = fn(&CodeBotDb, &PortRequest<'_>) -> Result<Value, DbFailure>;

/// Why a database port failed: the database, or an argument that the TypeScript method would reject.
pub enum DbFailure {
    Db(DbError),
    Text(String),
}

impl From<DbError> for DbFailure {
    fn from(error: DbError) -> Self {
        Self::Db(error)
    }
}

impl From<serde_json::Error> for DbFailure {
    fn from(error: serde_json::Error) -> Self {
        Self::Text(error.to_string())
    }
}

/// Registers every `store.database.*` port in `scope`.
pub fn register_ports(host: &Arc<AgentHost>, scope: &'static str) {
    let answers: &[(&str, DbAnswer)] = &[
        ("store.database.activeProviderSession", active_provider_session),
        ("store.database.activeProviderSessionThreads", active_provider_session_threads),
        ("store.database.bindProviderSession", bind_provider_session_port),
        ("store.database.deactivateProviderSessions", deactivate_provider_sessions_port),
        ("store.database.listExternalSessionIds", list_external_session_ids),
        ("store.database.listProviderSessionIds", list_provider_session_ids),
        ("store.database.listProviderSessions", list_provider_sessions),
        ("store.database.persistConversationChanges", persist_conversation_changes_port),
        ("store.database.readActiveTurnId", read_active_turn_id),
        ("store.database.readAgentHistory", read_agent_history),
        ("store.database.readConversationMessages", read_conversation_messages),
        ("store.database.readConversationMessagesOfItemType", read_conversation_messages_of_item_type),
        ("store.database.readConversationRecoveryMessages", read_conversation_recovery_messages),
        ("store.database.readConversationRuntime", read_conversation_runtime),
        ("store.database.readRunningTurnIds", read_running_turn_ids),
        ("store.database.usage.readTurnTotals", read_turn_totals),
        ("store.database.usage.recordSkillLoad", record_skill_load_port),
        ("store.database.usage.turnModel", turn_model),
        ("store.database.useThreadRewind", use_thread_rewind),
    ];
    for (name, answer) in answers {
        let weak = Arc::downgrade(host);
        let answer = *answer;
        host.ports().answer(scope, name, move |request| run(&weak, request, answer));
    }
}

/// Runs `answer` on the open database; a failure is the text that `CodeBotDatabase` throws.
fn run(host: &Weak<AgentHost>, request: &mut PortRequest<'_>, answer: DbAnswer) -> Result<Value, String> {
    let host = host.upgrade().ok_or_else(|| crate::error::AgentError::text("error.app.notReady").message)?;
    let request: &PortRequest<'_> = request;
    match host.with_db(|db| answer(db, request)).map_err(|error| error.message)? {
        Ok(value) => Ok(value),
        Err(DbFailure::Db(error)) => Err(crate::store::db_failure(error).message),
        Err(DbFailure::Text(text)) => Err(text),
    }
}

/// A text argument; `None` for null or a left-out argument (TypeScript `string | null` and `undefined`).
fn opt_text<'a>(request: &'a PortRequest<'_>, index: usize) -> Option<&'a str> {
    request.arg(index).as_str()
}

fn text<'a>(request: &'a PortRequest<'_>, index: usize) -> &'a str {
    opt_text(request, index).unwrap_or_default()
}

fn texts(value: &Value) -> Vec<String> {
    value.as_array().map(|items| items.iter().filter_map(|item| item.as_str().map(str::to_string)).collect()).unwrap_or_default()
}

fn to_json<T: serde::Serialize>(value: &T) -> Result<Value, DbFailure> {
    Ok(serde_json::to_value(value)?)
}

fn active_provider_session(db: &CodeBotDb, request: &PortRequest<'_>) -> Result<Value, DbFailure> {
    to_json(&ProviderSessions::new(db).active(text(request, 0), text(request, 1))?)
}

fn list_provider_sessions(db: &CodeBotDb, request: &PortRequest<'_>) -> Result<Value, DbFailure> {
    to_json(&ProviderSessions::new(db).list(text(request, 0))?)
}

fn list_provider_session_ids(db: &CodeBotDb, request: &PortRequest<'_>) -> Result<Value, DbFailure> {
    to_json(&ProviderSessions::new(db).ids(opt_text(request, 0))?)
}

fn list_external_session_ids(db: &CodeBotDb, _request: &PortRequest<'_>) -> Result<Value, DbFailure> {
    to_json(&ProviderSessions::new(db).external_ids()?)
}

fn active_provider_session_threads(db: &CodeBotDb, request: &PortRequest<'_>) -> Result<Value, DbFailure> {
    to_json(&ProviderSessions::new(db).active_threads(text(request, 0))?)
}

fn bind_provider_session_port(db: &CodeBotDb, request: &PortRequest<'_>) -> Result<Value, DbFailure> {
    bind_provider_session(db, request.arg(0))
}

/// `ProviderSessions.bindProviderSession(input)`: a new active session of the thread (the others of the thread become
/// inactive), with a new id, the time now and `resumeCursor ?? externalSessionId`. Its answer is the session.
pub fn bind_provider_session(db: &CodeBotDb, input: &Value) -> Result<Value, DbFailure> {
    let field = |key: &str| input.get(key).cloned().unwrap_or(Value::Null);
    if !crate::contracts::is_agent_provider(input.get("provider")) {
        return Err(DbFailure::Text("Unknown provider for a provider session.".into()));
    }
    let now = now_iso();
    let resume_cursor = match input.get("resumeCursor") {
        Some(Value::Null) | None => field("externalSessionId"),
        Some(cursor) => cursor.clone(),
    };
    let session = json!({
        "id": uuid::Uuid::new_v4().to_string(),
        "threadId": field("threadId"),
        "provider": field("provider"),
        "externalSessionId": field("externalSessionId"),
        "model": field("model"),
        "effort": field("effort"),
        "state": "active",
        "createdAt": now,
        "updatedAt": now,
        "resumeCursor": resume_cursor,
    });
    Ok(ProviderSessions::new(db).bind(&session, &session.to_string())?)
}

fn deactivate_provider_sessions_port(db: &CodeBotDb, request: &PortRequest<'_>) -> Result<Value, DbFailure> {
    deactivate_provider_sessions(db, text(request, 0))?;
    Ok(Value::Null)
}

/// `ProviderSessions.deactivateProviderSessions(threadId)`.
pub fn deactivate_provider_sessions(db: &CodeBotDb, thread_id: &str) -> Result<(), DbError> {
    let command_id = format!("provider-session:deactivate:{thread_id}:{}", uuid::Uuid::new_v4());
    ProviderSessions::new(db).deactivate(thread_id, &command_id, &now_iso())
}

fn use_thread_rewind(db: &CodeBotDb, request: &PortRequest<'_>) -> Result<Value, DbFailure> {
    codebot_db::thread_rewinds::mark_used(db.connection(), text(request, 0), &now_iso())?;
    Ok(Value::Null)
}

fn read_active_turn_id(db: &CodeBotDb, request: &PortRequest<'_>) -> Result<Value, DbFailure> {
    to_json(&queries::read_active_turn_id(db.connection(), text(request, 0), opt_text(request, 1))?)
}

fn read_running_turn_ids(db: &CodeBotDb, _request: &PortRequest<'_>) -> Result<Value, DbFailure> {
    Ok(queries::read_running_turn_ids(db.connection())?)
}

fn read_conversation_runtime(db: &CodeBotDb, request: &PortRequest<'_>) -> Result<Value, DbFailure> {
    Ok(queries::read_conversation_runtime(db.connection(), text(request, 0), opt_text(request, 1))?)
}

fn read_conversation_messages(db: &CodeBotDb, request: &PortRequest<'_>) -> Result<Value, DbFailure> {
    let ids = texts(request.arg(2));
    to_json(&queries::read_conversation_messages(db.connection(), text(request, 0), opt_text(request, 1), &ids)?)
}

fn read_conversation_messages_of_item_type(db: &CodeBotDb, request: &PortRequest<'_>) -> Result<Value, DbFailure> {
    let (agent, thread, item_type) = (text(request, 0), text(request, 1), text(request, 2));
    to_json(&queries::read_messages_of_item_type(db.connection(), agent, thread, item_type)?)
}

fn read_conversation_recovery_messages(db: &CodeBotDb, request: &PortRequest<'_>) -> Result<Value, DbFailure> {
    let (agent, thread, active) = (text(request, 0), opt_text(request, 1), opt_text(request, 2));
    to_json(&queries::read_recovery_messages(db.connection(), agent, thread, active)?)
}

fn read_agent_history(db: &CodeBotDb, request: &PortRequest<'_>) -> Result<Value, DbFailure> {
    let (agent, thread) = (text(request, 0), text(request, 1));
    to_json(&thread_misc::read_agent_history(db.connection(), agent, thread, request.arg(2))?)
}

fn persist_conversation_changes_port(db: &CodeBotDb, request: &PortRequest<'_>) -> Result<Value, DbFailure> {
    let input = request.arg(0).as_object().cloned().unwrap_or_default();
    to_json(&persist_conversation_changes(db, &input)?)
}

/// `ConversationWriter.persistConversationChanges(input)` (Rust path): the command id when none is given, an activity
/// id and the time now. The answer is the new revision.
pub fn persist_conversation_changes(db: &CodeBotDb, input: &Map<String, Value>) -> Result<i64, DbError> {
    let field = |key: &str| input.get(key).cloned().unwrap_or(Value::Null);
    let event_type = input.get("eventType").and_then(Value::as_str).unwrap_or_default();
    let given = input.get("commandId").filter(|id| !id.is_null());
    let command_id = given.cloned().unwrap_or_else(|| json!(format!("conversation:{event_type}:{}", uuid::Uuid::new_v4())));
    let mut params = Map::new();
    params.insert("agentId".into(), field("agentId"));
    params.insert("threadId".into(), field("threadId"));
    params.insert("activeTurnId".into(), field("activeTurnId"));
    params.insert("changedMessages".into(), field("changedMessages"));
    for key in ["removedMessageIds", "deletedMessageIds", "detail"] {
        if let Some(value) = input.get(key).filter(|value| !value.is_null()) {
            params.insert(key.into(), value.clone());
        }
    }
    params.insert("eventType".into(), field("eventType"));
    params.insert("commandId".into(), command_id);
    params.insert("commandIdGiven".into(), json!(given.is_some()));
    params.insert("activityId".into(), json!(uuid::Uuid::new_v4().to_string()));
    params.insert("now".into(), json!(now_iso()));
    writer::persist_conversation_changes(db, &Value::Object(params))
}

fn turn_model(db: &CodeBotDb, request: &PortRequest<'_>) -> Result<Value, DbFailure> {
    to_json(&AgentUsage::new(db).turn_model(text(request, 0), text(request, 1), text(request, 2))?)
}

fn read_turn_totals(db: &CodeBotDb, request: &PortRequest<'_>) -> Result<Value, DbFailure> {
    Ok(match AgentUsage::new(db).read_turn_totals(text(request, 0), text(request, 1), text(request, 2))? {
        Some((tokens, cached_input, cost_usd)) => json!({ "tokens": tokens, "cachedInput": cached_input, "costUsd": cost_usd }),
        None => Value::Null,
    })
}

fn record_skill_load_port(db: &CodeBotDb, request: &PortRequest<'_>) -> Result<Value, DbFailure> {
    record_skill_load(db, request.arg(0))?;
    Ok(Value::Null)
}

/// `AgentUsage.recordSkillLoad(sample)`: the cost of the skill's tokens as uncached input (`estimateUsageCost`), null
/// without tokens.
pub fn record_skill_load(db: &CodeBotDb, sample: &Value) -> Result<(), DbFailure> {
    let text = |key: &str| sample.get(key).and_then(Value::as_str).unwrap_or_default().to_string();
    let tokens = sample.get("tokens").and_then(Value::as_f64);
    let occurred_at = text("occurredAt");
    let (provider, model) = (text("provider"), text("model"));
    let cost = tokens.and_then(|tokens| {
        let input = UsageTokens { uncached_input: Some(tokens), cached_input: Some(0.0), cache_creation: Some(0.0), output: Some(0.0) };
        estimate_usage_cost(&provider, &model, &input, None, None, &occurred_at).cost
    });
    AgentUsage::new(db).record_skill_load(&SkillLoadSample {
        agent_id: text("agentId"),
        session_id: text("sessionId"),
        turn_id: text("turnId"),
        item_id: text("itemId"),
        provider,
        model,
        skill: text("skill"),
        tokens: sample.get("tokens").and_then(Value::as_i64),
        cost,
        occurred_at,
    })?;
    Ok(())
}
