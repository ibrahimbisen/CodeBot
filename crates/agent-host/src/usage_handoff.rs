use crate::host::AgentHost;
use crate::mailbox::sync;
use crate::providers::failover::{pool_backup, usage_limit_backup};
use codebot_app_services::servers::RemoteRequestInit;
use codebot_runtime::conversation_runtime::Target;
use codebot_runtime::js_text::{js_trim, utf16_head, utf16_len};
use serde_json::{Map, Value, json};
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex, OnceLock, PoisonError};
use std::time::Duration;

const POLL_INTERVAL: Duration = Duration::from_secs(5);
const ANSWER_TIMEOUT_MS: f64 = 45.0 * 60_000.0;
const NO_TARGET_PAUSE_MS: f64 = 3.0 * 60_000.0;
const MAX_FAILED_TRIES: u32 = 3;
const GIVE_UP_PAUSE_MS: f64 = 60.0 * 60_000.0;
const FIRST_RETRY_MS: f64 = 15_000.0;
const MESSAGE_WAIT: Duration = Duration::from_secs(30);
const MESSAGE_POLL: Duration = Duration::from_secs(1);
const SPENT_PERCENT: f64 = 97.0;
const HISTORY_MESSAGES: usize = 12;
const HISTORY_MESSAGE_CHARS: usize = 1_500;
const INSTRUCTIONS_CHARS: usize = 8_000;
const MESSAGE_CHARS: usize = 60_000;
const NOTICE_ITEM_TYPE: &str = "model-switch:usage-limit";
const EVENT_TYPE: &str = "thread.model-switched";

#[derive(Default)]
struct State {
    running: HashSet<String>,
    paused_until: HashMap<String, f64>,
    retries: HashMap<String, u32>,
    failures: HashMap<String, u32>,
}

enum Outcome {
    Done,
    NoComputer,
    NotReady,
    /// The other computer was chosen, but the handoff failed. The chat shows no notice yet.
    Failed,
    /// The last failed try. The pause is long and no timer starts.
    GiveUp,
}

fn retry_pause_ms(retries: u32) -> f64 {
    (FIRST_RETRY_MS * 2f64.powi(retries.min(8) as i32)).min(NO_TARGET_PAUSE_MS)
}

fn state() -> std::sync::MutexGuard<'static, State> {
    static STATE: OnceLock<Mutex<State>> = OnceLock::new();
    STATE.get_or_init(Mutex::default).lock().unwrap_or_else(PoisonError::into_inner)
}

fn now_ms() -> f64 {
    codebot_db::schema::now_millis() as f64
}

fn text<'a>(value: &'a Value, key: &str) -> Option<&'a str> {
    value.get(key).and_then(Value::as_str)
}

fn head(value: &str, limit: usize) -> String {
    if utf16_len(value) <= limit {
        return value.to_string();
    }
    format!("{}…", utf16_head(value, limit))
}

