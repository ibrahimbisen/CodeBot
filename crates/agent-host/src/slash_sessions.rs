use crate::error::{AgentError, AgentResult};
use crate::host::AgentHost;
use crate::providers::client::RuntimeClient;
use serde_json::{Map, Value, json};
use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

const LIST_METHOD: &str = "codebot/claudeSessions/list";
const HISTORY_METHOD: &str = "codebot/claudeSessions/history";
const RESUME_HISTORY_EVENT: &str = "thread.session-resumed";
const SESSION_LIMIT: u64 = 100;
const SEARCH_LIMIT: u64 = 500;
const IMPORTED_MESSAGE_LIMIT: usize = 400;
const TITLE_LIMIT: usize = 120;
const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);
const CLAUDE: &str = "claude";

struct Summary {
    session_id: String,
    title: String,
    first_prompt: Option<String>,
    updated_at: f64,
    created_at: Option<f64>,
    git_branch: Option<String>,
}

fn text(value: &Value, key: &str) -> Option<String> {
    value.get(key).and_then(Value::as_str).map(str::to_string)
}

fn iso(milliseconds: f64) -> Option<String> {
    milliseconds
        .is_finite()
        .then(|| codebot_db::schema::iso_from_millis(milliseconds as i64))
}

fn claude_agent(host: &Arc<AgentHost>, agent_id: &str) -> AgentResult<(Value, Arc<dyn RuntimeClient>, String)> {
    let agent = host
        .store()?
        .get(agent_id)
        .map(Value::Object)
        .ok_or_else(|| AgentError::text("error.agent.selectedGone"))?;
    if agent.get("provider").and_then(Value::as_str) != Some(CLAUDE) {
        return Err(AgentError::text("error.slash.resumeUnsupported"));
    }
    let providers = host.providers();
    let client = providers
        .client_for_agent(&agent)
        .or_else(|| providers.current_client(CLAUDE))
        .and_then(|shared| providers.runtime_client(&shared))
        .filter(|client| client.running())
        .ok_or_else(|| AgentError::text("error.slash.resumeEngineOff"))?;
    let folder = crate::engine_routes::workspace::agent_working_directory(host, &agent)
        .as_str()
        .unwrap_or_default()
        .to_string();
    if folder.is_empty() {
        return Err(AgentError::text("error.slash.resumeUnsupported"));
    }
    Ok((agent, client, folder))
}

fn decode(value: Value) -> AgentResult<Vec<Summary>> {
    let rows = value
        .as_array()
        .ok_or_else(|| AgentError::new("Invalid Claude session list."))?;
    rows.iter()
        .map(|row| {
            Ok(Summary {
                session_id: text(row, "sessionId").ok_or_else(|| AgentError::new("Invalid Claude session row."))?,
                title: text(row, "title").unwrap_or_default(),
                first_prompt: text(row, "firstPrompt"),
                updated_at: row
                    .get("updatedAt")
                    .and_then(Value::as_f64)
                    .ok_or_else(|| AgentError::new("Invalid Claude session row."))?,
                created_at: row.get("createdAt").and_then(Value::as_f64),
                git_branch: text(row, "gitBranch"),
            })
        })
        .collect()
}

async fn sessions(client: &Arc<dyn RuntimeClient>, folder: &str, limit: u64) -> AgentResult<Vec<Summary>> {
    let answer = client
        .request(LIST_METHOD, json!({ "cwd": folder, "limit": limit }), Some(REQUEST_TIMEOUT))
        .await
        .map_err(|failure| AgentError::new(failure.message()))?;
    decode(answer)
}

fn chats_of_sessions(host: &Arc<AgentHost>, agent_id: &str) -> AgentResult<HashMap<String, Option<String>>> {
    let rows = host
        .with_db(|db| {
            codebot_db::mailbox::call(
                db,
                "q",
                &json!({ "op": "chatsOfSessions", "args": [agent_id, CLAUDE] }),
            )
        })?
        .map_err(|error| AgentError::new(error.to_string()))?;
    let mut chats = HashMap::new();
    for row in rows.as_array().cloned().unwrap_or_default() {
        let (Some(session), Some(thread)) = (text(&row, "session_id"), text(&row, "thread_id")) else {
            continue;
        };
        let task = crate::threads::tasks::task_for_thread(host, &thread)?
            .and_then(|task_id| crate::threads::tasks::task(host, &task_id).ok().flatten())
            .filter(|task| task.is_open())
            .map(|task| task.task_id);
        chats.insert(session, task);
    }
    Ok(chats)
}

pub async fn list(host: &Arc<AgentHost>, agent_id: &str) -> AgentResult<Value> {
    let (_, client, folder) = claude_agent(host, agent_id)?;
    let found = sessions(&client, &folder, SESSION_LIMIT).await?;
    let used = chats_of_sessions(host, agent_id)?;
    let rows: Vec<Value> = found
        .into_iter()
        .map(|session| {
            json!({
                "sessionId": session.session_id,
                "title": session.title,
                "firstPrompt": session.first_prompt,
                "updatedAt": iso(session.updated_at).unwrap_or_else(|| codebot_db::schema::iso_from_millis(0)),
                "createdAt": session.created_at.and_then(iso),
                "gitBranch": session.git_branch,
                "taskId": used.get(&session.session_id).cloned().flatten(),
                "current": used.contains_key(&session.session_id),
            })
        })
        .collect();
    Ok(json!({ "agentId": agent_id, "folder": folder, "sessions": rows }))
}

fn started_at(fragment: &Value, fallback: f64) -> f64 {
    match fragment.get("startedAt").and_then(Value::as_f64) {
        Some(value) if value > 100_000_000_000.0 => value,
        Some(value) if value > 100_000_000.0 => value * 1000.0,
        _ => fallback,
    }
}

