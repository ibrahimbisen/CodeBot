use codebot_agent_host::error::AgentError;
use codebot_app_services::RemoteRequestInit;
use serde_json::{Map, Value, json};
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};

use super::agents::wait;
use super::fail::{Failure, Outcome};
use super::remote::Remote;

mod capability {
    pub const GROUP_CHAT: &str = "group-chat-v1";
    pub const CHAT_INVITES: &str = "chat-email-invites-v1";
    pub const CHAT_GUESTS: &str = "chat-guests-v1";
    pub const CHAT_INVITATIONS: &str = "chat-invitations-v1";
    pub const CHAT_GUEST_VIEW: &str = "chat-guest-view-v1";
    pub const AGENT_TASKS: &str = "agent-tasks-v1";
    pub const THREAD_FILES: &str = "agent-thread-files-v1";
    pub const THREAD_REPLIES: &str = "agent-thread-replies-v1";
    pub const THREAD_BRANCHES: &str = "agent-thread-branches-v1";
    pub const THREAD_REQUESTS: &str = "agent-thread-requests-v1";
    pub const THREAD_QUEUE: &str = "agent-thread-queue-v1";
    pub const ARCHIVED_THREADS: &str = "agent-archived-threads-v1";
    pub const THREAD_PAGES: &str = "agent-thread-pages-v1";
    pub const MESSAGE_PINS: &str = "message-pins-v1";
    pub const QUEUE_TASK: &str = "agent-queue-task-v1";
    pub const ACTIVE_QUEUES: &str = "agent-active-queues-v1";
    pub const FILE_SEARCH: &str = "conversation-file-search-v1";
    pub const THREAD_MESSAGE_SEARCH: &str = "thread-message-search-v1";
    pub const MODEL_SOURCE: &str = "provider-model-source-v1";
    pub const AGENT_SPEED: &str = "agent-speed-v1";
    pub const AGENT_FAST_MODE: &str = "agent-fast-mode-v1";
    pub const MODEL_VISIBILITY: &str = "model-visibility-v1";
    pub const MODEL_STEERING: &str = "model-steering-v1";
    pub const MODEL_VISIBILITY_KEPT: &str = "model-visibility-kept-v1";
    pub const AGENT_COLORS: &str = "agent-colors-v1";
    pub const CHAT_COLORS: &str = "chat-colors-v1";
    pub const PENDING_RUNTIME: &str = "agent-pending-runtime-v1";
    pub const USAGE_LIMIT: &str = "agent-usage-limit-v1";
    pub const PROVIDER_ACCOUNTS: &str = "provider-accounts-v1";
    pub const CREATE_OPERATION: &str = "agent-create-operation-v1";
    pub const FEEDBACK_WITHDRAW: &str = "feedback-withdraw-v1";
    pub const CHAT_COMMANDS: &str = "chat-commands-v1";
    pub const INSTALLED_SKILLS: &str = "installed-skills";
    pub const MODEL_SCOPED_USAGE: &str = "model-scoped-usage";
    pub const USAGE_CREDITS: &str = "usage-credits-v1";
    pub const AGENT_ANALYTICS: &str = "agent-analytics";
    pub const HOST_ANALYTICS: &str = "host-analytics";
    pub const SESSION_SETTINGS: &str = "agent-session-settings-v1";
    pub const SIDE_QUESTION: &str = "side-question-v1";
    pub const SIDE_QUESTION_THREADS: &str = "side-question-threads-v1";
    pub const AGENT_CHECKER: &str = "agent-checker-v1";
    pub const CHAT_REWIND: &str = "chat-rewind-v1";
    pub const BACKGROUND_STOP: &str = "agent-background-stop-v1";
    pub const SKILL_LEARNING: &str = "skill-learning-v1";
    pub const CHANNEL_DELETE: &str = "channel-delete-v1";
    pub const MESSAGE_DELETE: &str = "message-delete-v1";
    pub const CHAT_HISTORY: &str = "chat-history-v1";
    pub const CHANNEL_COMPACT_AVAILABILITY: &str = "channel-compact-availability-v1";
    pub const CHANNEL_PICTURE: &str = "channel-picture-v1";
}

mod route {
    pub const AGENTS: &str = "/v1/agents";
    pub const STATUS: &str = "/v1/agents/status";
    pub const MODELS: &str = "/v1/agents/models";
    pub const USAGE: &str = "/v1/agents/usage";
    pub const CONVERSATION_READS: &str = "/v1/agents/conversation-reads";
    pub const GENERATE_PROFILE: &str = "/v1/agents/profile/generate";
    pub const SAVE_PROFILE: &str = "/v1/agents/profile/save";
    pub const ANALYTICS: &str = "/v1/analytics";
    pub const MESSAGE_SEARCH: &str = "/v1/messages/search";
    pub const THREAD_MESSAGE_SEARCH: &str = "/v1/messages/search-threads";
    pub const FILE_SEARCH: &str = "/v1/conversation-files/search";
    pub const MODEL_SOURCES: &str = "/v1/providers/model-sources";
    pub const SPEED_MODELS: &str = "/v1/agent-speed/models";
    pub const FAST_MODE_MODELS: &str = "/v1/agent-fast-mode/models";
    pub const MODEL_LISTING: &str = "/v1/model-visibility/listing";
    pub const MODEL_STEERING: &str = "/v1/model-steering/list";
    pub const MODEL_KEPT: &str = "/v1/model-visibility/kept";
    pub const AGENT_COLORS: &str = "/v1/agent-colors";
    pub const AGENT_COLORS_SET: &str = "/v1/agent-colors/set";
    pub const CHAT_COLORS: &str = "/v1/chat-colors";
    pub const CHAT_COLORS_SET: &str = "/v1/chat-colors/set";
    pub const PENDING_RUNTIME_UPDATE: &str = "/v1/agent-pending-runtime/update";
    pub const USAGE_LIMIT_SWITCH: &str = "/v1/agent-usage-limit/switch";
    pub const PROVIDER_ACCOUNT_AGENT: &str = "/v1/admin/providers/accounts/agent";
    pub const ACTIVE_QUEUES: &str = "/v1/agent-active-queues/list";
    pub const TASKS_LIST: &str = "/v1/agent-tasks/list";
    pub const TASKS_READ: &str = "/v1/agent-tasks/read";
    pub const TASKS_START: &str = "/v1/agent-tasks/start";
    pub const TASKS_SEND: &str = "/v1/agent-tasks/send";
    pub const TASKS_FROM_QUEUE: &str = "/v1/agent-tasks/from-queued-message";
    pub const THREADS_START_FILES: &str = "/v1/agent-threads/start-with-files";
    pub const THREADS_SEND_FILES: &str = "/v1/agent-threads/send-with-files";
    pub const THREADS_SEND_REPLY: &str = "/v1/agent-threads/send-reply";
    pub const THREADS_BRANCH: &str = "/v1/agent-threads/branch";
    pub const THREADS_BRANCHES: &str = "/v1/agent-threads/branches";
    pub const THREAD_REQUESTS: &str = "/v1/agent-thread-requests/list";
    pub const THREAD_QUEUE: &str = "/v1/agent-thread-queue/list";
    pub const THREADS_ARCHIVED: &str = "/v1/agent-threads/list-archived";
    pub const THREADS_READ_OLDER: &str = "/v1/agent-threads/read-older";
    pub const PINS_READ_THREAD: &str = "/v1/message-pins/read-thread";
    pub const FEEDBACK_WITHDRAW: &str = "/v1/feedback/withdraw";
    pub const USAGE_CREDITS: &str = "/v1/usage-credits/list";
    pub const SESSION_SETTINGS_READ: &str = "/v1/admin/agents/session-settings";
    pub const SESSION_SETTINGS_SET: &str = "/v1/admin/agents/session-settings/set";
    pub const SESSION_SETTINGS_RESET: &str = "/v1/admin/agents/session-settings/reset";
    pub const SIDE_QUESTION: &str = "/v1/side-questions/ask";
    pub const CHAT_REWIND_READ: &str = "/v1/chat-rewind/read";
    pub const CHAT_REWIND_RUN: &str = "/v1/chat-rewind/run";
    pub const CHAT_REWIND_UNDO: &str = "/v1/chat-rewind/undo";
    pub const BACKGROUND_STOP: &str = "/v1/agent-background/stop";
    pub const CHECKERS_LIST: &str = "/v1/agent-checkers/list";
    pub const CHECKERS_START: &str = "/v1/agent-checkers/start";
    pub const CHECKERS_CONTROL: &str = "/v1/agent-checkers/control";
    pub const SKILL_LEARNING_SAVE: &str = "/v1/skill-suggestions/save";
    pub const CHANNELS_LIST: &str = "/v1/channels";
    pub const CHANNELS_READ: &str = "/v1/channels/read";
    pub const CHANNELS_COMMAND: &str = "/v1/channels/commands";
    pub const CHANNELS_DELETE: &str = "/v1/channels/delete";
    pub const CHANNELS_MESSAGE_DELETE: &str = "/v1/channels/messages/delete";
    pub const CHANNELS_CONTEXT_CLEAR: &str = "/v1/channels/context/clear";
    pub const CHANNELS_CONTEXT_COMPACT: &str = "/v1/channels/context/compact";
    pub const CHANNELS_HISTORY_DELETE: &str = "/v1/channels/history/delete";
    pub const CHANNELS_COMPACT_AVAILABILITY: &str = "/v1/channels/context/compact-availability";
    pub const CHANNELS_PEOPLE_SET: &str = "/v1/channels/people/set";
    pub const CHANNELS_TYPING: &str = "/v1/channels/typing";
    pub const CHANNELS_PEOPLE_INVITES: &str = "/v1/channels/people/invites";
    pub const CHANNELS_GUESTS: &str = "/v1/channels/guests";
    pub const CHANNELS_INVITATIONS: &str = "/v1/channels/invitations";
    pub const TEAM_GUESTS: &str = "/v1/team/guests";
    pub const CHANNELS_GUEST_VIEW: &str = "/v1/channels/guest-view";