/// Starts a handoff for `agent_id` when it waits at a usage limit with nothing left on this computer.
pub fn maybe_start(host: &Arc<AgentHost>, agent_id: &str) {
    if host.usage_limits().may_drain(agent_id) || host.lifecycle().deleting().contains(agent_id) {
        tracing::info!(agent_id, "usage handoff: not needed (the agent may run)");
        return;
    }
    let started_work = crate::engine_routes::limits::queued_continuation(host, agent_id);
    if usage_limit_backup(host, agent_id, started_work).is_some() || pool_backup(host, agent_id) {
        tracing::info!(agent_id, "usage handoff: not needed (a backup model or account takes over)");
        return;
    }
    {
        let mut state = state();
        if state.running.contains(agent_id) || state.paused_until.get(agent_id).is_some_and(|until| *until > now_ms()) {
            tracing::info!(agent_id, "usage handoff: already running or paused");
            return;
        }
        state.running.insert(agent_id.to_string());
    }
    let agent = agent_id.to_string();
    let spawned = host.spawn(move |host| async move {
        let outcome = run(&host, &agent).await;
        let retry_in = {
            let mut state = state();
            state.running.remove(&agent);
            match outcome {
                Outcome::Done => {
                    state.paused_until.remove(&agent);
                    state.retries.remove(&agent);
                    state.failures.remove(&agent);
                    None
                }
                Outcome::GiveUp => {
                    state.paused_until.insert(agent.clone(), now_ms() + GIVE_UP_PAUSE_MS);
                    state.failures.remove(&agent);
                    None
                }
                Outcome::Failed => {
                    let tries = state.failures.get(&agent).copied().unwrap_or(1);
                    let pause = retry_pause_ms(tries.saturating_sub(1));
                    state.paused_until.insert(agent.clone(), now_ms() + pause);
                    Some(pause)
                }
                Outcome::NoComputer => {
                    state.paused_until.insert(agent.clone(), now_ms() + NO_TARGET_PAUSE_MS);
                    state.retries.remove(&agent);
                    Some(NO_TARGET_PAUSE_MS)
                }
                Outcome::NotReady => {
                    let retries = state.retries.entry(agent.clone()).or_default();
                    let pause = retry_pause_ms(*retries);
                    *retries = retries.saturating_add(1);
                    state.paused_until.insert(agent.clone(), now_ms() + pause);
                    Some(pause)
                }
            }
        };
        if let Some(pause) = retry_in {
            tracing::info!(agent_id = agent.as_str(), pause_ms = pause, "usage handoff: tries the other computers again soon");
            tokio::time::sleep(Duration::from_millis(pause as u64 + 50)).await;
            maybe_start(&host, &agent);
        }
    });
    if !spawned {
        state().running.remove(agent_id);
    }
}

struct Waiting {
    delivery_id: String,
    text: String,
    attachments: usize,
}

fn waiting_messages(host: &Arc<AgentHost>, agent_id: &str) -> Vec<Waiting> {
    let queue = crate::mailbox::channels::list_queue(host, agent_id);
    queue
        .get("deliveries")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter(|delivery| text(delivery, "status") == Some("queued"))
        .filter(|delivery| delivery.get("sender").and_then(|sender| text(sender, "kind")) == Some("user"))
        .filter(|delivery| delivery.get("taskId").is_none_or(Value::is_null))
        .filter(|delivery| delivery.get("editing") != Some(&Value::Bool(true)))
        .filter_map(|delivery| {
            Some(Waiting {
                delivery_id: text(delivery, "id")?.to_string(),
                text: text(delivery, "text").unwrap_or_default().to_string(),
                attachments: delivery.get("attachments").and_then(Value::as_array).map_or(0, Vec::len),
            })
        })
        .filter(|waiting| !js_trim(&waiting.text).is_empty() || waiting.attachments > 0)
        .collect()
}

struct Handoff {
    server_id: String,
    name: String,
    provider: String,
    agent: Option<Value>,
}

fn remote_agents(answer: &Value) -> Vec<Value> {
    answer
        .as_array()
        .or_else(|| answer.get("agents").and_then(Value::as_array))
        .cloned()
        .unwrap_or_default()
}

fn same_name(left: &str, right: &str) -> bool {
    js_trim(left).to_lowercase() == js_trim(right).to_lowercase()
}

fn window_open(window: &Value, now: f64) -> bool {
    let used = window.get("usedPercent").and_then(Value::as_f64).unwrap_or(0.0);
    let resets = window.get("resetsAt").and_then(Value::as_f64).map(|at| if at < 1e12 { at * 1000.0 } else { at });
    resets.is_some_and(|at| at <= now) || used < SPENT_PERCENT
}

fn limit_open(limit: &Value, now: f64) -> bool {
    ["primary", "secondary"]
        .iter()
        .filter_map(|key| limit.get(*key).filter(|window| window.is_object()))
        .all(|window| window_open(window, now))
}

/// The other computer has usage left for `provider`: its own row says so, else one of its account rows says so. A
/// provider with no usage row at all (an API key, a provider that reports no limits) counts as usable: a failed run
/// there ends the wait ([`wait_for_answer`]).
fn provider_has_usage(usage: &Value, provider: &str) -> bool {
    let now = now_ms();
    let rows: Vec<&Value> = usage
        .get("limits")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter(|limit| text(limit, "id") == Some(provider))
        .collect();
    if rows.is_empty() {
        return true;
    }
    let own: Vec<&&Value> = rows.iter().filter(|limit| limit.get("accountId").is_none_or(Value::is_null)).collect();
    if !own.is_empty() {
        return own.iter().any(|limit| limit_open(limit, now));
    }
    rows.iter().any(|limit| limit_open(limit, now))
}