fn history_message(item: &Value, turn_id: &str, created_at: f64) -> Option<Value> {
    let id = text(item, "id").filter(|id| !id.is_empty())?;
    let created_at = iso(created_at)?;
    let (author, body) = match item.get("type").and_then(Value::as_str) {
        Some("userMessage") => {
            let parts: Vec<&str> = item
                .get("content")
                .and_then(Value::as_array)
                .map(|parts| {
                    parts
                        .iter()
                        .filter(|part| part.get("type").and_then(Value::as_str) == Some("text"))
                        .filter_map(|part| part.get("text").and_then(Value::as_str))
                        .filter(|text| !text.is_empty())
                        .collect()
                })
                .unwrap_or_default();
            ("user", parts.join("\n").trim().to_string())
        }
        Some("agentMessage") if item.get("phase").and_then(Value::as_str) != Some("commentary") => {
            ("assistant", text(item, "text").unwrap_or_default().trim().to_string())
        }
        _ => return None,
    };
    if body.is_empty() {
        return None;
    }
    Some(json!({
        "id": id, "turnId": turn_id, "author": author, "source": author, "text": body,
        "createdAt": created_at, "status": "completed",
    }))
}

async fn history(client: &Arc<dyn RuntimeClient>, folder: &str, session: &Summary) -> Vec<Value> {
    let answer = client
        .request(HISTORY_METHOD, json!({ "sessionId": session.session_id, "cwd": folder }), Some(REQUEST_TIMEOUT))
        .await
        .unwrap_or(Value::Null);
    let mut fragments = answer.as_array().cloned().unwrap_or_default();
    fragments.reverse();
    let mut messages = Vec::new();
    let mut step = 0.0;
    for fragment in &fragments {
        let turn_id = text(fragment, "turnId").unwrap_or_default();
        let start = started_at(fragment, session.updated_at);
        for item in fragment.get("items").and_then(Value::as_array).cloned().unwrap_or_default() {
            step += 1.0;
            if let Some(message) = history_message(&item, &turn_id, start + step) {
                messages.push(message);
            }
        }
    }
    if messages.len() > IMPORTED_MESSAGE_LIMIT {
        messages.drain(..messages.len() - IMPORTED_MESSAGE_LIMIT);
    }
    messages
}

fn session_title(session: &Summary) -> String {
    let title = [Some(session.title.clone()), session.first_prompt.clone()]
        .into_iter()
        .flatten()
        .find(|title| !title.trim().is_empty())
        .unwrap_or_else(|| {
            iso(session.updated_at)
                .map(|iso| iso.chars().take(16).collect::<String>().replace('T', " "))
                .unwrap_or_else(|| session.session_id.chars().take(8).collect())
        });
    title.chars().take(TITLE_LIMIT).collect()
}

fn adopt(host: &Arc<AgentHost>, agent: &Value, session: &Summary, messages: &[Value]) -> AgentResult<Value> {
    let agent_id = agent.get("id").and_then(Value::as_str).unwrap_or_default();
    let record = crate::threads::tasks::create(host, agent_id, &session_title(session), "user")?;
    let stored = host
        .with_db(|db| -> Result<(), String> {
            let binding = json!({
                "threadId": record.thread_id,
                "provider": CLAUDE,
                "externalSessionId": session.session_id,
                "model": agent.get("model").cloned().unwrap_or(Value::Null),
                "effort": agent.get("reasoningEffort").cloned().unwrap_or(Value::Null),
            });
            crate::ports::database::bind_provider_session(db, &binding).map_err(|error| match error {
                crate::ports::database::DbFailure::Db(error) => error.to_string(),
                crate::ports::database::DbFailure::Text(text) => text,
            })?;
            if !messages.is_empty() {
                let mut input = Map::new();
                input.insert("agentId".into(), json!(agent_id));
                input.insert("threadId".into(), json!(record.thread_id));
                input.insert("activeTurnId".into(), Value::Null);
                input.insert("changedMessages".into(), Value::Array(messages.to_vec()));
                input.insert("eventType".into(), json!(RESUME_HISTORY_EVENT));
                crate::ports::database::persist_conversation_changes(db, &input).map_err(|error| error.to_string())?;
            }
            Ok(())
        })
        .and_then(|result| result.map_err(AgentError::new));
    if let Err(error) = stored {
        let _ = crate::threads::tasks::delete(host, &record);
        return Err(error);
    }
    crate::threads::tasks::changed(host, agent_id)?;
    let task = crate::threads::tasks::public_task(host, &record)?;
    Ok(json!({ "task": task, "importedMessages": messages.len() }))
}

pub async fn resume(host: &Arc<AgentHost>, input: &Value) -> AgentResult<Value> {
    let agent_id = text(input, "agentId").unwrap_or_default();
    let session_id = text(input, "sessionId").unwrap_or_default();
    let (agent, client, folder) = claude_agent(host, &agent_id)?;
    if chats_of_sessions(host, &agent_id)?.contains_key(&session_id) {
        return Err(AgentError::text("error.slash.sessionInUse"));
    }
    let bound = host
        .with_db(|db| codebot_db::thread_misc::ProviderSessions::new(db).ids(Some(&session_id)))?
        .map_err(|error| AgentError::new(error.to_string()))?;
    if !bound.is_empty() {
        return Err(AgentError::text("error.slash.sessionInUse"));
    }
    let session = sessions(&client, &folder, SEARCH_LIMIT)
        .await?
        .into_iter()
        .find(|candidate| candidate.session_id == session_id)
        .ok_or_else(|| AgentError::text("error.slash.sessionNotFound"))?;
    let messages = history(&client, &folder, &session).await;
    adopt(host, &agent, &session, &messages)
}