    pub fn agent(agent_id: &str, rest: &str) -> String {
        format!("/v1/agents/{}{rest}", codebot_servers::urls::encode_uri_component(agent_id))
    }
}

mod texts {
    pub const THREAD_REMOTE_UNSUPPORTED: &str = "Threads are only available for agents on this computer.";
    pub const AGENT_NOT_FOUND: &str = "Agent not found.";
}

fn text(key: &str) -> String {
    codebot_agent_host::texts::text(key).to_string()
}

fn failure(error: AgentError) -> Failure {
    Failure { message: error.message, reference: error.reference, invalid: error.invalid_params }
}

fn checked<T>(decode: impl FnOnce(&Value) -> Result<T, AgentError>, payload: &Value) -> Outcome<T> {
    decode(payload).map_err(failure)
}

type Decoded = Result<Value, String>;

fn any(value: &Value) -> Decoded {
    Ok(value.clone())
}

fn object(value: &Value) -> Decoded {
    if value.is_object() { Ok(value.clone()) } else { Err("Invalid remote answer.".to_owned()) }
}

fn array(value: &Value) -> Decoded {
    if value.is_array() { Ok(value.clone()) } else { Err("Invalid remote list.".to_owned()) }
}

fn nothing(_: &Value) -> Decoded {
    Ok(Value::Null)
}

fn agent_summary(value: &Value) -> Result<Value, String> {
    let mut record = value.as_object().cloned().ok_or_else(|| "Invalid agent.".to_owned())?;
    record.shift_remove("backupModels");
    record.shift_remove("usageLimitReturn");
    if !record.contains_key("avatarUrl") {
        record.insert("avatarUrl".into(), Value::Null);
    }
    let id_ok = record.get("id").and_then(Value::as_str).is_some_and(|id| !id.is_empty());
    if !id_ok {
        return Err("Invalid agent.".to_owned());
    }
    Ok(Value::Object(record))
}

fn decode_agent(value: &Value) -> Decoded {
    agent_summary(value)
}

fn decode_agents(value: &Value) -> Decoded {
    let list = value.as_array().ok_or_else(|| "Invalid remote agent list.".to_owned())?;
    list.iter().map(agent_summary).collect::<Result<Vec<_>, _>>().map(Value::Array)
}

fn decode_duplicate(value: &Value) -> Decoded {
    let agent = agent_summary(value.get("agent").unwrap_or(&Value::Null))?;
    let layout = value.get("layout").filter(|layout| layout.is_object()).ok_or_else(|| "Invalid layout.".to_owned())?;
    Ok(json!({ "agent": agent, "layout": layout }))
}

fn decode_save_profile(value: &Value) -> Decoded {
    let mut record = value.as_object().cloned().ok_or_else(|| "Invalid profile.".to_owned())?;
    if let Some(agent) = record.get("agent") {
        let agent = agent_summary(agent)?;
        record.insert("agent".into(), agent);
    }
    Ok(Value::Object(record))
}

fn decode_list_models_field(value: &Value) -> Decoded {
    match value.get("models") {
        Some(Value::Array(models)) => Ok(Value::Array(models.clone())),
        _ => Err("Invalid model list.".to_owned()),
    }
}

fn decode_usage_credits(value: &Value) -> Decoded {
    match value.get("accounts") {
        Some(Value::Array(accounts)) => Ok(Value::Array(accounts.clone())),
        _ => Err("Invalid usage credits.".to_owned()),
    }
}

/// `decodeSideQuestionResponse`: only the text, as the window gets it from its own computer.
fn decode_side_question(value: &Value) -> Decoded {
    match value.get("answer") {
        Some(Value::String(answer)) => Ok(json!(answer)),
        _ => Err("Invalid side question answer.".to_owned()),
    }
}

/// Sends or removes the picture of an agent or of a group chat of a joined computer.
fn set_picture(
    remote: &Remote<'_>,
    route: &str,
    params: &[(&str, &str)],
    image: Option<codebot_agent_host::lifecycle::inputs::AvatarImage>,
    decode: codebot_app_services::servers::Decoder,
) -> Outcome<Value> {
    let image = image.map(|image| (image.mime_type, image.bytes));
    let changed = wait(remote.servers.set_picture(remote.server, route, params, image))?;
    decode(&changed).map_err(Failure::text)
}

fn get(remote: &Remote<'_>, path: &str, decode: codebot_app_services::servers::Decoder) -> Outcome<Value> {
    remote.get(path, decode)
}

fn send(remote: &Remote<'_>, method: &str, path: &str, body: Option<Value>, decode: codebot_app_services::servers::Decoder, timeout_ms: Option<u64>) -> Outcome<Value> {
    let init = RemoteRequestInit { method: Some(method.to_owned()), body, timeout_ms };
    Ok(wait(remote.servers.request_decoded(remote.server, path, init, decode))?)
}

