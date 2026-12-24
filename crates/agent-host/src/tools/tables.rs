use super::engine::SCOPE;
use crate::host::AgentHost;
use crate::ports::{Answer, PortRequest, PortResult};
use codebot_db::agent_tables::{AgentTables, Check, SchemaChange, TablesError};
use codebot_db::protocol::Param;
use codebot_runtime::tools::data::{Check as SqlCheck, Mode, check_agent_sql, schema_change};
use serde_json::{Value, json};
use std::sync::Arc;

type Reply = Result<Check<Value>, TablesError>;
type Job = Box<dyn FnOnce(&AgentTables) -> Reply + Send>;

pub fn register(host: &Arc<AgentHost>) {
    let tables = Arc::new(AgentTables::new(host.unstarted_store().shared_root()));
    let jobs: [(&str, fn(&PortRequest<'_>) -> Result<Job, String>); 4] =
        [("tables.list", list), ("tables.query", query), ("tables.execute", execute), ("tables.remove", remove)];
    for (name, job) in jobs {
        let tables = Arc::clone(&tables);
        host.ports().answer_async(SCOPE, name, move |request| match job(request) {
            Ok(job) => {
                let tables = Arc::clone(&tables);
                Answer::Later(Box::pin(async move {
                    tokio::task::spawn_blocking(move || port_result(job(&tables))).await.map_err(|error| error.to_string())?
                }))
            }
            Err(message) => Answer::Now(Err(message)),
        });
    }
}

fn list(_: &PortRequest<'_>) -> Result<Job, String> {
    Ok(Box::new(|tables| Ok(tables.list()?.map(|list| json!(list)))))
}

fn query(request: &PortRequest<'_>) -> Result<Job, String> {
    let (sql, params) = (request.str_arg(0)?.to_string(), params(request.arg(1))?);
    Ok(Box::new(move |tables| match check_agent_sql(&sql, Mode::Read) {
        SqlCheck::Fail(message) => Ok(Err(message)),
        SqlCheck::Ok(sql) => Ok(tables.query(&sql, params)?.map(|rows| {
            json!({ "columns": rows.columns, "rows": rows.rows, "truncated": rows.truncated })
        })),
    }))
}

fn execute(request: &PortRequest<'_>) -> Result<Job, String> {
    let (agent_id, sql) = (request.str_arg(0)?.to_string(), request.str_arg(1)?.to_string());
    let params = params(request.arg(2))?;
    Ok(Box::new(move |tables| match check_agent_sql(&sql, Mode::Write) {
        SqlCheck::Fail(message) => Ok(Err(message)),
        SqlCheck::Ok(sql) => {
            let change = match schema_change(&sql) {
                Some("create") => Some(SchemaChange::Create),
                Some("drop") => Some(SchemaChange::Drop),
                Some("alter") => Some(SchemaChange::Alter),
                _ => None,
            };
            Ok(tables.execute(&agent_id, &sql, params, change)?.map(|written| {
                json!({ "changes": written.changes, "lastInsertRowid": written.last_insert_rowid })
            }))
        }
    }))
}

fn remove(request: &PortRequest<'_>) -> Result<Job, String> {
    let (agent_id, name) = (request.str_arg(0)?.to_string(), request.str_arg(1)?.to_string());
    Ok(Box::new(move |tables| Ok(tables.remove(&agent_id, &name)?.map(Value::String))))
}

fn params(value: &Value) -> Result<Vec<Param>, String> {
    serde_json::from_value(value.clone()).map_err(|error| error.to_string())
}

fn port_result(reply: Reply) -> PortResult {
    match reply {
        Ok(Ok(value)) => Ok(json!({ "ok": true, "value": value })),
        Ok(Err(message)) => Ok(json!({ "ok": false, "message": message })),
        Err(error) => Err(format!("AgentTablesError: {error}")),
    }
}