fn own_other_computer(server: &Value) -> bool {
    text(server, "kind") == Some("remote")
        && text(server, "role") == Some("owner")
        && server.get("thisComputer").is_none()
        && server.get("usageHandoff") == Some(&Value::Bool(true))
}

async fn find_target(host: &Arc<AgentHost>, agent: &Value) -> Result<Handoff, Outcome> {
    let servers = host.services().servers();
    let name = text(agent, "name").unwrap_or_default();
    let local_provider = text(agent, "provider").unwrap_or_default();
    let mut known = false;
    for server in servers.list().await {
        let reachable = matches!(text(&server, "state"), Some("online" | "connecting"));
        known |= own_other_computer(&server) && reachable;
        let eligible = own_other_computer(&server) && text(&server, "state") == Some("online");
        if text(&server, "kind") == Some("remote") && !eligible {
            let handoff_on = server.get("usageHandoff") == Some(&Value::Bool(true));
            tracing::info!(
                server_id = text(&server, "id").unwrap_or_default(),
                role = text(&server, "role").unwrap_or_default(),
                state = text(&server, "state").unwrap_or_default(),
                usage_handoff = handoff_on,
                "usage handoff: a computer is not a target now"
            );
        }
        let Some(server_id) = text(&server, "id").filter(|_| eligible) else { continue };
        let paired = match servers.request(server_id, "/v1/agents", RemoteRequestInit::default()).await {
            Ok(answer) => remote_agents(&answer).into_iter().find(|remote| same_name(text(remote, "name").unwrap_or(""), name)),
            Err(error) => {
                tracing::info!(server_id, error = %error.message, "usage handoff: the agents of a computer could not be read");
                continue;
            }
        };
        let provider = paired.as_ref().and_then(|remote| text(remote, "provider")).unwrap_or(local_provider).to_string();
        let usage = match servers.request(server_id, "/v1/agents/usage", RemoteRequestInit::default()).await {
            Ok(usage) => usage,
            Err(error) => {
                tracing::info!(server_id, error = %error.message, "usage handoff: the usage of a computer could not be read");
                continue;
            }
        };
        if !provider_has_usage(&usage, &provider) {
            tracing::info!(server_id, provider = provider.as_str(), "usage handoff: that computer has no usage left for the provider");
            continue;
        }
        return Ok(Handoff {
            server_id: server_id.to_string(),
            name: text(&server, "name").unwrap_or(server_id).to_string(),
            provider,
            agent: paired,
        });
    }
    Err(if known { Outcome::NotReady } else { Outcome::NoComputer })
}

async fn wait_for_message(host: &Arc<AgentHost>, agent_id: &str) -> bool {
    let deadline = tokio::time::Instant::now() + MESSAGE_WAIT;
    loop {
        if !waiting_messages(host, agent_id).is_empty() {
            return true;
        }
        if tokio::time::Instant::now() >= deadline || host.usage_limits().may_drain(agent_id) {
            return false;
        }
        tokio::time::sleep(MESSAGE_POLL).await;
    }
}

fn recent_chat(host: &Arc<AgentHost>, agent_id: &str) -> String {
    let Ok(snapshot) = crate::conversation::read(host, agent_id) else { return String::new() };
    let messages = snapshot.get("messages").and_then(Value::as_array).cloned().unwrap_or_default();
    let lines: Vec<String> = messages
        .iter()
        .filter(|message| !matches!(text(message, "status"), Some("queued" | "starting" | "streaming")))
        .filter_map(|message| {
            let who = match text(message, "author") {
                Some("user") => "User",
                Some("assistant") if crate::conversation::is_answer(message) => "Agent",
                _ => return None,
            };
            let body = js_trim(text(message, "text").unwrap_or_default());
            (!body.is_empty()).then(|| format!("{who}: {}", head(body, HISTORY_MESSAGE_CHARS)))
        })
        .collect();
    let start = lines.len().saturating_sub(HISTORY_MESSAGES);
    lines[start..].join("\n\n")
}