fn post_long(remote: &Remote<'_>, path: &str, body: Value, decode: codebot_app_services::servers::Decoder) -> Outcome<Value> {
    send(remote, "POST", path, Some(body), decode, Some(150_000))
}

fn pick(payload: &Value, names: &[&str]) -> Value {
    let mut out = Map::new();
    for name in names {
        if let Some(value) = payload.get(*name).filter(|value| !value.is_null() || *name == "taskId") {
            out.insert((*name).to_owned(), value.clone());
        }
    }
    Value::Object(out)
}

fn defined(payload: &Value, name: &str) -> bool {
    payload.get(name).is_some_and(|value| !value.is_null())
}

fn string_of(payload: &Value, name: &str) -> String {
    payload.get(name).and_then(Value::as_str).unwrap_or_default().to_owned()
}

fn task_refused() -> Failure {
    Failure::text(texts::THREAD_REMOTE_UNSUPPORTED)
}

fn task_request(remote: &Remote<'_>, path: &str, body: Value, decode: codebot_app_services::servers::Decoder) -> Outcome<Value> {
    if !remote.supports(capability::AGENT_TASKS) {
        return Err(task_refused());
    }
    let drafts = body.get("attachmentDraftIds").and_then(Value::as_array).is_some_and(|ids| !ids.is_empty());
    if drafts && !remote.supports(capability::THREAD_FILES) {
        return Err(task_refused());
    }
    if defined(&body, "replyToMessageId") && !remote.supports(capability::THREAD_REPLIES) {
        return Err(task_refused());
    }
    remote.post(path, body, decode)
}

fn local_time_zone() -> String {
    jiff::tz::TimeZone::system().iana_name().unwrap_or("UTC").to_owned()
}

fn keyed(model: &Value) -> String {
    format!("{}\u{0}{}", model.get("provider").and_then(Value::as_str).unwrap_or_default(), model.get("id").and_then(Value::as_str).unwrap_or_default())
}

fn find_keyed<'a>(list: &'a [Value], model: &Value) -> Option<&'a Value> {
    let key = keyed(model);
    list.iter().find(|entry| keyed(entry) == key)
}

fn optional_list(remote: &Remote<'_>, capability: &str, path: &str) -> Vec<Value> {
    if !remote.supports(capability) {
        return Vec::new();
    }
    remote.post(path, json!({}), decode_list_models_field).ok().and_then(|value| value.as_array().cloned()).unwrap_or_default()
}

fn list_models(remote: &Remote<'_>) -> Outcome<Value> {
    let models = get(remote, route::MODELS, array)?;
    let fast_route = if remote.supports(capability::AGENT_SPEED) {
        Some(route::SPEED_MODELS)
    } else if remote.supports(capability::AGENT_FAST_MODE) {
        Some(route::FAST_MODE_MODELS)
    } else {
        None
    };
    let fast = match fast_route {
        Some(path) => remote.post(path, json!({}), decode_list_models_field).ok().and_then(|value| value.as_array().cloned()).unwrap_or_default(),
        None => Vec::new(),
    };
    let listings = optional_list(remote, capability::MODEL_VISIBILITY, route::MODEL_LISTING);
    let steering = optional_list(remote, capability::MODEL_STEERING, route::MODEL_STEERING);
    let kept = optional_list(remote, capability::MODEL_VISIBILITY_KEPT, route::MODEL_KEPT);
    let merged: Vec<Value> = models
        .as_array()
        .into_iter()
        .flatten()
        .map(|model| {
            let mut record = model.as_object().cloned().unwrap_or_default();
            if let Some(tier) = find_keyed(&fast, model) {
                record.insert("fastServiceTier".into(), tier.get("fastServiceTier").cloned().unwrap_or(Value::Null));
                if let Some(ultra) = tier.get("ultrafastServiceTier").filter(|ultra| !ultra.is_null()) {
                    record.insert("ultrafastServiceTier".into(), ultra.clone());
                }
            }
            if let Some(listing) = find_keyed(&listings, model).and_then(|entry| entry.get("listing")) {
                record.insert("listing".into(), listing.clone());
            }
            if find_keyed(&kept, model).is_some() {
                record.insert("listing".into(), json!("kept"));
            }
            if find_keyed(&steering, model).is_some() {
                record.insert("steersTurns".into(), json!(true));
            }
            Value::Object(record)
        })
        .collect();
    Ok(Value::Array(merged))
}

fn get_status(remote: &Remote<'_>) -> Outcome<Value> {
    let mut status = get(remote, route::STATUS, object)?;
    if !remote.supports(capability::MODEL_SOURCE) {
        return Ok(status);
    }
    let sources = remote.post(route::MODEL_SOURCES, json!({}), any).ok();
    let sources: Vec<Value> = sources
        .as_ref()
        .and_then(|value| value.get("sources").or(Some(value)))
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    if sources.is_empty() {
        return Ok(status);
    }
    if let Some(providers) = status.get_mut("providers").and_then(Value::as_array_mut) {
        for row in providers.iter_mut() {
            let id = row.get("id").and_then(Value::as_str).unwrap_or_default().to_owned();
            if let Some(entry) = sources.iter().find(|entry| entry.get("provider").and_then(Value::as_str) == Some(id.as_str()))
                && let Some(source) = entry.get("source")
                && let Some(fields) = row.as_object_mut()
            {
                fields.insert("modelSource".into(), source.clone());
            }
        }
    }
    Ok(status)
}

fn color_lists(remote: &Remote<'_>) -> (Option<Vec<Value>>, Option<Vec<Value>>) {
    let read = |capability: &str, path: &str| -> Option<Vec<Value>> {
        if !remote.supports(capability) {
            return None;
        }
        remote.post(path, json!({}), object).ok().and_then(|value| value.get("agents").and_then(Value::as_array).cloned())
    };
    (read(capability::AGENT_COLORS, route::AGENT_COLORS), read(capability::CHAT_COLORS, route::CHAT_COLORS))
}

fn color_for<'a>(colors: &'a [Value], agent_id: &str) -> Option<&'a Value> {
    colors
        .iter()
        .rev()
        .find(|entry| entry.get("agentId").and_then(Value::as_str) == Some(agent_id))
        .and_then(|entry| entry.get("color"))
        .filter(|color| !color.is_null())
}

fn with_colors(agents: Value, colors: &(Option<Vec<Value>>, Option<Vec<Value>>)) -> Value {
    let Value::Array(list) = agents else { return agents };
    Value::Array(
        list.into_iter()
            .map(|agent| {
                let id = agent.get("id").and_then(Value::as_str).unwrap_or_default().to_owned();
                let mut record = agent.as_object().cloned().unwrap_or_default();
                if let Some(avatar) = &colors.0 {
                    record.shift_remove("avatarColor");
                    if let Some(color) = color_for(avatar, &id) {
                        record.insert("avatarColor".into(), color.clone());
                    }
                }
                if let Some(chat) = &colors.1 {
                    record.shift_remove("chatColor");
                    if let Some(color) = color_for(chat, &id) {
                        record.insert("chatColor".into(), color.clone());
                    }
                }
                Value::Object(record)
            })
            .collect(),
    )
}

fn list_agents(remote: &Remote<'_>) -> Outcome<Value> {
    let agents = get(remote, route::AGENTS, decode_agents)?;
    Ok(with_colors(agents, &color_lists(remote)))
}

