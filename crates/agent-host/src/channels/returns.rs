use super::complete::channel_result_id;
use super::packet::is_task_answer;
use super::store::store;
use crate::error::AgentResult;
use crate::host::{AgentHost, ReportedError};
use crate::tools::channel_agent::HANDOFF_AUTHOR_PREFIX;
use crate::tools::host_env::HostEnv;
use codebot_runtime::js_text::js_trim;
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

const RETURN_KEY_PREFIX: &str = "channel-request-result:";
const RETURNED_STATES: [&str; 4] = ["completed", "failed", "cancelled", "paused"];
const RECENT_MESSAGES: i64 = 400;
const ERROR_CHARACTERS: usize = 2_000;
const ANSWER_CHARACTERS: usize = 90_000;
const RETRY_AFTER_SECONDS: [u64; 10] = [30, 60, 120, 240, 480, 960, 1_800, 3_600, 7_200, 14_400];
const DONE_FILE: &str = "codebot-channel-results-v1.json";

#[derive(Default)]
pub struct ReturnState(Mutex<Returned>);

#[derive(Default)]
struct Returned {
    restored: bool,
    handled: HashSet<String>,
    noted: HashSet<String>,
    done: HashSet<String>,
    retrying: HashMap<String, String>,
    late: Vec<String>,
}

impl ReturnState {
    fn lock(&self) -> MutexGuard<'_, Returned> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

struct PendingReturn {
    key: String,
    task: Value,
    request: Value,
    requester_id: String,
}

fn s<'a>(value: &'a Value, key: &str) -> &'a str {
    value[key].as_str().unwrap_or_default()
}

fn done_file(host: &AgentHost) -> PathBuf {
    host.user_data().join(DONE_FILE)
}

fn read_done(host: &AgentHost) -> Option<HashSet<String>> {
    let text = std::fs::read_to_string(done_file(host)).ok()?;
    let file: Value = serde_json::from_str(&text).ok()?;
    Some(file["done"].as_array()?.iter().filter_map(Value::as_str).map(str::to_string).collect())
}

fn save_done(host: &AgentHost, done: &HashSet<String>) {
    let mut keys: Vec<&String> = done.iter().collect();
    keys.sort();
    if let Err(error) = codebot_services::fsutil::write_atomically(&done_file(host), &json!({ "version": 1, "done": keys }).to_string(), true) {
        tracing::warn!(%error, "The list of sent channel results was not saved.");
    }
}

pub fn restore(host: &Arc<AgentHost>) -> AgentResult<()> {
    let channels = store(host);
    let saved = read_done(host);
    let mut state = Returned { restored: true, ..Returned::default() };
    for channel_id in channels.ids()? {
        for task in channels.tasks(&channel_id)?.iter().filter(|task| returned(task)) {
            let key = return_key(task);
            let sent = saved.as_ref().is_none_or(|saved| saved.contains(&key)) || host.mailbox().with(|mailbox| mailbox.receipt_for_key(&key))?.is_some();
            if sent {
                state.handled.insert(key.clone());
                state.noted.insert(s(task, "id").to_string());
                state.done.insert(key);
            } else if !state.late.contains(&channel_id) {
                state.late.push(channel_id.clone());
            }
        }
    }
    save_done(host, &state.done);
    *host.channels().returns.lock() = state;
    Ok(())
}

pub fn send_late(host: &Arc<AgentHost>) {
    let late = std::mem::take(&mut host.channels().returns.lock().late);
    for channel_id in late {
        reconcile(host, &channel_id);
    }
}

pub fn reconcile(host: &Arc<AgentHost>, channel_id: &str) {
    if !host.channels().returns.lock().restored {
        return;
    }
    let channel_id = channel_id.to_string();
    host.spawn(move |host| async move {
        let Err(error) = return_results(&host, &channel_id).await else { return };
        let known = host.channels().returns.lock().retrying.insert(channel_id.clone(), error.clone());
        if known.as_ref() != Some(&error) {
            report(&host, &error);
        }
        if known.is_some() {
            return;
        }
        let sent = retry(&host, &channel_id).await;
        host.channels().returns.lock().retrying.remove(&channel_id);
        if sent {
            tracing::info!(channel_id, "The waiting channel results are sent.");
        } else {
            tracing::warn!(channel_id, "A channel result could not be sent. The next change in the channel or the next start tries again.");
        }
    });
}

