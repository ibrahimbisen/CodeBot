//! `ProjectStore` (src/backend/projects/project-store.ts): the rows of `cb_projects` and `cb_project_chats`, written
//! through `codebot_db::projects` (event, projection row and command receipt in one transaction).
use crate::contracts::{
    is_additional_folders, is_avatar_color, is_project_access_level, is_project_agent_workspaces, is_project_runtime,
    is_project_summary, limits, project_limits,
};
use crate::db::{Database, optional_string, required_number, required_string};
use crate::fail::{Failure, Outcome};
use crate::js;
use crate::text::text as source_text;
use serde_json::{Map, Value, json};

/// `ProjectChatSettings`.
#[derive(Debug, Clone, PartialEq)]
pub struct ChatSettings {
    pub thread_id: String,
    pub runtime: Value,
    pub archived: bool,
    pub pinned: bool,
    pub unseen_outcome: Option<String>,
}

impl ChatSettings {
    fn empty(thread_id: &str) -> Self {
        Self { thread_id: thread_id.to_owned(), runtime: Value::Null, archived: false, pinned: false, unseen_outcome: None }
    }
}

/// A `ProjectChatSettingsChange`: the fields in the order the caller gave them (the order of the stored payload).
#[derive(Debug, Clone, Default)]
pub struct ChatChange(pub Vec<(&'static str, Value)>);

impl ChatChange {
    pub fn runtime(runtime: Value) -> Self {
        Self(vec![("runtime", runtime)])
    }
    pub fn archived(archived: bool) -> Self {
        Self(vec![("archived", Value::Bool(archived))])
    }
    pub fn pinned(pinned: bool) -> Self {
        Self(vec![("pinned", Value::Bool(pinned))])
    }
    pub fn unseen(outcome: Option<&str>) -> Self {
        Self(vec![("unseenOutcome", outcome.map_or(Value::Null, |o| Value::String(o.to_owned())))])
    }
}

pub struct ProjectStore {
    db: Database,
}

fn new_id() -> String {
    uuid::Uuid::new_v4().to_string()
}

impl ProjectStore {
    pub fn new(db: Database) -> Self {
        Self { db }
    }

    fn catalogue(&self, op: &str, args: Vec<Value>) -> Outcome<Value> {
        self.db.run(|db| {
            codebot_db::projects::call(db, "q", &json!({ "op": op, "args": args })).map_err(Failure::from)
        })
    }

    fn rows(&self, op: &str, args: Vec<Value>) -> Outcome<Vec<Value>> {
        match self.catalogue(op, args)? {
            Value::Array(rows) => Ok(rows),
            Value::Null => Ok(Vec::new()),
            other => Ok(vec![other]),
        }
    }

    fn row(&self, op: &str, args: Vec<Value>) -> Outcome<Option<Value>> {
        let found = self.catalogue(op, args)?;
        Ok(match found {
            Value::Array(mut rows) => (!rows.is_empty()).then(|| rows.swap_remove(0)),
            Value::Null => None,
            row => Some(row),
        })
    }

    fn write(&self, op: &str, input: &Value) -> Outcome<Value> {
        self.db.run(|db| codebot_db::projects::call(db, op, input).map_err(Failure::from))
    }

    pub fn list(&self) -> Outcome<Vec<Value>> {
        self.rows("list", Vec::new())?.iter().map(decode_project).collect()
    }

    pub fn get(&self, project_id: &str) -> Outcome<Option<Value>> {
        self.row("get", vec![json!(project_id)])?.as_ref().map(decode_project).transpose()
    }

    pub fn count(&self) -> Outcome<f64> {
        Ok(match self.row("count", Vec::new())? {
            Some(row) => required_number(&row, "count")?,
            None => 0.0,
        })
    }

    /// `createdBy(operationId)`.
    pub fn created_by(&self, operation_id: &str) -> Outcome<Option<Value>> {
        let command = create_command_id(operation_id);
        let result = self.db.run(|db| db.command_result(&command).map_err(Failure::from))?;
        match result.as_ref().and_then(|r| r.get("projectId")).and_then(Value::as_str) {
            Some(project_id) if result.as_ref().is_some_and(Value::is_object) => self.get(project_id),
            _ => Ok(None),
        }
    }

    pub fn create(&self, project: &Value, operation_id: Option<&str>) -> Outcome<Value> {
        if !is_project_summary(project) {
            return Err(Failure::text("Invalid project record."));
        }
        let id = project["id"].as_str().unwrap_or_default();
        let command = operation_id.map_or_else(|| format!("project-created:{id}"), create_command_id);
        let stored = self.write(
            "create",
            &json!({
                "commandId": command,
                "payloadJson": js::stringify(&json!({ "project": project })),
                "occurredAt": project["createdAt"],
                "project": project_row(project),
            }),
        )?;
        let Some(stored_id) = stored.get("projectId").and_then(Value::as_str) else {
            return Err(Failure::text("Invalid project create result."));
        };
        self.require(stored_id)
    }

    /// `update(projectId, change, eventType)`: `change` keeps the caller's key order (the stored payload).
    pub fn update(&self, project_id: &str, change: &Map<String, Value>, event_type: &str) -> Outcome<Value> {
        let current = self.require(project_id)?;
        let mut next = current.as_object().cloned().unwrap_or_default();
        for (key, value) in change {
            next.insert(key.clone(), value.clone());
        }
        next.insert("updatedAt".into(), json!(js::iso(js::now_ms())));
        let next = Value::Object(next);
        if !is_project_summary(&next) {
            return Err(Failure::text("Invalid project record."));
        }
        self.write(
            "update",
            &json!({
                "commandId": format!("{event_type}:{project_id}:{}", new_id()),
                "projectId": project_id,
                "eventType": event_type,
                "payloadJson": js::stringify(&json!({ "change": change })),
                "occurredAt": next["updatedAt"],
                "project": project_row(&next),
            }),
        )?;
        self.require(project_id)
    }

    pub fn delete(&self, project_id: &str) -> Outcome<()> {
        if self.get(project_id)?.is_none() {
            return Ok(());
        }
        self.write(
            "delete",
            &json!({
                "commandId": format!("project-deleted:{project_id}:{}", new_id()),
                "projectId": project_id,
                "payloadJson": js::stringify(&json!({ "projectId": project_id })),
            }),
        )?;
        Ok(())
    }

    pub fn chat(&self, thread_id: &str) -> Outcome<ChatSettings> {
        match self.row("chat", vec![json!(thread_id)])? {
            Some(row) => decode_chat(&row),
            None => Ok(ChatSettings::empty(thread_id)),
        }
    }

    pub fn set_chat(&self, thread_id: &str, change: &ChatChange) -> Outcome<ChatSettings> {
        let current = self.chat(thread_id)?;
        let mut next = current.clone();
        for (key, value) in &change.0 {
            match *key {
                "runtime" => next.runtime = value.clone(),
                "archived" => next.archived = value.as_bool().unwrap_or(false),
                "pinned" => next.pinned = value.as_bool().unwrap_or(false),
                _ => next.unseen_outcome = value.as_str().map(str::to_owned),
            }
        }
        if same_chat_settings(&current, &next) {
            return Ok(current);
        }
        let now = js::iso(js::now_ms());
        let change_json: Map<String, Value> = change.0.iter().map(|(k, v)| ((*k).to_owned(), v.clone())).collect();
        self.write(
            "setChat",
            &json!({
                "commandId": format!("project-chat-changed:{thread_id}:{}", new_id()),
                "threadId": thread_id,
                "payloadJson": js::stringify(&json!({ "change": change_json })),
                "occurredAt": now,
                "now": now,
                "runtimeJson": if next.runtime.is_null() { Value::Null } else { json!(js::stringify(&next.runtime)) },
                "archived": next.archived,
                "pinned": next.pinned,
                "unseenOutcome": next.unseen_outcome,
            }),
        )?;
        Ok(next)
    }

    pub fn forget_chats(&self, thread_ids: &[String]) -> Outcome<()> {
        if thread_ids.is_empty() {
            return Ok(());
        }
        self.write(
            "forgetChats",
            &json!({
                "commandId": format!("project-chats-forgotten:{}", new_id()),
                "threadIds": thread_ids,
                "payloadJson": js::stringify(&json!({ "threadIds": thread_ids })),
            }),
        )?;
        Ok(())
    }

    pub fn chats_without_thread(&self) -> Outcome<Vec<String>> {
        self.rows("chatsWithoutThread", Vec::new())?.iter().map(|row| required_string(row, "thread_id")).collect()
    }

    fn require(&self, project_id: &str) -> Outcome<Value> {
        self.get(project_id)?.ok_or_else(|| Failure::text(source_text("error.project.notFound")))
    }
}

fn create_command_id(operation_id: &str) -> String {
    format!("project-create:{operation_id}")
}

/// `projectRow`: the row as the text columns the SQL binds.
fn project_row(project: &Value) -> Value {
    let workspaces = project.get("agentWorkspaces").cloned().unwrap_or_else(|| json!({}));
    json!({
        "id": project["id"],
        "name": project["name"],
        "color": project["color"],
        "mainFolder": project["mainFolder"],
        "additionalFoldersJson": js::stringify(&project["additionalFolders"]),
        "accessLevel": project["accessLevel"],
        "defaultRuntimeJson": if project["defaultRuntime"].is_null() { Value::Null } else { json!(js::stringify(&project["defaultRuntime"])) },
        "replyRule": project["replyRule"],
        "instructions": project["instructions"],
        "agentIdsJson": js::stringify(&project["agentIds"]),
        "agentWorkspacesJson": js::stringify(&workspaces),
        "ownerId": project["ownerId"],
        "createdAt": project["createdAt"],
        "updatedAt": project["updatedAt"],
        "archivedAt": project["archivedAt"],
    })
}

fn same_chat_settings(left: &ChatSettings, right: &ChatSettings) -> bool {
    left.archived == right.archived
        && left.pinned == right.pinned
        && left.unseen_outcome == right.unseen_outcome
        && js::stringify(&left.runtime) == js::stringify(&right.runtime)
}

/// `parsedColumn`: the JSON of a text column when the guard accepts it.
fn parsed_column(row: &Value, key: &str, guard: fn(&Value) -> bool) -> Outcome<Option<Value>> {
    let Some(text) = optional_string(row, key)? else { return Ok(None) };
    Ok(codebot_db::line_json::parse_stored(&text).ok().filter(guard))
}

fn is_identifier_list(value: &Value) -> bool {
    value.as_array().is_some_and(|ids| {
        ids.len() <= project_limits::AGENTS
            && ids.iter().all(|id| id.as_str().is_some_and(|id| !id.is_empty() && js::len(id) <= limits::IDENTIFIER))
    })
}

/// `decodeProject`.
pub fn decode_project(row: &Value) -> Outcome<Value> {
    let color = optional_string(row, "color")?;
    let access_level = required_string(row, "access_level")?;
    if !is_project_access_level(&json!(access_level)) {
        return Err(Failure::text(format!("Unknown project access level: {access_level}")));
    }
    let color = color.map(Value::String).filter(is_avatar_color).unwrap_or(Value::Null);
    Ok(json!({
        "id": required_string(row, "project_id")?,
        "name": required_string(row, "name")?,
        "color": color,
        "mainFolder": required_string(row, "main_folder")?,
        "additionalFolders": parsed_column(row, "additional_folders_json", is_additional_folders)?.unwrap_or_else(|| json!([])),
        "accessLevel": access_level,
        "defaultRuntime": parsed_column(row, "default_runtime_json", is_project_runtime)?.unwrap_or(Value::Null),
        "replyRule": optional_string(row, "reply_rule")?,
        "instructions": required_string(row, "instructions")?,
        "agentIds": parsed_column(row, "agent_ids_json", is_identifier_list)?.unwrap_or_else(|| json!([])),
        "agentWorkspaces": parsed_column(row, "agent_workspaces_json", is_project_agent_workspaces)?.unwrap_or_else(|| json!({})),
        "ownerId": optional_string(row, "owner_id")?,
        "createdAt": required_string(row, "created_at")?,
        "updatedAt": required_string(row, "updated_at")?,
        "archivedAt": optional_string(row, "archived_at")?,
    }))
}

/// `decodeProjectChatSettings`.
pub fn decode_chat_settings(row: &Value, thread_id: &str) -> Outcome<ChatSettings> {
    let unseen = optional_string(row, "unseen_outcome")?;
    Ok(ChatSettings {
        thread_id: thread_id.to_owned(),
        runtime: parsed_column(row, "runtime_json", is_project_runtime)?.unwrap_or(Value::Null),
        archived: row.get("user_archived").and_then(Value::as_f64) == Some(1.0),
        pinned: row.get("pinned").and_then(Value::as_f64) == Some(1.0),
        unseen_outcome: unseen.filter(|u| u == "completed" || u == "failed"),
    })
}

fn decode_chat(row: &Value) -> Outcome<ChatSettings> {
    decode_chat_settings(row, &required_string(row, "thread_id")?)
}