fn one_agent(remote: &Remote<'_>, agent_id: &str) -> Outcome<Value> {
    let agents = list_agents(remote)?;
    agents
        .as_array()
        .and_then(|list| list.iter().find(|agent| agent.get("id").and_then(Value::as_str) == Some(agent_id)).cloned())
        .ok_or_else(|| Failure::text(texts::AGENT_NOT_FOUND))
}

fn colored(remote: &Remote<'_>, agent: Value) -> Value {
    with_colors(Value::Array(vec![agent]), &color_lists(remote)).as_array().and_then(|list| list.first().cloned()).unwrap_or(Value::Null)
}

const LOCAL_ONLY_UPDATES: &[(&str, &str)] = &[
    ("access", "error.agent.accessLocalOnly"),
    ("computerUse", "error.agent.computerUseLocalOnly"),
    ("allowAutomation", "error.agent.automationLocalOnly"),
    ("allowNewChat", "error.agent.newChatLocalOnly"),
    ("quickAcknowledgement", "error.agent.quickAcknowledgementLocalOnly"),
    ("fastMode", "error.agent.settingsLocalOnly"),
    ("ultrafast", "error.agent.settingsLocalOnly"),
    ("memory", "error.agent.settingsLocalOnly"),
    ("busyMessageMode", "error.agent.busyMessageModeLocalOnly"),
    ("taskLimit", "error.agent.taskLimitLocalOnly"),
    ("backupModels", "error.agent.backupModelsLocalOnly"),
];

const USAGE_LIMIT_MOVE_FIELDS: &[&str] = &["agentId", "provider", "model", "reasoningEffort", "providerAccountId", "leaveUsageLimit"];
const RUNTIME_CHANGE_FIELDS: &[&str] = &["agentId", "provider", "model", "reasoningEffort", "providerAccountId"];
const DEFAULT_PROVIDER_ACCOUNT_ID: &str = "default";

fn with_account(agent: Value, account: Option<&Value>) -> Value {
    match account.and_then(Value::as_str).filter(|id| *id != DEFAULT_PROVIDER_ACCOUNT_ID) {
        Some(id) => {
            let mut record = agent.as_object().cloned().unwrap_or_default();
            record.insert("providerAccountId".into(), json!(id));
            Value::Object(record)
        }
        None => agent,
    }
}

fn update_agent(remote: &Remote<'_>, payload: &Value) -> Outcome<Value> {
    checked(codebot_agent_host::lifecycle::inputs::parse_update_agent, payload)?;
    let input = payload.as_object().cloned().unwrap_or_default();
    let set: Vec<(&String, &Value)> = input.iter().filter(|(_, value)| !value.is_null() || false).collect();
    for (field, key) in LOCAL_ONLY_UPDATES {
        if input.contains_key(*field) {
            return Err(Failure::text(text(key)));
        }
    }
    let agent_id = string_of(payload, "agentId");
    if input.contains_key("leaveUsageLimit") {
        let allowed = input.get("leaveUsageLimit") == Some(&json!(true))
            && ["provider", "model", "reasoningEffort"].iter().all(|field| input.contains_key(*field))
            && remote.supports(capability::USAGE_LIMIT)
            && set.iter().all(|(key, _)| USAGE_LIMIT_MOVE_FIELDS.contains(&key.as_str()));
        if !allowed {
            return Err(Failure::text(text("error.team.usageLimitUnsupported")));
        }
        let mut body = pick(payload, &["agentId", "provider", "model", "reasoningEffort"]);
        if let Some(account) = input.get("providerAccountId").and_then(Value::as_str).filter(|id| !id.is_empty()) {
            body["providerAccountId"] = json!(account);
        }
        remote.post(route::USAGE_LIMIT_SWITCH, body, nothing)?;
        let moved = one_agent(remote, &agent_id)?;
        return Ok(with_account(moved, input.get("providerAccountId")));
    }
    let runtime_only = set.len() >= 2 && set.iter().all(|(key, _)| RUNTIME_CHANGE_FIELDS.contains(&key.as_str()));
    if runtime_only && remote.supports(capability::PENDING_RUNTIME) {
        let mut body = pick(payload, &["agentId", "provider", "model", "reasoningEffort"]);
        if input.contains_key("providerAccountId") {
            body["providerAccountId"] = input
                .get("providerAccountId")
                .filter(|value| !value.is_null())
                .cloned()
                .unwrap_or(json!(DEFAULT_PROVIDER_ACCOUNT_ID));
        }
        remote.post(route::PENDING_RUNTIME_UPDATE, body, nothing)?;
        let changed = one_agent(remote, &agent_id)?;
        if changed.get("pendingRuntime").is_some_and(|pending| !pending.is_null()) {
            return Ok(changed);
        }
        return Ok(with_account(changed, input.get("providerAccountId")));
    }
    let account = input.get("providerAccountId").cloned();
    if account.is_some() && !remote.supports(capability::PROVIDER_ACCOUNTS) {
        return Err(Failure::text(text("error.team.providersUnsupported")));
    }
    let chat_color = input.get("chatColor").cloned();
    let avatar_color = input.get("avatarColor").cloned();
    let chat_colors = remote.supports(capability::CHAT_COLORS);
    let only_chat_color = set.iter().all(|(key, _)| key.as_str() == "agentId" || key.as_str() == "chatColor");
    if chat_color.is_some() && !chat_colors && only_chat_color {
        return Err(Failure::text(text("error.team.chatColorsUnsupported")));
    }
    if chat_colors && let Some(color) = &chat_color {
        remote.post(route::CHAT_COLORS_SET, json!({ "agentId": agent_id, "color": color }), any)?;
    }
    let avatar_colors = remote.supports(capability::AGENT_COLORS);
    let mut update = input.clone();
    for field in ["providerAccountId", "avatarColor", "chatColor"] {
        update.shift_remove(field);
    }
    if avatar_colors && avatar_color.as_ref().is_some_and(|color| !color.is_null()) {
        update.shift_remove("avatarHue");
    }
    if avatar_colors && let Some(color) = &avatar_color {
        remote.post(route::AGENT_COLORS_SET, json!({ "agentId": agent_id, "color": color }), any)?;
    }
    let colour_routed = (chat_colors && chat_color.is_some()) || (avatar_colors && avatar_color.is_some());
    let profile_changed = !colour_routed || update.iter().any(|(key, value)| key != "agentId" && !value.is_null());
    let patched = if profile_changed {
        let agent = send(remote, "PATCH", &route::agent(&agent_id, ""), Some(Value::Object(update)), decode_agent, None)?;
        colored(remote, agent)
    } else {
        one_agent(remote, &agent_id)?
    };
    let Some(account) = account else { return Ok(patched) };
    remote.post(route::PROVIDER_ACCOUNT_AGENT, json!({ "agentId": agent_id, "accountId": account }), nothing)?;
    Ok(with_account(patched, Some(&account)))
}

/// `RETRY_WINDOW_MS` of `packages/team-client/src/retry-operation-id.ts`.
const RETRY_WINDOW: Duration = Duration::from_secs(600);

/// `#duplicateIds`: the agent, the operation id and the time of the last duplication whose answer did not come.
static UNANSWERED_DUPLICATE: Mutex<Option<(String, String, Instant)>> = Mutex::new(None);