fn instructions(agent: &Value) -> String {
    let Some(workspace) = text(agent, "workspacePath") else { return String::new() };
    crate::instructions::read_text(workspace).map(|instructions| head(js_trim(&instructions), INSTRUCTIONS_CHARS)).unwrap_or_default()
}

fn handoff_message(host: &Arc<AgentHost>, agent_id: &str, agent: &Value, waiting: &[Waiting], new_agent: bool) -> String {
    let mut parts = vec![
        "[Handoff from another computer of the same user. The usage limit was reached there, so this message continues here. \
         You do not have the files, memories or tools of that computer. Answer with what you have, and say so when a task needs that computer.]"
            .to_string(),
    ];
    if new_agent {
        let instructions = instructions(agent);
        if !instructions.is_empty() {
            parts.push(format!("Instructions of the agent on that computer:\n{instructions}"));
        }
    }
    let history = recent_chat(host, agent_id);
    if !history.is_empty() {
        parts.push(format!("Recent chat on that computer (shortened):\n{history}"));
    }
    let attachments: usize = waiting.iter().map(|waiting| waiting.attachments).sum();
    if attachments > 0 {
        parts.push(format!("The user attached {attachments} file(s) there. They stay on that computer."));
    }
    let texts: Vec<&str> = waiting.iter().map(|waiting| waiting.text.as_str()).collect();
    if waiting.iter().any(|waiting| crate::plan_mode::is_marked(host, &waiting.delivery_id)) {
        parts.push(crate::plan_mode::NOTE.to_string());
    }
    parts.push(format!("The waiting message:\n{}", texts.join("\n\n")));
    head(&parts.join("\n\n"), MESSAGE_CHARS)
}

fn create_body(agent: &Value, provider: &str, message: &str, with_model: bool) -> Value {
    let name = text(agent, "name").unwrap_or("Agent");
    let description = text(agent, "description").filter(|value| !js_trim(value).is_empty()).unwrap_or(name);
    let mut body = Map::new();
    body.insert("name".into(), json!(name));
    body.insert("description".into(), json!(description));
    body.insert("avatarSeed".into(), agent.get("avatarSeed").cloned().unwrap_or_else(|| json!(name)));
    body.insert("avatarHue".into(), agent.get("avatarHue").cloned().unwrap_or(Value::Null));
    if let Some(color) = agent.get("avatarColor").filter(|color| !color.is_null()) {
        body.insert("avatarColor".into(), color.clone());
    }
    body.insert("initialMessage".into(), json!(message));
    body.insert("provider".into(), json!(provider));
    if with_model && text(agent, "provider") == Some(provider) {
        for key in ["model", "reasoningEffort"] {
            if let Some(value) = agent.get(key).filter(|value| value.is_string()) {
                body.insert(key.into(), value.clone());
            }
        }
    }
    Value::Object(body)
}

async fn conversation(host: &Arc<AgentHost>, server_id: &str, remote_id: &str) -> Option<Value> {
    let path = format!("/v1/agents/{remote_id}/conversation");
    host.services().servers().request(server_id, &path, RemoteRequestInit::default()).await.ok()
}

fn message_ids(conversation: &Value) -> HashSet<String> {
    conversation
        .get("messages")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|message| text(message, "id").map(str::to_string))
        .collect()
}

async fn send(host: &Arc<AgentHost>, target: &Handoff, agent: &Value, message: &str) -> Option<(String, HashSet<String>)> {
    let servers = host.services().servers();
    if let Some(remote_id) = target.agent.as_ref().and_then(|remote| text(remote, "id")) {
        let before = message_ids(&conversation(host, &target.server_id, remote_id).await?);
        let body = json!({ "text": message, "attachmentDraftIds": [], "replyToMessageId": null });
        let path = format!("/v1/agents/{remote_id}/messages");
        if let Err(error) = servers.request(&target.server_id, &path, RemoteRequestInit::post(body)).await {
            tracing::warn!(error = %error.message, "usage handoff: the message could not be sent");
            return None;
        }
        return Some((remote_id.to_string(), before));
    }
    for with_model in [true, false] {
        let body = create_body(agent, &target.provider, message, with_model);
        match servers.request(&target.server_id, "/v1/agents", RemoteRequestInit::post(body)).await {
            Ok(created) => return text(&created, "id").map(|id| (id.to_string(), HashSet::new())),
            Err(error) => tracing::warn!(error = %error.message, with_model, "usage handoff: the agent could not be made"),
        }
    }
    None
}