async fn retry(host: &Arc<AgentHost>, channel_id: &str) -> bool {
    for seconds in RETRY_AFTER_SECONDS {
        tokio::time::sleep(Duration::from_secs(seconds)).await;
        let Err(error) = return_results(host, channel_id).await else { return true };
        let known = host.channels().returns.lock().retrying.insert(channel_id.to_string(), error.clone());
        if known.as_ref() != Some(&error) {
            tracing::warn!(channel_id, %error, "A channel result is not sent yet.");
        }
    }
    false
}

async fn return_results(host: &Arc<AgentHost>, channel_id: &str) -> Result<(), String> {
    let channels = store(host);
    let tasks = channels.exists(channel_id).and_then(|exists| if exists { channels.tasks(channel_id) } else { Ok(Vec::new()) });
    let mut failure = None;
    let before = host.channels().returns.lock().done.len();
    for task in tasks.map_err(|error| error.message)? {
        let key = return_key(&task);
        if !take(&mut host.channels().returns.lock(), &task, &key) {
            continue;
        }
        let sent = match pending(host, channel_id, &task, &key) {
            Ok(Some(item)) => send(host, channel_id, &item).await,
            Ok(None) => Ok(()),
            Err(error) => Err(error.message),
        };
        let mut state = host.channels().returns.lock();
        match sent {
            Ok(()) => {
                state.done.insert(key);
            }
            Err(error) => {
                give_back(&mut state, &task, &key);
                failure = Some(error);
            }
        }
    }
    let done = host.channels().returns.lock().done.clone();
    if done.len() != before {
        save_done(host, &done);
    }
    failure.map_or(Ok(()), Err)
}

fn report(host: &Arc<AgentHost>, message: &str) {
    host.emit_error("channel_request_return_failed", &ReportedError::error(message, None), None, None, None);
}

fn pending(host: &Arc<AgentHost>, channel_id: &str, task: &Value, key: &str) -> AgentResult<Option<PendingReturn>> {
    let routed = store(host).message(channel_id, s(task, "requestMessageId"))?;
    if routed.is_some_and(|routed| moved_to_open_task(task, &routed)) {
        return Ok(None);
    }
    let request = handoff_request(host, channel_id, task)?;
    Ok(request.map(|(request, requester_id)| PendingReturn { key: key.to_string(), task: task.clone(), request, requester_id }))
}

fn give_back(state: &mut Returned, task: &Value, key: &str) {
    state.handled.remove(key);
    if task["state"] == "paused" {
        state.noted.remove(s(task, "id"));
    }
}

fn take(state: &mut Returned, task: &Value, key: &str) -> bool {
    let id = s(task, "id");
    if !returned(task) {
        state.noted.remove(id);
        return false;
    }
    if !state.handled.insert(key.to_string()) {
        return false;
    }
    let send = state.noted.insert(id.to_string()) || task["state"] != "paused";
    if !send {
        state.done.insert(key.to_string());
    }
    send
}

fn returned(task: &Value) -> bool {
    task["parentTaskId"].is_null() && RETURNED_STATES.contains(&s(task, "state"))
}

fn return_key(task: &Value) -> String {
    format!("{RETURN_KEY_PREFIX}{}:{}:{}", s(task, "id"), task["revision"], s(task, "state"))
}

fn moved_to_open_task(task: &Value, request: &Value) -> bool {
    task["state"] == "cancelled"
        && task["ownerAgentId"].is_null()
        && !request["taskId"].is_null()
        && request["taskId"] != task["id"]
}

fn handoff_request(host: &Arc<AgentHost>, channel_id: &str, task: &Value) -> AgentResult<Option<(Value, String)>> {
    let sources = task["sourceMessageIds"].as_array().into_iter().flatten().rev().filter_map(Value::as_str);
    for id in std::iter::once(s(task, "requestMessageId")).chain(sources) {
        let Some(message) = store(host).message(channel_id, id)? else { continue };
        if let Some(agent_id) = sender_agent(&message) {
            return Ok(Some((message, agent_id)));
        }
    }
    Ok(None)
}

fn sender_agent(request: &Value) -> Option<String> {
    let author = &request["author"];
    let agent_id = s(author, "id").strip_prefix(HANDOFF_AUTHOR_PREFIX).filter(|id| !id.is_empty())?;
    (author["kind"] == "member").then(|| agent_id.to_string())
}