/// `duplicateAgent(agentId, serverId)`: a request without an answer keeps its operation id, so that the next try gets
/// the copy that the server may have made.
fn duplicate_agent(remote: &Remote<'_>, agent_id: &str) -> Outcome<Value> {
    let unanswered = || UNANSWERED_DUPLICATE.lock().unwrap_or_else(PoisonError::into_inner);
    let key = format!("{}/{agent_id}", remote.server);
    let retry = unanswered().take().filter(|(failed, _, at)| *failed == key && at.elapsed() < RETRY_WINDOW);
    let id = retry.map_or_else(|| uuid::Uuid::new_v4().to_string(), |(_, id, _)| id);
    let body = json!({ "operationId": id });
    let answer = send(remote, "POST", &route::agent(agent_id, "/duplicate"), Some(body), decode_duplicate, Some(120_000));
    let refused = |failure: &Failure| failure.reference.as_deref().is_some_and(|reference| reference.starts_with("http/4"));
    if answer.as_ref().is_err_and(|failure| !refused(failure)) {
        *unanswered() = Some((key, id, Instant::now()));
    }
    let mut copy = answer?;
    copy["agent"] = colored(remote, copy["agent"].take());
    Ok(copy)
}

fn create_agent(remote: &Remote<'_>, payload: &Value) -> Outcome<Value> {
    checked(codebot_agent_host::lifecycle::inputs::parse_create_agent, payload)?;
    let mut input = payload.as_object().cloned().unwrap_or_default();
    let avatar_color = input.shift_remove("avatarColor");
    let account = input.shift_remove("providerAccountId");
    if remote.supports(capability::CREATE_OPERATION) {
        // The create dialog sends one ID per request and reuses it on a retry, so a retry returns the first agent.
        let given = input.get("operationId").and_then(Value::as_str).filter(|id| !id.is_empty() && id.len() <= 128);
        let id = given.map_or_else(|| uuid::Uuid::new_v4().to_string(), str::to_owned);
        input.insert("operationId".into(), json!(id));
    } else {
        input.shift_remove("operationId");
    }
    let mut agent = remote.post(route::AGENTS, Value::Object(input), decode_agent)?;
    let agent_id = string_of(&agent, "id");
    let account = account
        .as_ref()
        .and_then(Value::as_str)
        .filter(|id| *id != DEFAULT_PROVIDER_ACCOUNT_ID)
        .map(str::to_string)
        .filter(|_| remote.supports(capability::PROVIDER_ACCOUNTS));
    let color = avatar_color.filter(|color| !color.is_null()).filter(|_| remote.supports(capability::AGENT_COLORS));
    let (servers, server) = (remote.servers, remote.server);
    let account_set = async {
        let account = account.as_ref()?;
        let body = json!({ "agentId": agent_id, "accountId": account });
        Some(servers.request_decoded(server, route::PROVIDER_ACCOUNT_AGENT, RemoteRequestInit::post(body), nothing).await.is_ok())
    };
    let color_set = async {
        let color = color.as_ref()?;
        let body = json!({ "agentId": agent_id, "color": color });
        Some(servers.request_decoded(server, route::AGENT_COLORS_SET, RemoteRequestInit::post(body), any).await.is_ok())
    };
    let (account_set, color_set) = wait(async { tokio::join!(account_set, color_set) });
    if let (Some(true), Some(account)) = (account_set, &account) {
        agent["providerAccountId"] = json!(account);
    }
    if let (Some(true), Some(color)) = (color_set, color) {
        agent["avatarColor"] = color;
    }
    Ok(agent)
}

fn send_message(remote: &Remote<'_>, payload: &Value) -> Outcome<Value> {
    let input = checked(codebot_agent_host::delivery::parse_send_message, payload)?;
    if codebot_agent_host::delivery::clear_command(&input.text, !input.attachment_draft_ids.is_empty())
        && !remote.supports(capability::CHAT_COMMANDS)
    {
        return Err(Failure::text(text("error.team.clearCommandUnsupported")));
    }
    if let Some(task_id) = &input.task_id {
        let mut body = json!({ "agentId": input.agent_id, "taskId": task_id, "text": input.text });
        if let Some(reply) = &input.reply_to_message_id {
            body["attachmentDraftIds"] = json!(input.attachment_draft_ids);
            body["replyToMessageId"] = json!(reply);
            if let Some(id) = &input.client_message_id {
                body["clientMessageId"] = json!(id);
            }
            return task_request(remote, route::THREADS_SEND_REPLY, body, object);
        }
        let files = !input.attachment_draft_ids.is_empty();
        if files {
            body["attachmentDraftIds"] = json!(input.attachment_draft_ids);
        }
        if let Some(id) = &input.client_message_id {
            body["clientMessageId"] = json!(id);
        }
        let path = if files { route::THREADS_SEND_FILES } else { route::TASKS_SEND };
        return task_request(remote, path, body, object);
    }
    let mut body = payload.as_object().cloned().unwrap_or_default();
    body.insert("timezone".into(), json!(local_time_zone()));
    remote.post(&route::agent(&input.agent_id, "/messages"), Value::Object(body), object)
}

fn list_tasks(remote: &Remote<'_>, agent_id: &str) -> Outcome<Value> {
    if !remote.supports(capability::AGENT_TASKS) {
        return Ok(json!({ "agentId": agent_id, "tasks": [], "limit": 1 }));
    }
    let body = json!({ "agentId": agent_id });
    let mut snapshot = remote.post(route::TASKS_LIST, body.clone(), object)?;
    let merge = |snapshot: &mut Value, entries: &[Value], field: &str, of: &dyn Fn(&Value) -> Value, empty: Value| {
        if let Some(tasks) = snapshot.get_mut("tasks").and_then(Value::as_array_mut) {
            for task in tasks.iter_mut() {
                let id = task.get("id").cloned().unwrap_or(Value::Null);
                let found = entries.iter().find(|entry| entry.get("taskId") == Some(&id)).map(of).unwrap_or_else(|| empty.clone());
                if let Some(fields) = task.as_object_mut() {
                    fields.insert(field.to_owned(), found);
                }
            }
        }
    };
    if remote.supports(capability::THREAD_BRANCHES) {
        let links = remote.post(route::THREADS_BRANCHES, body.clone(), object)?;
        let entries = links.get("branches").and_then(Value::as_array).cloned().unwrap_or_default();
        let link = |entry: &Value| {
            let mut record = entry.as_object().cloned().unwrap_or_default();
            record.shift_remove("taskId");
            Value::Object(record)
        };
        merge(&mut snapshot, &entries, "branch", &link, Value::Null);
    }
    if remote.supports(capability::THREAD_REQUESTS) {
        let requests = remote.post(route::THREAD_REQUESTS, body.clone(), object)?;
        let entries = requests.get("threads").and_then(Value::as_array).cloned().unwrap_or_default();
        merge(&mut snapshot, &entries, "awaitedReplies", &|entry| entry.get("requests").cloned().unwrap_or(json!([])), json!([]));
    }
    if remote.supports(capability::THREAD_QUEUE) {
        let queues = remote.post(route::THREAD_QUEUE, body, object)?;
        let entries = queues.get("threads").and_then(Value::as_array).cloned().unwrap_or_default();
        merge(&mut snapshot, &entries, "queue", &|entry| entry.get("deliveries").cloned().unwrap_or(json!([])), json!([]));
    }
    Ok(snapshot)
}

