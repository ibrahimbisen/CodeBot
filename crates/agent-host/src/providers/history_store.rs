//! `providerHistoryPersistence(database, provider)` of `src/backend/provider-history-persistence.ts`: the app's store of
//! a provider's finished turns (`provider_history_imports`, `provider_history_turns`, `provider_history_staging`), as
//! the providers that do not keep a readable history themselves (Pi, the ACP agents) use it. The `append` of the agent
//! service skips routine sessions (`isRoutineSession`).
//!
//! Owner: AGENT-PROV.
use super::{BoxFuture, ProviderHistory};
use crate::host::AgentHost;
use codebot_db::provider_history;
use codebot_db::schema::now_iso;
use codebot_db::store::CodeBotDb;
use serde_json::{Map, Value, json};
use std::sync::{Arc, Weak};

/// The page size of the TS reader.
const PAGE: i64 = 50;

/// The history store of one provider on the host's database.
pub struct HostHistory {
    host: Weak<AgentHost>,
    provider: String,
}

impl HostHistory {
    pub fn new(host: Weak<AgentHost>, provider: &str) -> Self {
        Self { host, provider: provider.to_owned() }
    }
}

fn database<T>(host: &Weak<AgentHost>, work: impl FnOnce(&CodeBotDb) -> codebot_db::schema::Result<T>) -> Result<T, String> {
    let host = host.upgrade().ok_or_else(|| "The agent service has stopped.".to_owned())?;
    match host.with_db(work) {
        Ok(Ok(value)) => Ok(value),
        Ok(Err(error)) => Err(crate::store::db_failure(error).message),
        Err(error) => Err(error.message),
    }
}

fn row(db: &CodeBotDb, op: &str, args: Value) -> codebot_db::schema::Result<Option<Value>> {
    let found = codebot_db::mailbox::call(db, "q", &json!({ "op": op, "args": args }))?;
    Ok(found.is_object().then_some(found))
}

fn text(value: &Value, key: &str) -> String {
    value.get(key).and_then(Value::as_str).unwrap_or_default().to_owned()
}

/// `findSession(externalSessionId)`: `(sessionId, state)`.
fn find_session(db: &CodeBotDb, provider: &str, external: &str) -> codebot_db::schema::Result<Option<(String, String)>> {
    Ok(row(db, "historyImportSession", json!([provider, external]))?.map(|found| (text(&found, "session_id"), text(&found, "state"))))
}

/// One fragment of a stored turn (`consume({ turnId, status?, startedAt?, recordsOnly?, items, itemOffset?, complete })`).
fn fragment(turn: &Value, records_only: bool, items: Vec<Value>, offset: Option<i64>, complete: bool) -> Value {
    let mut out = Map::new();
    out.insert("turnId".into(), turn["turnId"].clone());
    if !turn["status"].is_null() {
        out.insert("status".into(), turn["status"].clone());
    }
    if !turn["startedAt"].is_null() {
        out.insert("startedAt".into(), turn["startedAt"].clone());
    }
    if records_only {
        out.insert("recordsOnly".into(), json!(true));
    }
    out.insert("items".into(), Value::Array(items));
    if let Some(offset) = offset {
        out.insert("itemOffset".into(), json!(offset));
    }
    out.insert("complete".into(), json!(complete));
    Value::Object(out)
}

