use crate::host::AgentHost;
use crate::mailbox::sync;
use crate::providers::failover::{pool_backup, usage_limit_backup};
use codebot_app_services::error::ServiceError;
use codebot_app_services::servers::{RemoteRequestInit, RemoteServers};
use codebot_runtime::conversation_runtime::Target;
use codebot_runtime::js_text::{js_trim, utf16_head, utf16_len};
use serde_json::{Map, Value, json};
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex, OnceLock, PoisonError};
use std::time::Duration;

const POLL_INTERVAL: Duration = Duration::from_secs(5);
const ANSWER_TIMEOUT: Duration = Duration::from_secs(45 * 60);
const STOP_TIMEOUT: Duration = Duration::from_secs(5 * 60);
const SEND_TIMEOUT: Duration = Duration::from_secs(10 * 60);
const MISSING_POLLS: u32 = 12;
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
const WAITING_CHARS: usize = 50_000;
const NOTICE_ITEM_TYPE: &str = "model-switch:usage-limit";
const EVENT_TYPE: &str = "thread.model-switched";
const OPEN_FILE: &str = "usage-handoffs.json";

#[derive(Default)]
struct State {
    running: HashSet<String>,
    paused_until: HashMap<String, f64>,
    retries: HashMap<String, u32>,
    failures: HashMap<String, u32>,
    told: HashMap<String, String>,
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
    if host.member_of_agent(agent_id).is_some() {
        tracing::info!(agent_id, "usage handoff: the agent of a member stays on this computer");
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

fn of_this_person(host: &Arc<AgentHost>, delivery: &Value) -> bool {
    let env = crate::tools::host_env::HostEnv::detached(host);
    text(delivery, "messageId").is_some_and(|id| crate::tools::turn::remote_member_in(&env, id).is_ok_and(|remote| !remote))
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
        .filter(|delivery| of_this_person(host, delivery))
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

#[derive(Clone, Copy)]
struct Limits {
    folders: bool,
    computer_use: bool,
}

impl Limits {
    fn of(host: &Arc<AgentHost>, agent: &Value) -> Self {
        Self {
            folders: crate::engine_routes::workspace::lock_enforced(host, agent),
            computer_use: agent.get("computerUse") == Some(&Value::Bool(false)),
        }
    }

    fn kept_by(self, paired: Option<&Value>) -> bool {
        let computer_use_off = paired.is_some_and(|remote| remote.get("computerUse") == Some(&Value::Bool(false)));
        !self.folders && (!self.computer_use || computer_use_off)
    }
}

async fn find_target(host: &Arc<AgentHost>, agent: &Value, limits: Limits) -> Result<Handoff, Outcome> {
    let servers = host.services().servers();
    let name = text(agent, "name").unwrap_or_default();
    let local_provider = text(agent, "provider").unwrap_or_default();
    let mut known = false;
    let mut limited = false;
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
        if !limits.kept_by(paired.as_ref()) {
            tracing::info!(server_id, "usage handoff: that computer cannot keep the limits of the agent");
            limited = true;
            continue;
        }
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
    if limited {
        tell_once(host, text(agent, "id").unwrap_or_default(), "status.agent.usageHandoffLimited");
    }
    Err(if known && !limited { Outcome::NotReady } else { Outcome::NoComputer })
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

fn reference_of(agent_id: &str, waiting: &[Waiting]) -> String {
    let first = waiting.first().map(|waiting| waiting.delivery_id.as_str()).unwrap_or_default();
    codebot_runtime::thread_lifecycle::ctx::sha256_hex(&format!("{agent_id}:{first}")).chars().take(10).collect()
}

fn mark(reference: &str) -> String {
    format!("[Handoff {reference} ")
}

fn header(reference: &str) -> String {
    format!(
        "{}from another computer of the same user. The usage limit was reached there, so this message continues here. \
         You do not have the files, memories or tools of that computer. Answer with what you have, and say so when a task needs that computer.]\n\n",
        mark(reference)
    )
}

fn waiting_text(waiting: &[Waiting]) -> String {
    waiting.iter().map(|waiting| waiting.text.as_str()).collect::<Vec<_>>().join("\n\n")
}

fn handoff_text(instructions: &str, history: &str, notes: &[String], waiting: &str) -> Option<String> {
    if utf16_len(waiting) > WAITING_CHARS {
        return None;
    }
    let mut parts = Vec::new();
    if !instructions.is_empty() {
        parts.push(format!("Instructions of the agent on that computer:\n{instructions}"));
    }
    parts.extend(notes.iter().cloned());
    parts.push(format!("The waiting message:\n{waiting}"));
    let room = MESSAGE_CHARS.saturating_sub(parts.iter().map(|part| utf16_len(part) + 2).sum());
    let mut lines: Vec<&str> = history.split("\n\n").filter(|line| !line.is_empty()).collect();
    while !lines.is_empty() && lines.iter().map(|line| utf16_len(line) + 2).sum::<usize>() + 100 > room {
        lines.remove(0);
    }
    if !lines.is_empty() {
        let at = usize::from(!instructions.is_empty());
        parts.insert(at, format!("Recent chat on that computer (shortened):\n{}", lines.join("\n\n")));
    }
    Some(parts.join("\n\n"))
}

fn handoff_body(host: &Arc<AgentHost>, agent_id: &str, agent: &Value, waiting: &[Waiting], new_agent: bool) -> Option<String> {
    let instructions = if new_agent { instructions(agent) } else { String::new() };
    let mut notes = Vec::new();
    let attachments: usize = waiting.iter().map(|waiting| waiting.attachments).sum();
    if attachments > 0 {
        notes.push(format!("The user attached {attachments} file(s) there. They stay on that computer."));
    }
    if waiting.iter().any(|waiting| crate::plan_mode::is_marked(host, &waiting.delivery_id)) {
        notes.push(crate::plan_mode::NOTE.to_string());
    }
    handoff_text(&instructions, &recent_chat(host, agent_id), &notes, &waiting_text(waiting))
}

fn create_body(agent: &Value, provider: &str, message: &str, with_model: bool, operation_id: &str) -> Value {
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
    body.insert("operationId".into(), json!(operation_id));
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

async fn conversation(servers: &dyn RemoteServers, server_id: &str, remote_id: &str) -> Option<Value> {
    let path = format!("/v1/agents/{remote_id}/conversation");
    servers.request(server_id, &path, RemoteRequestInit::default()).await.ok()
}

struct Seen {
    delivery_id: String,
    status: String,
    turn: Option<String>,
    active: bool,
    shared: bool,
    failed: bool,
    answers: Vec<String>,
    text: String,
}

impl Seen {
    fn never_ran(&self) -> bool {
        self.turn.is_none() && matches!(self.status.as_str(), "failed" | "cancelled")
    }
}

fn messages_of(conversation: &Value) -> &[Value] {
    conversation.get("messages").and_then(Value::as_array).map_or(&[], Vec::as_slice)
}

fn is_handoff(message: &Value, start: &str) -> bool {
    text(message, "author") == Some("user") && text(message, "text").is_some_and(|body| body.starts_with(start))
}

fn look(conversation: &Value, reference: &str) -> Option<Seen> {
    let messages = messages_of(conversation);
    let at = messages.iter().rposition(|message| is_handoff(message, &mark(reference)))?;
    let sent = &messages[at];
    let delivery = sent.get("delivery").unwrap_or(&Value::Null);
    let status = text(delivery, "status").or_else(|| text(sent, "status")).unwrap_or_default().to_string();
    let turn = text(sent, "turnId").filter(|turn| !turn.is_empty()).map(str::to_string);
    let active_turn = text(conversation, "activeTurnId");
    let active = status == "starting" || (active_turn.is_some() && (turn.is_none() || active_turn == turn.as_deref()));
    let asked = |message: &&Value| matches!(text(message, "author"), Some("user" | "agent"));
    let others: HashSet<&str> = messages
        .iter()
        .enumerate()
        .filter(|(index, message)| *index != at && asked(message))
        .filter_map(|(_, message)| text(message, "turnId"))
        .collect();
    let shared = turn.as_deref().is_some_and(|turn| others.contains(turn));
    let of_run = |index: usize, message: &Value| match (text(message, "turnId"), turn.as_deref()) {
        (Some(of), Some(turn)) if of == turn => true,
        (Some(of), _) => index > at && !others.contains(of),
        (None, _) => index > at,
    };
    let run: Vec<&Value> = messages
        .iter()
        .enumerate()
        .filter(|(index, message)| *index != at && of_run(*index, message) && !asked(message))
        .map(|(_, message)| message)
        .collect();
    let failed = matches!(status.as_str(), "failed" | "cancelled" | "interrupted")
        || run.iter().any(|message| matches!(text(message, "status"), Some("failed" | "interrupted")));
    let answers = run
        .iter()
        .filter(|message| crate::conversation::is_answer(message) && text(message, "status") != Some("streaming"))
        .filter_map(|message| text(message, "text").map(|body| js_trim(body).to_string()))
        .collect();
    Some(Seen {
        delivery_id: text(delivery, "id").or_else(|| text(sent, "id")).unwrap_or_default().to_string(),
        status,
        turn,
        active,
        shared,
        failed,
        answers,
        text: text(sent, "text").unwrap_or_default().to_string(),
    })
}

struct Sent {
    remote_id: String,
    reference: String,
    text: String,
}

enum Delivery {
    Sent(Sent),
    Refused,
    Unknown,
}

fn answered(error: &ServiceError) -> bool {
    error.reference.as_deref().is_some_and(|reference| reference.starts_with("http/4") && !reference.starts_with("http/408"))
}

async fn remote_agent_id(servers: &dyn RemoteServers, target: &Handoff, name: &str) -> Result<Option<String>, ()> {
    if let Some(id) = target.agent.as_ref().and_then(|remote| text(remote, "id")) {
        return Ok(Some(id.to_string()));
    }
    let answer = servers.request(&target.server_id, "/v1/agents", RemoteRequestInit::default()).await.map_err(|_| ())?;
    let agents = remote_agents(&answer);
    let made = agents.iter().find(|remote| same_name(text(remote, "name").unwrap_or(""), name));
    Ok(made.and_then(|remote| text(remote, "id")).map(str::to_string))
}

async fn locate(servers: &dyn RemoteServers, target: &Handoff, name: &str, base: &str) -> Result<(usize, Option<Sent>), ()> {
    let Some(remote_id) = remote_agent_id(servers, target, name).await? else { return Ok((0, None)) };
    let conversation = conversation(servers, &target.server_id, &remote_id).await.ok_or(())?;
    let start = format!("[Handoff {base}-");
    let tries: Vec<&Value> = messages_of(&conversation).iter().filter(|message| is_handoff(message, &start)).collect();
    let last = tries.last().and_then(|message| text(message, "text")?.strip_prefix("[Handoff ")?.split(' ').next());
    let sent = last.and_then(|reference| {
        let seen = look(&conversation, reference).filter(|seen| !seen.never_ran())?;
        Some(Sent { remote_id, reference: reference.to_string(), text: seen.text })
    });
    Ok((tries.len(), sent))
}

async fn deliver(servers: &dyn RemoteServers, target: &Handoff, agent: &Value, base: &str, body: &str) -> Delivery {
    let name = text(agent, "name").unwrap_or_default();
    let remote_id = target.agent.as_ref().and_then(|remote| text(remote, "id"));
    let send_id = uuid::Uuid::new_v4().to_string();
    let started = tokio::time::Instant::now();
    let reference = match locate(servers, target, name, base).await {
        Ok((_, Some(sent))) => return Delivery::Sent(sent),
        Ok((tries, None)) => format!("{base}-{}", tries + 1),
        Err(()) => return Delivery::Refused,
    };
    let message = format!("{}{body}", header(&reference));
    let mut with_model = true;
    loop {
        let (path, request) = match remote_id {
            Some(id) => (
                format!("/v1/agents/{id}/messages"),
                json!({ "text": message, "attachmentDraftIds": [], "replyToMessageId": null, "clientMessageId": send_id, "busyMessageMode": "queue" }),
            ),
            None => ("/v1/agents".to_string(), create_body(agent, &target.provider, &message, with_model, &send_id)),
        };
        let refused = match servers.request(&target.server_id, &path, RemoteRequestInit::post(request)).await {
            Ok(answer) => {
                if let Some(id) = remote_id.or_else(|| text(&answer, "id")) {
                    return Delivery::Sent(Sent { remote_id: id.to_string(), reference, text: message });
                }
                false
            }
            Err(error) => {
                tracing::warn!(error = %error.message, with_model, "usage handoff: the message was not accepted");
                answered(&error)
            }
        };
        match locate(servers, target, name, base).await {
            Ok((_, Some(sent))) => return Delivery::Sent(sent),
            Ok((_, None)) if refused && remote_id.is_none() && with_model => {
                with_model = false;
                continue;
            }
            Ok((_, None)) if refused => return Delivery::Refused,
            _ => {}
        }
        if started.elapsed() >= SEND_TIMEOUT {
            return Delivery::Unknown;
        }
        tokio::time::sleep(POLL_INTERVAL).await;
    }
}

async fn tell_remote(servers: &dyn RemoteServers, server_id: &str, remote_id: &str, action: &str, body: Value) -> bool {
    let path = format!("/v1/agents/{remote_id}/{action}");
    match servers.request(server_id, &path, RemoteRequestInit::post(body)).await {
        Ok(_) => true,
        Err(error) => {
            tracing::warn!(error = %error.message, action, "usage handoff: the other computer refused a call");
            false
        }
    }
}

enum Wait {
    Answer(String),
    NotRun,
    Unfinished,
}

/// The polls between two reads of the other computer's usage while it is idle with no answer (about 1 minute).
const USAGE_RECHECK_POLLS: u32 = 12;

async fn usage_spent(servers: &dyn RemoteServers, target: &Handoff) -> bool {
    let usage = servers.request(&target.server_id, "/v1/agents/usage", RemoteRequestInit::default()).await;
    usage.is_ok_and(|usage| !provider_has_usage(&usage, &target.provider))
}

async fn wait_for_answer(
    servers: &dyn RemoteServers,
    local_ready: &(dyn Fn() -> bool + Send + Sync),
    target: &Handoff,
    sent: &Sent,
) -> Wait {
    let started = tokio::time::Instant::now();
    let (mut settled, mut missing, mut quiet, mut waited) = (None, 0, 0, 0);
    let (mut withdrawn, mut interrupted) = (false, false);
    while started.elapsed() < ANSWER_TIMEOUT + STOP_TIMEOUT {
        tokio::time::sleep(POLL_INTERVAL).await;
        let late = started.elapsed() >= ANSWER_TIMEOUT;
        let Some(snapshot) = conversation(servers, &target.server_id, &sent.remote_id).await else { continue };
        let Some(seen) = look(&snapshot, &sent.reference) else {
            missing += 1;
            if withdrawn {
                return Wait::NotRun;
            }
            if missing >= MISSING_POLLS {
                return Wait::Unfinished;
            }
            continue;
        };
        missing = 0;
        if seen.never_ran() {
            return if withdrawn || seen.status == "failed" { Wait::NotRun } else { Wait::Unfinished };
        }
        if seen.status == "queued" {
            waited += 1;
            if late || local_ready() || (waited % USAGE_RECHECK_POLLS == 0 && usage_spent(servers, target).await) {
                let body = json!({ "deliveryId": seen.delivery_id });
                withdrawn |= tell_remote(servers, &target.server_id, &sent.remote_id, "queue/cancel", body).await;
            }
            continue;
        }
        if seen.active {
            (settled, quiet) = (None, 0);
            if late
                && !seen.shared
                && !interrupted
                && let Some(turn) = &seen.turn
            {
                interrupted = tell_remote(servers, &target.server_id, &sent.remote_id, "interrupt", json!({ "turnId": turn })).await;
            }
            continue;
        }
        if interrupted {
            return Wait::Unfinished;
        }
        if seen.answers.is_empty() {
            quiet += 1;
            if seen.failed || quiet >= MISSING_POLLS {
                return Wait::Unfinished;
            }
            continue;
        }
        if settled == Some(seen.answers.len()) {
            return Wait::Answer(seen.answers.join("\n\n"));
        }
        settled = Some(seen.answers.len());
    }
    Wait::Unfinished
}

fn tell_once(host: &Arc<AgentHost>, agent_id: &str, key: &str) {
    let Some(first) = waiting_messages(host, agent_id).into_iter().next() else { return };
    let told = format!("{key}:{}", first.delivery_id);
    if state().told.insert(agent_id.to_string(), told.clone()).as_ref() != Some(&told) {
        notice(host, agent_id, crate::texts::text(key));
    }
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

fn read_open(host: &AgentHost) -> Map<String, Value> {
    let path = host.user_data().join(OPEN_FILE);
    std::fs::read(path).ok().and_then(|content| serde_json::from_slice(&content).ok()).unwrap_or_default()
}

fn change_open(host: &AgentHost, change: impl FnOnce(&mut Map<String, Value>)) -> bool {
    static CHANGES: Mutex<()> = Mutex::new(());
    let _one_at_a_time = CHANGES.lock().unwrap_or_else(PoisonError::into_inner);
    let before = read_open(host);
    let mut open = before.clone();
    change(&mut open);
    if open == before {
        return true;
    }
    let saved = crate::files::write_json_atomically(&host.user_data().join(OPEN_FILE), &Value::Object(open), true);
    if let Err(error) = &saved {
        tracing::warn!(%error, "usage handoff: the list of open handoffs was not saved");
    }
    saved.is_ok()
}

fn note_open(host: &AgentHost, agent_id: &str, computer: &str, claimed: &[Waiting]) -> bool {
    let ids: Vec<&str> = claimed.iter().map(|waiting| waiting.delivery_id.as_str()).collect();
    change_open(host, |open| {
        open.insert(agent_id.to_string(), json!({ "computer": computer, "deliveries": ids }));
    })
}

fn forget_open(host: &AgentHost, agent_id: &str) {
    change_open(host, |open| {
        open.remove(agent_id);
    });
}

fn deliveries_of(handoff: &Value) -> impl Iterator<Item = &str> {
    handoff.get("deliveries").and_then(Value::as_array).into_iter().flatten().filter_map(Value::as_str)
}

pub fn handed_over(host: &AgentHost) -> HashSet<String> {
    read_open(host).values().flat_map(deliveries_of).map(str::to_string).collect()
}

fn has_no_turn_yet(host: &AgentHost, delivery_id: &str) -> bool {
    let context = host.mailbox().with(|mailbox| mailbox.get_delivery(delivery_id)).ok().flatten().unwrap_or_default();
    let delivery = &context["delivery"];
    delivery["status"] == "starting" && delivery["turnId"].as_str().is_none_or(str::is_empty)
}

pub fn end_after_restart(host: &Arc<AgentHost>) -> Vec<(String, String)> {
    let mut ended = Vec::new();
    for (agent_id, handoff) in read_open(host) {
        let ids: Vec<&str> = deliveries_of(&handoff).filter(|id| has_no_turn_yet(host, id)).collect();
        if ids.is_empty() {
            continue;
        }
        let computer = text(&handoff, "computer").unwrap_or_default();
        let reason = crate::texts::text_with("status.agent.usageHandoffUnfinished", &[("computer", computer.into())]);
        fail_deliveries(host, &ids, &reason);
        ended.push((agent_id, reason));
    }
    change_open(host, Map::clear);
    ended
}

pub fn tell_after_restart(host: &Arc<AgentHost>, ended: Vec<(String, String)>) {
    for (agent_id, reason) in ended {
        refresh_chat(host, &agent_id);
        notice(host, &agent_id, reason);
    }
}

fn end_unfinished(host: &Arc<AgentHost>, agent_id: &str, claimed: &[Waiting], reason: &str) {
    let ids: Vec<&str> = claimed.iter().map(|waiting| waiting.delivery_id.as_str()).collect();
    fail_deliveries(host, &ids, reason);
    refresh_chat(host, agent_id);
}

fn fail_deliveries(host: &AgentHost, ids: &[&str], reason: &str) {
    let turn_id = format!("usage-handoff-{}", uuid::Uuid::new_v4());
    for id in ids {
        let marked = host.mailbox().with(|mailbox| {
            mailbox.mark_running(id, &turn_id)?;
            mailbox.mark_terminal(id, "failed", Some(reason))
        });
        if let Err(error) = marked {
            tracing::warn!(error = %error.message, "usage handoff: a message could not be ended");
        }
    }
}

async fn run(host: &Arc<AgentHost>, agent_id: &str) -> Outcome {
    let Ok(store) = host.store() else { return Outcome::Done };
    let Some(agent) = store.get(agent_id).map(Value::Object) else { return Outcome::Done };
    if !wait_for_message(host, agent_id).await {
        tracing::info!(agent_id, "usage handoff: no waiting message of the owner");
        return Outcome::Done;
    }
    let target = match find_target(host, &agent, Limits::of(host, &agent)).await {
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
    let waiting = waiting_messages(host, agent_id);
    if utf16_len(&waiting_text(&waiting)) > WAITING_CHARS {
        tell_once(host, agent_id, "status.agent.usageHandoffTooLong");
        return Outcome::NoComputer;
    }
    let mut claimed = claim(host, agent_id, waiting);
    let Some(body) = handoff_body(host, agent_id, &agent, &claimed, target.agent.is_none()).filter(|_| !claimed.is_empty()) else {
        release(host, agent_id, &claimed);
        return Outcome::Done;
    };
    let computer = target.name.clone();
    if !note_open(host, agent_id, &computer, &claimed) {
        forget_open(host, agent_id);
        release(host, agent_id, &claimed);
        return Outcome::NoComputer;
    }
    let told = |key: &str| crate::texts::text_with(key, &[("computer", computer.as_str().into())]);
    // A repeat try after a failure adds no second "started" notice.
    if state().failures.get(agent_id).copied().unwrap_or(0) == 0 {
        notice(host, agent_id, told("status.agent.usageHandoffStarted"));
    }
    let servers = host.services().servers();
    let local_ready = || host.usage_limits().may_drain(agent_id);
    let waited = match deliver(servers.as_ref(), &target, &agent, &reference_of(agent_id, &claimed), &body).await {
        Delivery::Sent(sent) => {
            let (carried, later): (Vec<Waiting>, Vec<Waiting>) =
                claimed.into_iter().partition(|waiting| sent.text.contains(js_trim(&waiting.text)));
            claimed = carried;
            if !later.is_empty() {
                note_open(host, agent_id, &computer, &claimed);
                release(host, agent_id, &later);
            }
            wait_for_answer(servers.as_ref(), &local_ready, &target, &sent).await
        }
        Delivery::Refused => Wait::NotRun,
        Delivery::Unknown => Wait::Unfinished,
    };
    let answer = match waited {
        Wait::Answer(answer) => answer,
        Wait::Unfinished => {
            let reason = told("status.agent.usageHandoffUnfinished");
            end_unfinished(host, agent_id, &claimed, &reason);
            forget_open(host, agent_id);
            notice(host, agent_id, reason);
            crate::engine_routes::drain::schedule_drain_following(host, agent_id, false);
            return Outcome::Done;
        }
        Wait::NotRun => {
            forget_open(host, agent_id);
            release(host, agent_id, &claimed);
            if local_ready() {
                return Outcome::Done;
            }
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
            notice(host, agent_id, told("status.agent.usageHandoffFailed"));
            return Outcome::GiveUp;
        }
    };
    let turn_id = format!("usage-handoff-{}", uuid::Uuid::new_v4());
    complete(host, agent_id, &claimed, &turn_id);
    forget_open(host, agent_id);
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

    type Answers = Box<dyn FnMut(&str, Option<&Value>) -> Result<Value, ServiceError> + Send>;

    struct Computer {
        answers: Mutex<Answers>,
        sent: Mutex<Vec<(String, Value)>>,
    }

    impl Computer {
        fn new(answers: impl FnMut(&str, Option<&Value>) -> Result<Value, ServiceError> + Send + 'static) -> Self {
            Self { answers: Mutex::new(Box::new(answers)), sent: Mutex::default() }
        }

        fn sent(&self, action: &str) -> Vec<Value> {
            self.sent.lock().unwrap().iter().filter(|(path, _)| path.ends_with(action)).map(|(_, body)| body.clone()).collect()
        }
    }

    #[async_trait::async_trait]
    impl RemoteServers for Computer {
        async fn request(&self, _server_id: &str, path: &str, init: RemoteRequestInit) -> Result<Value, ServiceError> {
            if let Some(body) = &init.body {
                self.sent.lock().unwrap().push((path.to_string(), body.clone()));
            }
            let mut answers = self.answers.lock().unwrap();
            (*answers)(path, init.body.as_ref())
        }
    }

    fn target(paired: bool) -> Handoff {
        Handoff {
            server_id: "s1".into(),
            name: "Studio".into(),
            provider: "claude".into(),
            agent: paired.then(|| json!({ "id": "r1", "name": "Ada" })),
        }
    }

    fn sent() -> Sent {
        Sent { remote_id: "r1".into(), reference: "ref-1".into(), text: header("ref-1") }
    }

    fn handed(status: &str, turn: Option<&str>) -> Value {
        json!({ "id": "d9", "author": "user", "text": format!("{}hello", header("ref-1")), "turnId": turn, "delivery": { "id": "d9", "status": status } })
    }

    fn own_work() -> Value {
        json!({ "id": "d1", "author": "user", "text": "my own work", "turnId": "own-turn", "delivery": { "id": "d1", "status": "running" } })
    }

    fn answer(turn: &str) -> Value {
        json!({ "id": format!("a-{turn}"), "author": "assistant", "text": "done", "turnId": turn, "status": "completed" })
    }

    fn timed_out() -> ServiceError {
        ServiceError::with_reference("timeout", "error/TimeoutError")
    }

    #[tokio::test(start_paused = true)]
    async fn a_waiting_handoff_is_withdrawn_and_other_work_goes_on() {
        let mut cancelled = false;
        let computer = Computer::new(move |path, _| {
            cancelled |= path.ends_with("queue/cancel");
            let messages = if cancelled { vec![own_work()] } else { vec![own_work(), handed("queued", None)] };
            Ok(json!({ "activeTurnId": "own-turn", "messages": messages }))
        });
        let waited = wait_for_answer(&computer, &|| true, &target(true), &sent()).await;
        assert!(matches!(waited, Wait::NotRun));
        assert_eq!(computer.sent("queue/cancel"), [json!({ "deliveryId": "d9" })]);
        assert!(computer.sent("interrupt").is_empty());
    }

    #[tokio::test(start_paused = true)]
    async fn a_handoff_that_runs_ends_there_also_when_this_computer_is_ready_again() {
        let mut polls = 0;
        let computer = Computer::new(move |_, _| {
            polls += 1;
            let turn = "turn-9";
            Ok(if polls < 4 {
                json!({ "activeTurnId": turn, "messages": [handed("running", Some(turn))] })
            } else {
                json!({ "activeTurnId": null, "messages": [handed("completed", Some(turn)), answer(turn)] })
            })
        });
        let waited = wait_for_answer(&computer, &|| true, &target(true), &sent()).await;
        assert!(matches!(waited, Wait::Answer(text) if text == "done"));
        assert!(computer.sent("").is_empty());
    }

    #[tokio::test(start_paused = true)]
    async fn a_run_that_never_ends_is_stopped_only_when_it_has_no_other_message() {
        for shared in [false, true] {
            let computer = Computer::new(move |_, _| {
                let mut messages = vec![handed("running", Some("turn-9"))];
                if shared {
                    messages.push(json!({ "id": "d2", "author": "user", "text": "and this", "turnId": "turn-9" }));
                }
                Ok(json!({ "activeTurnId": "turn-9", "messages": messages }))
            });
            let waited = wait_for_answer(&computer, &|| false, &target(true), &sent()).await;
            assert!(matches!(waited, Wait::Unfinished));
            assert_eq!(computer.sent("interrupt").len(), usize::from(!shared));
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_late_answer_gives_one_message_and_one_agent() {
        for paired in [true, false] {
            let mut taken: Option<String> = None;
            let computer = Computer::new(move |path, body| {
                if let Some(body) = body {
                    let text = body.get("text").or_else(|| body.get("initialMessage")).and_then(Value::as_str);
                    taken = text.map(str::to_string);
                    return Err(timed_out());
                }
                if path == "/v1/agents" {
                    return Ok(json!(if taken.is_some() { vec![json!({ "id": "r1", "name": "Ada" })] } else { Vec::new() }));
                }
                let messages: Vec<Value> = taken.iter().map(|text| json!({ "id": "d9", "author": "user", "text": text })).collect();
                Ok(json!({ "messages": messages }))
            });
            let delivery = deliver(&computer, &target(paired), &json!({ "name": "Ada" }), "base", "hello").await;
            assert!(matches!(delivery, Delivery::Sent(sent) if sent.remote_id == "r1" && sent.reference == "base-1"));
            assert_eq!(computer.sent.lock().unwrap().len(), 1);
        }
    }

    #[tokio::test(start_paused = true)]
    async fn every_try_has_the_same_id_and_an_unknown_end_is_not_a_refusal() {
        for paired in [true, false] {
            let computer = Computer::new(|path, body| {
                if body.is_some() {
                    return Err(timed_out());
                }
                Ok(if path == "/v1/agents" { json!([]) } else { json!({ "messages": [] }) })
            });
            let delivery = deliver(&computer, &target(paired), &json!({ "name": "Ada" }), "base", "hello").await;
            assert!(matches!(delivery, Delivery::Unknown));
            let key = if paired { "clientMessageId" } else { "operationId" };
            let ids: HashSet<String> = computer.sent("").iter().map(|body| body[key].as_str().unwrap().to_string()).collect();
            assert_eq!(ids.len(), 1);
        }
    }

    #[tokio::test(start_paused = true)]
    async fn an_error_of_the_other_computer_is_not_a_refusal() {
        for status in ["http/500", "http/502", "http/503", "http/408"] {
            let computer = Computer::new(move |_, body| match body {
                Some(_) => Err(ServiceError::with_reference("no", status)),
                None => Ok(json!({ "messages": [] })),
            });
            let delivery = deliver(&computer, &target(true), &json!({ "name": "Ada" }), "base", "hello").await;
            assert!(matches!(delivery, Delivery::Unknown), "{status}");
        }
        assert!(answered(&ServiceError::with_reference("no", "http/403")));
    }

    #[tokio::test(start_paused = true)]
    async fn a_clear_refusal_tries_a_new_agent_without_the_model_and_then_stops() {
        let computer = Computer::new(|_, body| match body {
            Some(_) => Err(ServiceError::with_reference("no", "http/400")),
            None => Ok(json!([])),
        });
        let agent = json!({ "name": "Ada", "provider": "claude", "model": "opus" });
        assert!(matches!(deliver(&computer, &target(false), &agent, "base", "hello").await, Delivery::Refused));
        let models: Vec<bool> = computer.sent("/v1/agents").iter().map(|body| body.get("model").is_some()).collect();
        assert_eq!(models, [true, false]);
    }

    #[test]
    fn a_limited_agent_stays_on_its_computer() {
        let open = Limits { folders: false, computer_use: false };
        assert!(open.kept_by(None) && open.kept_by(Some(&json!({}))));
        let folders = Limits { folders: true, computer_use: false };
        assert!(!folders.kept_by(None) && !folders.kept_by(Some(&json!({}))));
        let screen = Limits { folders: false, computer_use: true };
        assert!(!screen.kept_by(None) && !screen.kept_by(Some(&json!({ "computerUse": true }))));
        assert!(screen.kept_by(Some(&json!({ "computerUse": false }))));
    }

    #[test]
    fn the_waiting_message_is_never_cut() {
        let waiting = "w".repeat(WAITING_CHARS);
        let history = vec!["User: before".repeat(100); 12].join("\n\n");
        let text = handoff_text(&"i".repeat(INSTRUCTIONS_CHARS), &history, &[], &waiting).unwrap();
        assert!(text.ends_with(&waiting) && utf16_len(&text) <= MESSAGE_CHARS);
        assert!(handoff_text("", &history, &[], "short").unwrap().contains("User: before"));
        assert!(handoff_text("", "", &[], &"w".repeat(WAITING_CHARS + 1)).is_none());
    }

    #[test]
    fn names_match_without_case_and_spaces() {
        assert!(same_name(" Ada ", "ada"));
        assert!(!same_name("Ada", "Bob"));
    }
}