fn search_messages(remote: &Remote<'_>, payload: &Value) -> Outcome<Value> {
    let input = checked(codebot_agent_host::reads::parse_search_conversation_messages, payload)?;
    if input.include_side_threads && remote.supports(capability::THREAD_MESSAGE_SEARCH) {
        let body = json!({
            "query": input.query,
            "agentId": input.agent_id,
            "cursor": input.cursor,
            "limit": input.limit.clamp(1, 100),
        });
        return remote.post(route::THREAD_MESSAGE_SEARCH, body, object);
    }
    let form = codebot_servers::urls::form_component;
    let mut query = format!("q={}&limit={}", form(&input.query), input.limit);
    if let Some(agent_id) = input.agent_id.as_deref().filter(|id| !id.is_empty()) {
        query.push_str(&format!("&botId={}", form(agent_id)));
    }
    if let Some(cursor) = input.cursor.as_deref().filter(|cursor| !cursor.is_empty()) {
        query.push_str(&format!("&cursor={}", form(cursor)));
    }
    get(remote, &format!("{}?{query}", route::MESSAGE_SEARCH), object)
}

fn get_usage(remote: &Remote<'_>, payload: &Value) -> Outcome<Value> {
    let agent_id = payload.as_str().filter(|id| !id.is_empty()).map(str::to_owned);
    if agent_id.is_some() && !remote.supports(capability::MODEL_SCOPED_USAGE) {
        return Ok(json!({ "limits": [] }));
    }
    let path = match &agent_id {
        Some(agent_id) => route::agent(agent_id, "/usage"),
        None => route::USAGE.to_owned(),
    };
    let mut usage = get(remote, &path, object)?;
    if remote.supports(capability::USAGE_CREDITS) {
        let credits = remote.post(route::USAGE_CREDITS, json!({}), decode_usage_credits).unwrap_or(json!([]));
        if credits.as_array().is_some_and(|rows| !rows.is_empty()) {
            usage["credits"] = credits;
        }
    }
    Ok(usage)
}

fn query_of(payload: &Value) -> String {
    let form = codebot_servers::urls::form_component;
    payload
        .as_object()
        .into_iter()
        .flatten()
        .filter(|(key, _)| key.as_str() != "agentId")
        .filter_map(|(key, value)| {
            let text = match value {
                Value::String(text) => text.clone(),
                Value::Number(number) => number.to_string(),
                Value::Bool(flag) => flag.to_string(),
                _ => return None,
            };
            Some(format!("{}={}", form(key), form(&text)))
        })
        .collect::<Vec<_>>()
        .join("&")
}