/// `read(request, consume)` with every fragment kept.
fn read_all(db: &CodeBotDb, provider: &str, request: &Value) -> codebot_db::schema::Result<Vec<Value>> {
    let mut out = Vec::new();
    if request["providerOnly"] == json!(true) {
        return Ok(out);
    }
    let Some((session_id, _)) = find_session(db, provider, request["threadId"].as_str().unwrap_or_default())? else {
        return Ok(out);
    };
    let records_only = provider != "codex" && provider != "claude";
    let no_items = request["items"] == json!("none");
    let mut after = Value::Null;
    loop {
        let mut page_input = json!({ "sessionId": session_id, "limit": PAGE });
        if !after.is_null() {
            page_input["after"] = after.clone();
        }
        let page = provider_history::read_staged_turn_page(db.connection(), &page_input)?;
        for turn in page["turns"].as_array().into_iter().flatten() {
            let turn_complete = turn["complete"] == json!(true);
            if no_items {
                out.push(fragment(turn, records_only, Vec::new(), None, turn_complete));
                continue;
            }
            let mut after_index: i64 = -1;
            loop {
                let items = provider_history::read_staged_items(
                    db.connection(),
                    &json!({ "sessionId": session_id, "turnId": turn["turnId"], "afterIndex": after_index, "limit": PAGE }),
                )?;
                let items = items.as_array().cloned().unwrap_or_default();
                if items.is_empty() {
                    out.push(fragment(turn, records_only, Vec::new(), Some(after_index + 1), turn_complete));
                    break;
                }
                let first = items[0]["itemIndex"].as_i64().unwrap_or(after_index + 1);
                let last = items.last().and_then(|item| item["itemIndex"].as_i64());
                let complete = (items.len() as i64) < PAGE && turn_complete;
                let values = items.iter().map(|item| item["item"].clone()).collect();
                out.push(fragment(turn, records_only, values, Some(first), complete));
                match last {
                    Some(last) if !complete && last > after_index => after_index = last,
                    _ => break,
                }
            }
        }
        if page["nextCursor"].is_null() {
            return Ok(out);
        }
        after = page["nextCursor"].clone();
    }
}

/// `append(externalSessionId, fragment)`.
fn append(db: &CodeBotDb, provider: &str, external: &str, fragment: &Value) -> codebot_db::schema::Result<()> {
    let now = now_iso();
    let session_id = match find_session(db, provider, external)? {
        Some((session_id, _)) => session_id,
        None => {
            let Some(session) = row(db, "providerSession", json!([provider, external]))? else {
                return Err(codebot_db::schema::DbError::Message(format!(
                    "Unknown provider session for ACP history append: {external}"
                )));
            };
            let session_id = text(&session, "id");
            provider_history::ensure_import(
                db,
                &json!({
                    "sessionId": session_id,
                    "threadId": text(&session, "thread_id"),
                    "provider": provider,
                    "externalSessionId": external,
                    "now": now,
                }),
            )?;
            session_id
        }
    };
    provider_history::stage_fragment(
        db,
        &json!({ "sessionId": session_id, "fragment": fragment, "cursorGiven": false, "now": now }),
    )?;
    Ok(())
}

impl ProviderHistory for HostHistory {
    fn read(&self, request: Value) -> BoxFuture<Result<Vec<Value>, String>> {
        let result = database(&self.host, |db| read_all(db, &self.provider, &request));
        Box::pin(std::future::ready(result))
    }

    fn complete(&self, request: Value) -> BoxFuture<Result<bool, String>> {
        let external = request["threadId"].as_str().unwrap_or_default().to_owned();
        let result = database(&self.host, |db| {
            Ok(find_session(db, &self.provider, &external)?.is_some_and(|(_, state)| state == "complete"))
        });
        Box::pin(std::future::ready(result))
    }

    fn append(&self, thread_id: String, fragment: Value) -> BoxFuture<Result<(), String>> {
        let routine = self.host.upgrade().is_some_and(|host| {
            host.conversation().with(&host, |runtime| runtime.registry.is_routine_session(&thread_id)).unwrap_or(false)
        });
        if routine {
            return Box::pin(std::future::ready(Ok(())));
        }
        let result = database(&self.host, |db| append(db, &self.provider, &thread_id, &fragment));
        Box::pin(std::future::ready(result))
    }
}

/// The history store of `provider` on `host`.
pub fn host_history(host: Weak<AgentHost>, provider: &str) -> Arc<dyn ProviderHistory> {
    Arc::new(HostHistory::new(host, provider))
}