fn new_answers(conversation: &Value, before: &HashSet<String>) -> Vec<String> {
    let added: Vec<&Value> = conversation
        .get("messages")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter(|message| text(message, "id").is_some_and(|id| !before.contains(id)))
        .collect();
    let Some(sent) = added.iter().position(|message| text(message, "author") == Some("user")) else { return Vec::new() };
    if matches!(text(added[sent], "status"), Some("queued" | "starting")) {
        return Vec::new();
    }
    added[sent + 1..]
        .iter()
        .filter(|message| crate::conversation::is_answer(message) && text(message, "status") != Some("streaming"))
        .filter_map(|message| text(message, "text").map(|body| js_trim(body).to_string()))
        .collect()
}

/// Stops the run that the handoff message started on the other computer.
async fn stop_remote_run(host: &Arc<AgentHost>, server_id: &str, remote_id: &str) {
    let Some(snapshot) = conversation(host, server_id, remote_id).await else { return };
    let Some(turn_id) = text(&snapshot, "activeTurnId") else { return };
    let path = format!("/v1/agents/{remote_id}/interrupt");
    let body = json!({ "turnId": turn_id });
    if let Err(error) = host.services().servers().request(server_id, &path, RemoteRequestInit::post(body)).await {
        tracing::warn!(error = %error.message, "usage handoff: the run on the other computer could not be stopped");
    }
}

fn idle(conversation: &Value) -> bool {
    conversation.get("activeTurnId").is_none_or(Value::is_null)
}

/// The run of the sent message failed on the other computer: after the sent message, a message failed or was
/// interrupted, or the sent message's own delivery failed or was cancelled.
fn run_failed(conversation: &Value, before: &HashSet<String>) -> bool {
    let added: Vec<&Value> = conversation
        .get("messages")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter(|message| text(message, "id").is_some_and(|id| !before.contains(id)))
        .collect();
    let Some(sent) = added.iter().position(|message| text(message, "author") == Some("user")) else { return false };
    let delivery = added[sent].get("delivery").and_then(|delivery| text(delivery, "status"));
    matches!(delivery, Some("failed" | "cancelled"))
        || added[sent..].iter().any(|message| matches!(text(message, "status"), Some("failed" | "interrupted")))
}

/// How the wait for the other computer ended.
enum Wait {
    Answer(String),
    /// No answer: the run failed there, its usage ran out, or the time is over.
    Failed,
    /// The usage limit of this computer ended: the message runs here again.
    LocalReady,
}

/// The polls between two reads of the other computer's usage while it is idle with no answer (about 1 minute).
const USAGE_RECHECK_POLLS: u32 = 12;

async fn wait_for_answer(host: &Arc<AgentHost>, agent_id: &str, target: &Handoff, remote_id: &str, before: &HashSet<String>) -> Wait {
    let deadline = now_ms() + ANSWER_TIMEOUT_MS;
    let mut settled: Option<usize> = None;
    let mut idle_polls: u32 = 0;
    while now_ms() < deadline {
        tokio::time::sleep(POLL_INTERVAL).await;
        if host.usage_limits().may_drain(agent_id) {
            tracing::info!(agent_id, "usage handoff: the usage limit of this computer ended; the message runs here");
            return Wait::LocalReady;
        }
        let Some(snapshot) = conversation(host, &target.server_id, remote_id).await else { continue };
        let answers = new_answers(&snapshot, before);
        if !idle(&snapshot) {
            settled = None;
            idle_polls = 0;
            continue;
        }
        if answers.is_empty() {
            settled = None;
            if run_failed(&snapshot, before) {
                tracing::info!(agent_id, server_id = target.server_id.as_str(), "usage handoff: the run failed on the other computer");
                return Wait::Failed;
            }
            idle_polls += 1;
            if idle_polls % USAGE_RECHECK_POLLS == 0 {
                let path = "/v1/agents/usage";
                let usage = host.services().servers().request(&target.server_id, path, RemoteRequestInit::default()).await;
                if usage.is_ok_and(|usage| !provider_has_usage(&usage, &target.provider)) {
                    tracing::info!(agent_id, server_id = target.server_id.as_str(), "usage handoff: the other computer reached its usage limit");
                    return Wait::Failed;
                }
            }
            continue;
        }
        idle_polls = 0;
        if settled == Some(answers.len()) {
            return Wait::Answer(answers.join("\n\n"));
        }
        settled = Some(answers.len());
    }
    Wait::Failed
}