pub(crate) fn answer(remote: &Remote<'_>, method: &str, payload: &Value) -> Option<Outcome<Value>> {
    use codebot_agent_host::{channels::renderer as channel_inputs, reads, threads::inputs as threads};
    let agent_id_of = |payload: &Value| checked(codebot_agent_host::request::agent_id, payload);
    Some(match method {
        "agent:get-status" => get_status(remote),
        "agent:list-models" => list_models(remote),
        "agent:list" => list_agents(remote),
        "agent:update" => update_agent(remote, payload),
        "agent:create" => create_agent(remote, payload),
        "agent:set-avatar" => checked(codebot_agent_host::lifecycle::inputs::parse_set_agent_avatar, payload)
            .and_then(|input| {
                let route = route::agent(&input.agent_id, "/avatar");
                set_picture(remote, &route, &[], input.image, agent_summary).map(|agent| colored(remote, agent))
            }),
        "agent:read-conversation" => {
            agent_id_of(payload).and_then(|agent_id| get(remote, &route::agent(&agent_id, "/conversation"), object))
        }
        "agent:search-conversation-messages" => search_messages(remote, payload),
        "agent:open-message-link" | "agent:paste-message-link" | "agent:cancel-message-link" => return None,
        "agent:search-conversation-files" => {
            checked(reads::parse_search_conversation_files, payload).and_then(|input| {
                if !remote.supports(capability::FILE_SEARCH) {
                    return Err(Failure::text(text("error.team.conversationFileSearchUnsupported")));
                }
                let mut body = json!({ "query": input.query, "cursor": input.cursor });
                if payload.get("limit").is_some() {
                    body["limit"] = json!(input.limit);
                }
                remote.post(route::FILE_SEARCH, body, object)
            })
        }
        "agent:list-conversation-reads" => get(remote, route::CONVERSATION_READS, object),
        "agent:mark-conversation-read" => {
            checked(reads::parse_mark_conversation_read, payload).and_then(|(agent_id, through)| {
                remote.post(&route::agent(&agent_id, "/conversation/read"), json!({ "throughMessageId": through }), object)
            })
        }
        "agent:list-queue" => agent_id_of(payload).and_then(|agent_id| get(remote, &route::agent(&agent_id, "/queue"), object)),
        "agent:list-active-queues" => {
            let ids = payload.as_array().cloned().unwrap_or_default();
            if !remote.supports(capability::ACTIVE_QUEUES) {
                Ok(Value::Null)
            } else {
                remote.post(route::ACTIVE_QUEUES, json!({ "agentIds": ids }), object)
            }
        }
        "agent:edit-queued-message" => {
            checked(|payload| codebot_agent_host::mailbox::channels::decode(method, payload), payload).and_then(|_| {
                let agent_id = string_of(payload, "agentId");
                let mut body = payload.as_object().cloned().unwrap_or_default();
                body.shift_remove("agentId");
                remote.post(&route::agent(&agent_id, "/queue/edit"), Value::Object(body), object)
            })
        }
        "agent:steer-queued-message" => {
            checked(codebot_agent_host::queue_steer::parse_steer_queued_message, payload).and_then(|input| {
                let agent_id = string_of(&input, "agentId");
                let body = pick(&input, &["deliveryId", "expectedTurnId"]);
                remote.post(&route::agent(&agent_id, "/queue/steer"), body, nothing)
            })
        }
        "agent:send-message" => send_message(remote, payload),
        "agent:interrupt" => checked(codebot_agent_host::delivery::parse_interrupt, payload).and_then(|(agent_id, turn_id)| {
            remote.post(&route::agent(&agent_id, "/interrupt"), json!({ "turnId": turn_id }), nothing)
        }),
        "agent:set-message-reaction" => {
            checked(codebot_agent_host::lifecycle::reaction::parse, payload).and_then(|input| {
                let body = json!({ "agentId": input.agent_id, "messageId": input.message_id, "emoji": input.emoji });
                remote.post(&route::agent(&input.agent_id, "/reactions"), body, nothing)
            })
        }
        "agent:withdraw-feedback" => checked(codebot_agent_host::lifecycle::feedback::parse, payload).and_then(|_| {
            if !remote.supports(capability::FEEDBACK_WITHDRAW) {
                return Err(Failure::text(text("error.backend.feedbackWithdrawRemoteUnsupported")));
            }
            remote.post(route::FEEDBACK_WITHDRAW, pick(payload, &["agentId", "messageId"]), object)
        }),
        "agent:tasks:list" => agent_id_of(payload).and_then(|agent_id| list_tasks(remote, &agent_id)),
        "agent:tasks:read" => checked(threads::agent_task, payload).and_then(|task| {
            task_request(remote, route::TASKS_READ, json!({ "agentId": task.agent_id, "taskId": task.task_id }), object)
        }),
        "agent:tasks:list-archived" => checked(threads::list_archived, payload).and_then(|(agent_id, _)| {
            if !remote.supports(capability::ARCHIVED_THREADS) {
                return Err(task_refused());
            }
            let body = json!({ "agentId": agent_id, "before": payload.get("before").cloned().unwrap_or(Value::Null) });
            remote.post(route::THREADS_ARCHIVED, body, object)
        }),
        "agent:tasks:read-page" => checked(threads::read_page, payload).and_then(|input| {
            if !remote.supports(capability::THREAD_PAGES) {
                return Err(task_refused());
            }
            let body = json!({
                "agentId": input.agent_id,
                "taskId": input.task_id,
                "beforeMessageId": input.before_message_id,
                "limit": input.limit,
            });
            remote.post(route::THREADS_READ_OLDER, body, object)
        }),
        "agent:tasks:read-around" => checked(threads::read_around, payload).and_then(|input| {
            if !remote.supports(capability::MESSAGE_PINS) {
                return Err(task_refused());
            }
            let body = json!({
                "agentId": input.agent_id,
                "taskId": input.task_id,
                "messageId": input.message_id,
                "limit": input.limit,
            });
            remote.post(route::PINS_READ_THREAD, body, object)
        }),
        "agent:tasks:start" => checked(threads::start, payload).and_then(|_| {
            let drafts = payload.get("attachmentDraftIds").and_then(Value::as_array).filter(|ids| !ids.is_empty()).cloned();
            let mut body = json!({ "agentId": string_of(payload, "agentId"), "text": string_of(payload, "text") });
            if let Some(drafts) = &drafts {
                body["attachmentDraftIds"] = json!(drafts);
            }
            if let Some(id) = payload.get("clientMessageId").filter(|id| id.is_string()) {
                body["clientMessageId"] = id.clone();
            }
            let path = if drafts.is_some() { route::THREADS_START_FILES } else { route::TASKS_START };
            task_request(remote, path, body, object)
        }),
        "agent:tasks:run-queued-message" => checked(threads::run_queued_message, payload).and_then(|(agent_id, delivery_id)| {
            if !remote.supports(capability::QUEUE_TASK) {
                return Err(Failure::text(text("error.team.queuedMessageThreadUnsupported")));
            }
            task_request(remote, route::TASKS_FROM_QUEUE, json!({ "agentId": agent_id, "deliveryId": delivery_id }), object)
        }),
        "agent:tasks:branch" => checked(threads::branch, payload).and_then(|input| {
            if !remote.supports(capability::THREAD_BRANCHES) {
                return Err(Failure::text(text("error.backend.branchRemoteUnsupported")));
            }
            let body = json!({
                "agentId": input.agent_id,
                "taskId": input.task_id,
                "messageId": input.message_id,
                "requestId": input.request_id,
            });
            remote.post(route::THREADS_BRANCH, body, object)
        }),
        "agent:list-installed-skills" => agent_id_of(payload).and_then(|agent_id| {
            if !remote.supports(capability::INSTALLED_SKILLS) {
                return Ok(json!([]));
            }
            get(remote, &route::agent(&agent_id, "/skills"), array)
        }),
        "agent:duplicate" => agent_id_of(payload).and_then(|agent_id| duplicate_agent(remote, &agent_id)),
        "agent:save-profile" => checked(codebot_agent_host::lifecycle::profile_save::parse, payload)
            .and_then(|_| remote.post(route::SAVE_PROFILE, payload.clone(), decode_save_profile)),
        "agent:generate-profile" => checked(codebot_agent_host::profile::service::parse_generate, payload)
            .and_then(|_| post_long(remote, route::GENERATE_PROFILE, payload.clone(), object)),
        "agent:ask-side-question" => checked(codebot_agent_host::profile::service::parse_question, payload).and_then(|_| {
            let threaded = payload.get("taskId").is_some_and(|task| !task.is_null());
            if !remote.supports(capability::SIDE_QUESTION) || (threaded && !remote.supports(capability::SIDE_QUESTION_THREADS)) {
                return Err(Failure::text(text("error.team.sideQuestionUnsupported")));
            }
            let earlier: Vec<Value> = payload
                .get("earlier")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .map(|entry| pick(entry, &["question", "answer"]))
                .collect();
            let mut body = json!({ "agentId": payload["agentId"], "question": payload["question"], "earlier": earlier });
            if threaded {
                body["taskId"] = payload["taskId"].clone();
            }
            post_long(remote, route::SIDE_QUESTION, body, decode_side_question)
        }),
        "agent:stop-subagents" => checked(codebot_agent_host::subagent_control::parse_stop_subagents, payload).and_then(|_| {
            if !remote.supports(capability::BACKGROUND_STOP) {
                return Err(Failure::text(text("error.team.backgroundProcessesUnsupported")));
            }
            remote.post(route::BACKGROUND_STOP, payload.clone(), nothing)
        }),
        "agent:read-chat-rewind" => checked(codebot_agent_host::rewind::parse_read, payload).and_then(|_| {
            if !remote.supports(capability::CHAT_REWIND) {
                return Ok(json!({ "offer": null, "undo": null }));
            }
            remote.post(route::CHAT_REWIND_READ, payload.clone(), object)
        }),
        "agent:rewind-chat" | "agent:undo-chat-rewind" => {
            use codebot_agent_host::rewind;
            let runs = method == "agent:rewind-chat";
            let parsed = if runs { checked(rewind::parse_rewind, payload).map(drop) } else { checked(rewind::parse_undo, payload).map(drop) };
            parsed.and_then(|()| {
                if !remote.supports(capability::CHAT_REWIND) {
                    return Err(Failure::text(text("error.team.chatRewindUnsupported")));
                }
                if runs {
                    return post_long(remote, route::CHAT_REWIND_RUN, payload.clone(), object);
                }
                remote.post(route::CHAT_REWIND_UNDO, payload.clone(), nothing)
            })
        }
        "agent:checker:list" | "agent:checker:start" | "agent:checker:control" => {
            use codebot_agent_host::checkers;
            let (path, parsed) = match method {
                "agent:checker:list" => (route::CHECKERS_LIST, checked(checkers::parse_agent, payload).map(drop)),
                "agent:checker:start" => (route::CHECKERS_START, checked(checkers::parse_start, payload).map(drop)),
                _ => (route::CHECKERS_CONTROL, checked(checkers::parse_control, payload).map(drop)),
            };
            parsed.and_then(|()| {
                if !remote.supports(capability::AGENT_CHECKER) {
                    return Err(Failure::text(text("error.team.checkerUnsupported")));
                }
                remote.post(path, payload.clone(), object)
            })
        }
        "agent:draft-git-text" => Err(Failure::text(text("error.explorer.gitActionRemote"))),
        "agent:save-skill-suggestion" => checked(codebot_agent_host::skill_suggestion::parse, payload).and_then(|(agent_id, message_id)| {
            if !remote.supports(capability::SKILL_LEARNING) {
                return Ok(json!({ "saved": false }));
            }
            post_long(remote, route::SKILL_LEARNING_SAVE, json!({ "agentId": agent_id, "messageId": message_id }), object)
        }),
        "agent:get-usage" => get_usage(remote, payload),
        "agent:get-analytics" => checked(codebot_agent_host::analytics::parse_agent_analytics_input, payload).and_then(|_| {
            if !remote.supports(capability::AGENT_ANALYTICS) {
                return Ok(Value::Null);
            }
            let agent_id = string_of(payload, "agentId");
            get(remote, &format!("{}?{}", route::agent(&agent_id, "/analytics"), query_of(payload)), object)
        }),
        "host:get-analytics" => checked(codebot_agent_host::analytics::parse_host_analytics_input, payload).and_then(|_| {
            if !remote.supports(capability::HOST_ANALYTICS) {
                return Ok(Value::Null);
            }
            get(remote, &format!("{}?{}", route::ANALYTICS, query_of(payload)), object)
        }),
        "agent:session-settings:read" => agent_id_of(payload).and_then(|agent_id| {
            if !remote.supports(capability::SESSION_SETTINGS) {
                return Err(Failure::text(text("error.team.agentSettingsUnsupported")));
            }
            remote.post(route::SESSION_SETTINGS_READ, json!({ "agentId": agent_id }), object)
        }),
        "agent:session-settings:set" | "agent:session-settings:reset" => {
            let valid = if method.ends_with(":set") {
                codebot_agent_host::session_settings::parse_set(payload).map(|_| ())
            } else {
                codebot_agent_host::session_settings::parse_reset(payload).map(|_| ())
            };
            valid.map_err(failure).and_then(|()| {
                if !remote.supports(capability::SESSION_SETTINGS) {
                    return Err(Failure::text(text("error.team.agentSettingsUnsupported")));
                }
                let path = if method.ends_with(":set") { route::SESSION_SETTINGS_SET } else { route::SESSION_SETTINGS_RESET };
                remote.post(path, payload.clone(), object)
            })
        }
        "agent:goal:get" | "agent:goal:stop" | "agent:goal:clear" => Ok(Value::Null),
        "agent:goal:set" | "agent:goal:update" => Err(Failure::text(text("error.agent.goalsUnsupported"))),
        "agent:channels:list" => get(remote, route::CHANNELS_LIST, array),
        "agent:channels:read" => checked(channel_inputs::parse_channel_read, payload)
            .and_then(|_| remote.post(route::CHANNELS_READ, payload.clone(), object)),
        "agent:channels:command" => checked(codebot_agent_host::channels::apply::parse_command, payload)
            .and_then(|input| remote.post(route::CHANNELS_COMMAND, input, object)),
        "agent:channels:delete" => checked(channel_inputs::parse_channel_id, payload).and_then(|channel_id| {
            if !remote.supports(capability::CHANNEL_DELETE) {
                return Err(Failure::text(text("error.backend.channelDeleteUnsupported")));
            }
            remote.post(route::CHANNELS_DELETE, json!({ "channelId": channel_id }), nothing)
        }),
        "agent:channels:delete-message" => {
            checked(channel_inputs::parse_delete_channel_message, payload).and_then(|(channel_id, message_id)| {
                if !remote.supports(capability::MESSAGE_DELETE) {
                    return Err(Failure::text(text("error.backend.messageDeleteUnsupported")));
                }
                let body = json!({ "channelId": channel_id, "messageId": message_id });
                remote.post(route::CHANNELS_MESSAGE_DELETE, body, nothing)
            })
        }
        "agent:channels:set-image" => {
            checked(channel_inputs::parse_set_channel_image, payload).and_then(|(channel_id, image)| {
                if !remote.supports(capability::CHANNEL_PICTURE) {
                    return Err(Failure::text(text("error.team.channelPictureUnsupported")));
                }
                set_picture(remote, "/v1/channels/image", &[("channelId", &channel_id)], image, object)
            })
        }
        "agent:channels:clear-context" | "agent:channels:compact-context" | "agent:channels:delete-history" => {
            checked(channel_inputs::parse_channel_id, payload).and_then(|channel_id| {
                let (path, refusal) = match method {
                    "agent:channels:clear-context" => (route::CHANNELS_CONTEXT_CLEAR, "error.team.channelContextUnsupported"),
                    "agent:channels:compact-context" => (route::CHANNELS_CONTEXT_COMPACT, "error.team.channelContextUnsupported"),
                    _ => (route::CHANNELS_HISTORY_DELETE, "error.team.historyDeleteUnsupported"),
                };
                if !remote.supports(capability::CHAT_HISTORY) {
                    return Err(Failure::text(text(refusal)));
                }
                remote.post(path, json!({ "channelId": channel_id }), nothing)
            })
        }
        "agent:channels:set-people" => checked(channel_inputs::parse_set_channel_people, payload).and_then(|(channel_id, revision, people, talk)| {
            if !remote.supports(capability::GROUP_CHAT) {
                return Err(Failure::text(text("error.chat.serverTooOld")));
            }
            let mut body = json!({ "channelId": channel_id, "revision": revision, "people": people });
            if let Some(talk) = talk {
                body["talk"] = talk;
            }
            remote.post(route::CHANNELS_PEOPLE_SET, body, object)
        }),
        "agent:channels:typing" => checked(channel_inputs::parse_channel_typing, payload).and_then(|(channel_id, typing)| {
            // A server without group chats has no typing to send: the line stays off.
            if !remote.supports(capability::GROUP_CHAT) {
                return Ok(Value::Null);
            }
            remote.post(route::CHANNELS_TYPING, json!({ "channelId": channel_id, "typing": typing }), nothing)
        }),
        "agent:channels:invites" => checked(codebot_agent_host::channels::invites::parse, payload).and_then(|(channel_id, action)| {
            if !remote.supports(capability::CHAT_INVITES) {
                return Err(Failure::text(text("error.chat.serverTooOld")));
            }
            remote.post(route::CHANNELS_PEOPLE_INVITES, action.wire(&channel_id), object)
        }),
        "agent:channels:guests" => checked(codebot_agent_host::channels::guests::parse, payload).and_then(|(channel_id, action)| {
            if !remote.supports(capability::CHAT_GUESTS) {
                return Err(Failure::text(codebot_agent_host::texts::text_with(
                    "error.chat.guestHostUpdate",
                    &[("computer", codebot_agent_host::texts::Param::Text(&remote.server_name()))],
                )));
            }
            remote.post(route::CHANNELS_GUESTS, action.wire(&channel_id), object)
        }),
        "agent:channels:invitations" => checked(codebot_agent_host::channels::invitations::parse, payload).and_then(|(channel_id, action)| {
            if !remote.supports(capability::CHAT_INVITATIONS) {
                return Err(Failure::text(text("error.chat.serverTooOld")));
            }
            remote.post(route::CHANNELS_INVITATIONS, action.wire(&channel_id), object)
        }),
        "agent:channels:server-guests" => {
            if !remote.supports(capability::CHAT_GUESTS) {
                return Some(Ok(json!({ "guests": [] })));
            }
            remote.post(route::TEAM_GUESTS, json!({}), object)
        }
        "agent:channels:guest-view" => {
            if !remote.supports(capability::CHAT_GUEST_VIEW) {
                return Some(Err(Failure::text(text("error.chat.guestNotFound"))));
            }
            remote.post(route::CHANNELS_GUEST_VIEW, json!({}), object)
        }
        "agent:channels:compact-availability" => checked(channel_inputs::parse_channel_id, payload).and_then(|channel_id| {
            if !remote.supports(capability::CHANNEL_COMPACT_AVAILABILITY) {
                return Ok(json!({ "available": true }));
            }
            remote.post(route::CHANNELS_COMPACT_AVAILABILITY, json!({ "channelId": channel_id }), object)
        }),
        _ => return None,
    })
}