async fn send(host: &Arc<AgentHost>, channel_id: &str, item: &PendingReturn) -> Result<(), String> {
    let text = |error: crate::error::AgentError| error.message;
    let PendingReturn { key, task, request, requester_id } = item;
    let channel = store(host).channel(channel_id).map_err(text)?;
    let known = |id: &str| host.store().is_ok_and(|agents| agents.get(id).is_some());
    let sender = task["ownerAgentId"].as_str().or(channel["leadAgentId"].as_str()).unwrap_or_default();
    if !known(sender) || !known(requester_id) {
        return Ok(());
    }
    let answer = if task["state"] == "completed" { answer(host, channel_id, task, request).map_err(text)? } else { None };
    let mut input = json!({
        "sender": { "kind": "agent", "agentId": sender },
        "recipientAgentIds": [requester_id],
        "text": return_text(task, channel_id, s(&channel, "name"), answer.as_ref()),
        "sourcePaths": attachment_paths(host, answer.as_ref()).await,
        "replyToMessageId": request["id"],
        "expectsReply": false,
        "idempotencyKey": key,
    });
    let chat = s(request, "senderTaskId");
    if !chat.is_empty() && crate::threads::tasks::thread_id(host, chat).map_err(text)?.is_some() {
        input["taskId"] = json!(chat);
    }
    let env = HostEnv::detached(host);
    let receipt = env.enqueue_message(&input).await.map_err(|error| error.message())?;
    for delivery in receipt["deliveries"].as_array().into_iter().flatten() {
        if let Err(error) = env.steer_message(requester_id, s(delivery, "id")).await {
            tracing::warn!(error = %error.message(), "A channel result waits in the queue.");
        }
    }
    crate::mailbox::sync::emit_queue(host, requester_id);
    host.schedule_drain(requester_id);
    Ok(())
}

fn answer(host: &Arc<AgentHost>, channel_id: &str, task: &Value, request: &Value) -> AgentResult<Option<Value>> {
    let channels = store(host);
    let assignments = channels.assignments(channel_id)?;
    let latest = assignments
        .iter()
        .filter(|assignment| assignment["taskId"] == task["id"])
        .max_by_key(|assignment| assignment["taskRevision"].as_i64());
    if let Some(latest) = latest
        && let Some(result) = channels.message(channel_id, &channel_result_id(latest))?
        && result["superseded"] != true
        && !js_trim(s(&result["message"], "text")).is_empty()
    {
        return Ok(Some(result));
    }
    let after = request["sequence"].as_i64();
    Ok(channels.messages(channel_id, None, Some(RECENT_MESSAGES))?.into_iter().rev().find(|message| {
        message["sequence"].as_i64() > after && message["superseded"] != true && is_task_answer(message, &task["id"])
    }))
}

async fn attachment_paths(host: &Arc<AgentHost>, answer: Option<&Value>) -> Vec<String> {
    let mut paths = Vec::new();
    for item in answer.and_then(|answer| answer["message"]["attachments"].as_array()).into_iter().flatten() {
        match crate::mailbox::service::resolve_attachment(host, s(item, "id")).await {
            Ok(Some(file)) => paths.extend(file["path"].as_str().map(str::to_string)),
            Ok(None) => {}
            Err(error) => tracing::warn!(error = %error.message, "A file of a channel result was not found."),
        }
    }
    paths
}

fn cut(text: &str, limit: usize) -> String {
    let units: Vec<u16> = js_trim(text).encode_utf16().take(limit).collect();
    String::from_utf16_lossy(&units)
}

fn return_text(task: &Value, channel_id: &str, channel_name: &str, answer: Option<&Value>) -> String {
    let origin = format!("Channel: {channel_name} ({channel_id}). This answers your codebot.send_to_channel request.");
    if task["state"] == "completed" {
        let written = answer.map(|answer| cut(s(&answer["message"], "text"), ANSWER_CHARACTERS)).unwrap_or_default();
        let result = if written.is_empty() { "The member finished without a written result.".to_string() } else { written };
        return format!("{origin}\n{result}");
    }
    let reason = cut(s(task, "error"), ERROR_CHARACTERS);
    let ended = match s(task, "state") {
        "paused" => "stopped",
        "failed" => "failed",
        _ => "was cancelled",
    };
    let result = format!("Result: CodeBot note, not written by this member: the channel task {ended} before it finished. {reason}");
    let result = js_trim(&result);
    if task["state"] == "paused" {
        return format!(
            "{origin}\nStatus: paused\n{result}\nNext: Do not send the request again. A person can continue the task in the channel, and its result then comes back here."
        );
    }
    format!("{origin}\nStatus: blocked\n{result}\nUnblock: Read the channel, then send the request again if you still need the result.")
}