fn notice(host: &Arc<AgentHost>, agent_id: &str, body: String) {
    let message = json!({
        "id": format!("usage-handoff-{}", uuid::Uuid::new_v4()),
        "author": "system",
        "source": "system",
        "text": body,
        "createdAt": codebot_db::schema::iso_from_millis(codebot_db::schema::now_millis()),
        "status": "completed",
        "itemType": NOTICE_ITEM_TYPE,
    });
    if let Err(error) = crate::conversation::append_system_message(host, agent_id, message, EVENT_TYPE) {
        tracing::warn!(agent_id, error = %error.message, "usage handoff: a notice could not be added");
    }
}

fn refresh_chat(host: &Arc<AgentHost>, agent_id: &str) {
    let target = Target::Agent(agent_id.to_string());
    if let Err(error) = sync::edit_live(host, &target, sync::sync_mailbox_messages) {
        tracing::debug!(error = %error, "usage handoff: the chat could not be synced");
    }
    let _ = host.conversation().with(host, |runtime| runtime.emit_conversation(&target, Some("queue.message-updated"), None));
    sync::emit_queue(host, agent_id);
}

fn claim(host: &Arc<AgentHost>, agent_id: &str, waiting: Vec<Waiting>) -> Vec<Waiting> {
    let claimed: Vec<Waiting> = waiting
        .into_iter()
        .filter(|waiting| host.mailbox().with(|mailbox| mailbox.mark_starting(&waiting.delivery_id)).is_ok())
        .collect();
    refresh_chat(host, agent_id);
    claimed
}

fn release(host: &Arc<AgentHost>, agent_id: &str, claimed: &[Waiting]) {
    for waiting in claimed {
        if let Err(error) = host.mailbox().with(|mailbox| mailbox.restore_queued(&waiting.delivery_id)) {
            tracing::warn!(error = %error.message, "usage handoff: a message could not go back to the queue");
        }
    }
    refresh_chat(host, agent_id);
    crate::engine_routes::drain::schedule_drain_following(host, agent_id, false);
}

fn complete(host: &Arc<AgentHost>, agent_id: &str, claimed: &[Waiting], turn_id: &str) {
    for waiting in claimed {
        let marked = host.mailbox().with(|mailbox| {
            mailbox.mark_running(&waiting.delivery_id, turn_id)?;
            mailbox.mark_terminal(&waiting.delivery_id, "completed", None)
        });
        if let Err(error) = marked {
            tracing::warn!(error = %error.message, "usage handoff: a message could not be marked as answered");
        }
    }
    refresh_chat(host, agent_id);
}

async fn run(host: &Arc<AgentHost>, agent_id: &str) -> Outcome {
    let Ok(store) = host.store() else { return Outcome::Done };
    let Some(agent) = store.get(agent_id).map(Value::Object) else { return Outcome::Done };
    if !wait_for_message(host, agent_id).await {
        tracing::info!(agent_id, "usage handoff: no waiting message of the owner");
        return Outcome::Done;
    }
    let target = match find_target(host, &agent).await {
        Ok(target) => target,
        Err(outcome) => {
            tracing::info!(agent_id, "usage handoff: no other own computer can take the chat now");
            return outcome;
        }
    };
    tracing::info!(agent_id, server_id = target.server_id.as_str(), "usage handoff: the chat continues on another computer");
    if host.usage_limits().may_drain(agent_id) {
        return Outcome::Done;
    }
    let claimed = claim(host, agent_id, waiting_messages(host, agent_id));
    if claimed.is_empty() {
        return Outcome::Done;
    }
    let computer = target.name.clone();
    // A repeat try after a failure adds no second "started" notice.
    if state().failures.get(agent_id).copied().unwrap_or(0) == 0 {
        notice(host, agent_id, crate::texts::text_with("status.agent.usageHandoffStarted", &[("computer", computer.as_str().into())]));
    }
    let message = handoff_message(host, agent_id, &agent, &claimed, target.agent.is_none());
    let mut sent_to: Option<String> = None;
    let waited = match send(host, &target, &agent, &message).await {
        Some((remote_id, before)) => {
            let waited = wait_for_answer(host, agent_id, &target, &remote_id, &before).await;
            sent_to = Some(remote_id);
            waited
        }
        None => Wait::Failed,
    };
    if !matches!(waited, Wait::Answer(_))
        && let Some(remote_id) = sent_to.as_deref()
    {
        // The message goes back to the local queue: stop its run there, so that the next try does not send it twice.
        stop_remote_run(host, &target.server_id, remote_id).await;
    }
    let answer = match waited {
        Wait::Answer(answer) => answer,
        Wait::LocalReady => {
            release(host, agent_id, &claimed);
            return Outcome::Done;
        }
        Wait::Failed => {
            release(host, agent_id, &claimed);
            let tries = {
                let mut state = state();
                let tries = state.failures.entry(agent_id.to_string()).or_default();
                *tries += 1;
                *tries
            };
            if tries < MAX_FAILED_TRIES {
                return Outcome::Failed;
            }
            // One notice after the last try. Then a long pause with no timer.
            notice(host, agent_id, crate::texts::text_with("status.agent.usageHandoffFailed", &[("computer", computer.as_str().into())]));
            return Outcome::GiveUp;
        }
    };
    let turn_id = format!("usage-handoff-{}", uuid::Uuid::new_v4());
    complete(host, agent_id, &claimed, &turn_id);
    let provider = crate::providers::drivers::provider_name(&target.provider);
    let marker = crate::texts::text_with(
        "status.agent.usageHandoffAnswered",
        &[("computer", computer.as_str().into()), ("provider", provider.into())],
    );
    let message = json!({
        "id": format!("{turn_id}:answer"),
        "turnId": turn_id,
        "author": "assistant",
        "text": format!("_{marker}_\n\n{answer}"),
        "createdAt": codebot_db::schema::iso_from_millis(codebot_db::schema::now_millis()),
        "status": "completed",
        "itemType": "agentMessage",
        "usageHandoff": { "serverId": target.server_id, "computer": computer, "provider": target.provider },
    });
    if let Err(error) = crate::conversation::append_system_message(host, agent_id, message, EVENT_TYPE) {
        tracing::warn!(agent_id, error = %error.message, "usage handoff: the answer could not be added");
    }
    crate::engine_routes::drain::schedule_drain_following(host, agent_id, false);
    Outcome::Done
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_provider_has_usage_while_its_windows_are_open() {
        let usage = json!({ "limits": [
            { "id": "claude", "primary": { "usedPercent": 40 }, "secondary": { "usedPercent": 90 } },
            { "id": "codex", "primary": { "usedPercent": 100, "resetsAt": now_ms() + 60_000.0 } },
        ] });
        assert!(provider_has_usage(&usage, "claude"));
        assert!(!provider_has_usage(&usage, "codex"));
        assert!(provider_has_usage(&usage, "gemini"));
        let accounts = json!({ "limits": [
            { "id": "codex", "accountId": "a", "primary": { "usedPercent": 100, "resetsAt": now_ms() + 60_000.0 } },
            { "id": "codex", "accountId": "b", "primary": { "usedPercent": 10 } },
        ] });
        assert!(provider_has_usage(&accounts, "codex"));
        let reset = json!({ "limits": [{ "id": "codex", "primary": { "usedPercent": 100, "resetsAt": 1_000.0 } }] });
        assert!(provider_has_usage(&reset, "codex"));
    }

    #[test]
    fn a_known_computer_is_tried_again_soon_and_then_less_often() {
        assert_eq!(retry_pause_ms(0), 15_000.0);
        assert_eq!(retry_pause_ms(1), 30_000.0);
        assert_eq!(retry_pause_ms(3), 120_000.0);
        assert_eq!(retry_pause_ms(4), NO_TARGET_PAUSE_MS);
        assert_eq!(retry_pause_ms(u32::MAX), NO_TARGET_PAUSE_MS);
    }

    #[test]
    fn names_match_without_case_and_spaces() {
        assert!(same_name(" Ada ", "ada"));
        assert!(!same_name("Ada", "Bob"));
    }
}
