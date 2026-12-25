use crate::delivery::{SendMessageInput, send_message};
use crate::error::{AgentError, AgentResult};
use crate::host::AgentHost;
use crate::request::{IDENTIFIER_LIMIT, object, require_string, scoped_payload};
use codebot_bridge::server::Registry;
use codebot_runtime::js_text::{js_trim, utf16_len};
use codebot_workflows::schedule::to_iso;
use codebot_workflows::scheduler::{BoxFuture, Cause};
use codebot_workflows::timer::{DueSource, RoutineTimer, system_clock};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, Weak};

pub const LIST_CHECKERS: &str = "agent:checker:list";
pub const START_CHECKER: &str = "agent:checker:start";
pub const CONTROL_CHECKER: &str = "agent:checker:control";

pub const METHODS: &[&str] = &[LIST_CHECKERS, START_CHECKER, CONTROL_CHECKER];

pub const DONE_MARKER: &str = "CHECKER_DONE";
pub const MESSAGE_LIMIT: usize = 4_000;
pub const MIN_INTERVAL_MINUTES: u32 = 1;
pub const MAX_INTERVAL_MINUTES: u32 = 1_440;
pub const MAX_HOURS: u32 = 72;
pub const MAX_MESSAGES: u32 = 200;
pub const DONE_ONLY_HOURS: u32 = 24;
pub const DONE_ONLY_MESSAGES: u32 = 100;
pub const COUNT_ONLY_HOURS: u32 = 168;
pub const RUNNING_LIMIT: usize = 5;
const ENDED_KEPT: usize = 10;
const SEND_FAILURE_LIMIT: u32 = 3;
const BUSY_RETRY_MS: i64 = 15_000;
const MINUTE_MS: i64 = 60_000;
const HOUR_MS: i64 = 3_600_000;
const CHECKERS_FILE: &str = "agent-checkers.json";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum CheckerStatus {
    Running,
    Paused,
    Ended,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum EndReason {
    Done,
    Count,
    Time,
    Stopped,
    Access,
    SendFailed,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Checker {
    pub id: String,
    pub agent_id: String,
    pub message: String,
    pub interval_minutes: u32,
    pub on_done: bool,
    pub hours: Option<u32>,
    pub count: Option<u32>,
    pub max_messages: u32,
    pub sent: u32,
    pub ends_at: i64,
    pub next_at: i64,
    pub status: CheckerStatus,
    pub end_reason: Option<EndReason>,
    pub ended_at: Option<i64>,
    pub paused_at: Option<i64>,
    pub creator: Option<Value>,
    pub last_delivery_id: Option<String>,
    pub failures: u32,
}

impl Checker {
    fn end(&mut self, reason: EndReason, now: i64) {
        self.status = CheckerStatus::Ended;
        self.end_reason = Some(reason);
        self.ended_at = Some(now);
    }

    fn interval_ms(&self) -> i64 {
        i64::from(self.interval_minutes) * MINUTE_MS
    }

    pub fn message_text(&self, number: u32) -> String {
        let header = match self.count {
            Some(count) => format!("Checker · message {number} of {count}"),
            None => format!("Checker · message {number}"),
        };
        let done = if self.on_done {
            format!(
                "\n\nIf the work is completely done and nothing is left, end your reply with {DONE_MARKER} on its own line. If something is left, continue the work and do not write that word."
            )
        } else {
            String::new()
        };
        format!("{header}\n\n{}{done}", self.message)
    }

    fn view(&self, now: i64) -> Value {
        let running = self.status == CheckerStatus::Running;
        json!({
            "id": self.id,
            "agentId": self.agent_id,
            "message": self.message,
            "intervalMinutes": self.interval_minutes,
            "onDone": self.on_done,
            "hours": self.hours,
            "count": self.count,
            "maxMessages": self.max_messages,
            "sent": self.sent,
            "endsAt": to_iso(self.ends_at),
            "nextAt": (running && self.sent < self.max_messages).then(|| to_iso(self.next_at)),
            "waiting": running && self.next_at <= now,
            "status": self.status,
            "endReason": self.end_reason,
            "endedAt": self.ended_at.map(to_iso),
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Step {
    Nothing,
    Wait,
    End(EndReason),
    Send,
}

pub fn step(checker: &Checker, now: i64, busy: bool) -> Step {
    if checker.status != CheckerStatus::Running {
        return Step::Nothing;
    }
    if now >= checker.ends_at {
        return Step::End(EndReason::Time);
    }
    if checker.sent >= checker.max_messages {
        return if busy { Step::Wait } else { Step::End(EndReason::Count) };
    }
    if now < checker.next_at {
        return Step::Nothing;
    }
    if busy { Step::Wait } else { Step::Send }
}

pub fn says_done(answer: &str) -> bool {
    answer
        .lines()
        .rev()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .is_some_and(|line| line.trim_matches(['*', '_', '`', '.', '!', ' ']) == DONE_MARKER)
}

#[derive(Default)]
struct State {
    list: Option<Vec<Checker>>,
    retry_at: HashMap<String, i64>,
}

#[derive(Default)]
pub struct Checkers {
    state: Mutex<State>,
    ticking: tokio::sync::Mutex<()>,
    timer: Mutex<Option<RoutineTimer>>,
}

impl Checkers {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn arm(&self) {
        if let Some(timer) = self.timer.lock().unwrap_or_else(PoisonError::into_inner).as_ref() {
            timer.arm();
        }
    }
}

fn file_path(host: &AgentHost) -> PathBuf {
    host.user_data().join(CHECKERS_FILE)
}

fn read_file(host: &AgentHost) -> Vec<Checker> {
    let Ok(text) = std::fs::read_to_string(file_path(host)) else { return Vec::new() };
    let Ok(entries) = serde_json::from_str::<Vec<Value>>(&text) else { return Vec::new() };
    entries.into_iter().filter_map(|entry| serde_json::from_value(entry).ok()).collect()
}

fn write_file(host: &AgentHost, list: &[Checker]) {
    let path = file_path(host);
    let temporary = path.with_extension("json.tmp");
    let written = serde_json::to_vec_pretty(list)
        .map_err(std::io::Error::other)
        .and_then(|bytes| std::fs::write(&temporary, bytes))
        .and_then(|()| std::fs::rename(&temporary, &path));
    if let Err(error) = written {
        tracing::warn!(%error, "The checkers were not saved.");
    }
}

fn with_list<T>(host: &AgentHost, change: impl FnOnce(&mut Vec<Checker>) -> T) -> T {
    let mut state = host.checkers().lock();
    let list = state.list.get_or_insert_with(|| read_file(host));
    let before = list.clone();
    let result = change(list);
    if *list != before {
        write_file(host, list);
    }
    result
}

fn find(host: &AgentHost, id: &str) -> Option<Checker> {
    with_list(host, |list| list.iter().find(|checker| checker.id == id).cloned())
}

fn change(host: &AgentHost, id: &str, work: impl FnOnce(&mut Checker)) -> Option<Checker> {
    with_list(host, |list| {
        let checker = list.iter_mut().find(|checker| checker.id == id)?;
        work(checker);
        let changed = checker.clone();
        trim_ended(list, &changed.agent_id);
        Some(changed)
    })
}

fn trim_ended(list: &mut Vec<Checker>, agent_id: &str) {
    let mut ended: Vec<(i64, String)> = list
        .iter()
        .filter(|checker| checker.agent_id == agent_id && checker.status == CheckerStatus::Ended)
        .map(|checker| (checker.ended_at.unwrap_or_default(), checker.id.clone()))
        .collect();
    ended.sort_by(|left, right| right.cmp(left));
    let old: Vec<String> = ended.into_iter().skip(ENDED_KEPT).map(|(_, id)| id).collect();
    list.retain(|checker| !old.contains(&checker.id));
}

fn end(host: &AgentHost, id: &str, reason: EndReason, now: i64) {
    change(host, id, |checker| {
        if checker.status != CheckerStatus::Ended {
            checker.end(reason, now);
        }
    });
}

pub fn view(host: &AgentHost, agent_id: &str) -> Value {
    let now = system_clock();
    let mut checkers = with_list(host, |list| list.iter().filter(|checker| checker.agent_id == agent_id).cloned().collect::<Vec<_>>());
    checkers.sort_by_key(|checker| (checker.status == CheckerStatus::Ended, -checker.ended_at.unwrap_or(checker.ends_at)));
    json!({ "checkers": checkers.iter().map(|checker| checker.view(now)).collect::<Vec<_>>() })
}

fn busy(host: &Arc<AgentHost>, agent_id: &str) -> bool {
    let held = !host.usage_limits().may_drain(agent_id) && crate::providers::failover::waits_for_limit(host, agent_id);
    if crate::goals::waiting_for_user(host, agent_id).is_some() || held {
        return true;
    }
    let queue = crate::mailbox::channels::list_queue(host, agent_id);
    let open = queue.get("deliveries").and_then(Value::as_array).is_some_and(|deliveries| {
        deliveries.iter().any(|delivery| {
            matches!(delivery.get("status").and_then(Value::as_str), Some("queued" | "starting" | "running"))
        })
    });
    if open {
        return true;
    }
    let Some(thread_id) = crate::goals::main_thread_of(host, agent_id) else { return false };
    crate::routines::ensure_snapshot(host, agent_id, Some(&thread_id))
        .is_ok_and(|snapshot| codebot_runtime::snapshot_cache::active_turn_id(&snapshot).is_some())
}

fn may_still_send(host: &Arc<AgentHost>, checker: &Checker) -> Option<bool> {
    let Some(person) = checker.creator.as_ref().and_then(|creator| creator.get("id")).and_then(Value::as_str) else {
        return Some(true);
    };
    let service = host.services().host();
    if !service.channel_person_is_remote(person) {
        return Some(true);
    }
    if !service.sharing_ready() {
        return None;
    }
    let level = service.channel_person_agent_level(person, &checker.agent_id);
    Some(
        matches!(level.as_str(), "chat" | "manage")
            && service.sharing_can_write(person, &checker.agent_id, codebot_app_services::host::SharedChat::Main),
    )
}

fn answer_says_done(host: &Arc<AgentHost>, agent_id: &str, turn_id: &str) -> bool {
    let Some(thread_id) = crate::goals::main_thread_of(host, agent_id) else { return false };
    let Ok(snapshot) = crate::routines::ensure_snapshot(host, agent_id, Some(&thread_id)) else { return false };
    let messages = snapshot.get("messages").and_then(Value::as_array);
    messages.and_then(|messages| crate::goals::turn_answer(messages, turn_id)).is_some_and(|answer| says_done(&answer))
}

fn last_answer_says_done(host: &Arc<AgentHost>, checker: &Checker) -> bool {
    if !checker.on_done {
        return false;
    }
    let Some(delivery_id) = checker.last_delivery_id.as_deref() else { return false };
    let context = host.mailbox().with(|mailbox| mailbox.get_delivery(delivery_id)).ok().flatten();
    context
        .as_ref()
        .and_then(|context| context.pointer("/delivery/turnId"))
        .and_then(Value::as_str)
        .is_some_and(|turn_id| answer_says_done(host, &checker.agent_id, turn_id))
}

async fn send(host: &Arc<AgentHost>, checker: &Checker, now: i64) {
    let number = checker.sent + 1;
    let claimed = change(host, &checker.id, |live| {
        if live.status == CheckerStatus::Running && live.sent == checker.sent {
            live.sent = number;
            live.next_at = now + live.interval_ms();
        }
    });
    if claimed.is_none_or(|live| live.sent != number || live.status != CheckerStatus::Running) {
        return;
    }
    let sender = match checker.creator.clone() {
        Some(creator) => Ok(Some(creator)),
        None => crate::identity::conversation_sender(host).await,
    };
    let sent = match sender {
        Ok(sender) => {
            let input = SendMessageInput {
                agent_id: checker.agent_id.clone(),
                text: checker.message_text(number),
                client_message_id: Some(format!("checker:{}:{number}", checker.id)),
                busy_message_mode: Some("queue".to_owned()),
                ..SendMessageInput::default()
            };
            send_message(host, input, sender, None, false).await
        }
        Err(error) => Err(error),
    };
    match sent {
        Ok(receipt) => {
            let delivery = receipt.pointer("/deliveries/0/id").and_then(Value::as_str).map(str::to_owned);
            change(host, &checker.id, |live| {
                live.last_delivery_id = delivery;
                live.failures = 0;
            });
        }
        Err(error) => {
            tracing::warn!(error = %error.message, "A checker message was not sent.");
            change(host, &checker.id, |live| {
                live.failures += 1;
                if live.failures >= SEND_FAILURE_LIMIT && live.status == CheckerStatus::Running {
                    live.end(EndReason::SendFailed, now);
                }
            });
        }
    }
}

async fn evaluate(host: &Arc<AgentHost>, id: &str, now: i64) {
    let Some(checker) = find(host, id).filter(|checker| checker.status == CheckerStatus::Running) else { return };
    let Ok(store) = host.store() else { return };
    if store.get(&checker.agent_id).is_none() {
        with_list(host, |list| list.retain(|entry| entry.agent_id != checker.agent_id));
        return;
    }
    let is_busy = busy(host, &checker.agent_id);
    if !is_busy && last_answer_says_done(host, &checker) {
        end(host, id, EndReason::Done, now);
        return;
    }
    let step = step(&checker, now, is_busy);
    {
        let mut state = host.checkers().lock();
        if step == Step::Wait {
            state.retry_at.insert(checker.id.clone(), now + BUSY_RETRY_MS);
        } else {
            state.retry_at.remove(&checker.id);
        }
    }
    match step {
        Step::Nothing | Step::Wait => {}
        Step::End(reason) => end(host, id, reason, now),
        Step::Send => match may_still_send(host, &checker) {
            Some(true) => send(host, &checker, now).await,
            Some(false) => end(host, id, EndReason::Access, now),
            None => {
                host.checkers().lock().retry_at.insert(checker.id.clone(), now + BUSY_RETRY_MS);
            }
        },
    }
}

pub async fn tick(host: &Arc<AgentHost>, now: i64) {
    let _ticking = host.checkers().ticking.lock().await;
    let running: Vec<String> = with_list(host, |list| {
        list.iter().filter(|checker| checker.status == CheckerStatus::Running).map(|checker| checker.id.clone()).collect()
    });
    for id in running {
        evaluate(host, &id, now).await;
    }
}

fn next_due(host: &AgentHost) -> Option<i64> {
    let running: Vec<Checker> =
        with_list(host, |list| list.iter().filter(|checker| checker.status == CheckerStatus::Running).cloned().collect());
    let state = host.checkers().lock();
    running
        .iter()
        .map(|checker| {
            let message_due = if checker.sent >= checker.max_messages { 0 } else { checker.next_at };
            let due = state.retry_at.get(&checker.id).copied().unwrap_or(message_due);
            due.min(checker.ends_at)
        })
        .min()
}

struct Due(Weak<AgentHost>);

impl DueSource for Due {
    fn next_due_at(&self) -> Option<String> {
        let host = self.0.upgrade()?;
        next_due(&host).map(|due| to_iso(due.max(1)))
    }

    fn process_due<'a>(&'a self, now_ms: i64, _active: &'a (dyn Fn() -> bool + Sync)) -> BoxFuture<'a, Result<(), Cause>> {
        Box::pin(async move {
            let Some(host) = self.0.upgrade() else { return Ok(()) };
            host.run(move |host| async move { tick(&host, now_ms).await }).await.map_err(|error| error.message.into())
        })
    }
}

async fn turn_ended(host: Arc<AgentHost>, agent_id: String, turn_id: String) {
    let _ticking = host.checkers().ticking.lock().await;
    let waiting: Vec<Checker> = with_list(&host, |list| {
        list.iter()
            .filter(|checker| checker.agent_id == agent_id && checker.status != CheckerStatus::Ended && checker.sent > 0)
            .cloned()
            .collect()
    });
    if waiting.iter().any(|checker| checker.on_done) && answer_says_done(&host, &agent_id, &turn_id) {
        for checker in waiting.iter().filter(|checker| checker.on_done) {
            end(&host, &checker.id, EndReason::Done, system_clock());
        }
    }
    {
        let mut state = host.checkers().lock();
        for checker in &waiting {
            state.retry_at.remove(&checker.id);
        }
    }
    host.checkers().arm();
}

fn observe(host: &Arc<AgentHost>, event: &Value) {
    let field = |key: &str| event.get(key).and_then(Value::as_str);
    if field("type") != Some("turn-completed") || field("status") != Some("completed") {
        return;
    }
    let (Some(agent_id), Some(thread_id), Some(turn_id)) = (field("agentId"), field("threadId"), field("turnId")) else {
        return;
    };
    let watched = with_list(host, |list| {
        list.iter().any(|checker| checker.agent_id == agent_id && checker.status != CheckerStatus::Ended)
    });
    if !watched || crate::goals::main_thread_of(host, agent_id).as_deref() != Some(thread_id) {
        return;
    }
    let (agent_id, turn_id) = (agent_id.to_owned(), turn_id.to_owned());
    host.spawn(move |host| turn_ended(host, agent_id, turn_id));
}

fn start_timer(host: &Arc<AgentHost>) {
    let weak = Arc::downgrade(host);
    host.spawn(move |host| async move {
        crate::startup::ready(&host).await;
        let timer = RoutineTimer::start(
            move || vec![Arc::new(Due(weak.clone())) as Arc<dyn DueSource>],
            || true,
            |code, error| tracing::warn!(%code, %error, "The checker timer failed."),
        );
        *host.checkers().timer.lock().unwrap_or_else(PoisonError::into_inner) = Some(timer);
    });
}

pub fn install(host: &Arc<AgentHost>) {
    host.observe_events_after(observe);
    start_timer(host);
}

fn invalid() -> AgentError {
    AgentError::invalid("Invalid checker request.")
}

/// The `agentId` of a checker input (a list has no other field).
pub fn parse_agent(payload: &Value) -> AgentResult<String> {
    let record = object(payload).ok_or_else(invalid)?;
    require_string(record.get("agentId"), "agentId", IDENTIFIER_LIMIT)
}

fn whole_number(value: Option<&Value>, name: &str, low: u32, high: u32) -> AgentResult<Option<u32>> {
    match value {
        None | Some(Value::Null) => Ok(None),
        Some(value) => value
            .as_u64()
            .and_then(|number| u32::try_from(number).ok())
            .filter(|number| (low..=high).contains(number))
            .map(Some)
            .ok_or_else(|| AgentError::invalid(format!("{name} must be a whole number from {low} to {high}."))),
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct StartInput {
    pub agent_id: String,
    pub message: String,
    pub interval_minutes: u32,
    pub on_done: bool,
    pub hours: Option<u32>,
    pub count: Option<u32>,
}

pub fn parse_start(payload: &Value) -> AgentResult<StartInput> {
    let agent_id = parse_agent(payload)?;
    let record = object(payload).ok_or_else(invalid)?;
    let message = record.get("message").and_then(Value::as_str).map(js_trim).filter(|message| !message.is_empty());
    let message = message.ok_or_else(|| AgentError::invalid("message is required."))?;
    if utf16_len(message) > MESSAGE_LIMIT {
        return Err(AgentError::invalid("message is too long."));
    }
    let interval_minutes =
        whole_number(record.get("intervalMinutes"), "intervalMinutes", MIN_INTERVAL_MINUTES, MAX_INTERVAL_MINUTES)?
            .ok_or_else(|| AgentError::invalid("intervalMinutes is required."))?;
    let hours = whole_number(record.get("hours"), "hours", 1, MAX_HOURS)?;
    let count = whole_number(record.get("count"), "count", 1, MAX_MESSAGES)?;
    let on_done = record.get("onDone").and_then(Value::as_bool) == Some(true);
    if hours.is_some() && count.is_some() || hours.is_none() && count.is_none() && !on_done {
        return Err(AgentError::invalid("Give hours, or count, or onDone."));
    }
    Ok(StartInput { agent_id, message: message.to_owned(), interval_minutes, on_done, hours, count })
}

pub fn start(host: &Arc<AgentHost>, input: StartInput, creator: Option<Value>, now: i64) -> AgentResult<Value> {
    if host.store()?.get(&input.agent_id).is_none() {
        return Err(AgentError::text("error.agent.gone"));
    }
    let lifetime = input.hours.unwrap_or(if input.count.is_some() { COUNT_ONLY_HOURS } else { DONE_ONLY_HOURS });
    let max_messages = input.count.unwrap_or(if input.hours.is_some() { MAX_MESSAGES } else { DONE_ONLY_MESSAGES });
    let checker = Checker {
        id: crate::files::random_uuid(),
        agent_id: input.agent_id.clone(),
        message: input.message,
        interval_minutes: input.interval_minutes,
        on_done: input.on_done,
        hours: input.hours,
        count: input.count,
        max_messages,
        sent: 0,
        ends_at: now + i64::from(lifetime) * HOUR_MS,
        next_at: now + i64::from(input.interval_minutes) * MINUTE_MS,
        status: CheckerStatus::Running,
        end_reason: None,
        ended_at: None,
        paused_at: None,
        creator,
        last_delivery_id: None,
        failures: 0,
    };
    let added = with_list(host, |list| {
        let running = list
            .iter()
            .filter(|entry| entry.agent_id == checker.agent_id && entry.status != CheckerStatus::Ended)
            .count();
        if running >= RUNNING_LIMIT {
            return false;
        }
        list.push(checker);
        true
    });
    if !added {
        return Err(AgentError::invalid(format!("An agent can have at most {RUNNING_LIMIT} checkers.")));
    }
    host.checkers().arm();
    Ok(view(host, &input.agent_id))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    Pause,
    Resume,
    Stop,
    Remove,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ControlInput {
    pub agent_id: String,
    pub checker_id: String,
    pub action: Action,
}

pub fn parse_control(payload: &Value) -> AgentResult<ControlInput> {
    let agent_id = parse_agent(payload)?;
    let record = object(payload).ok_or_else(invalid)?;
    let checker_id = require_string(record.get("checkerId"), "checkerId", IDENTIFIER_LIMIT)?;
    let action = match record.get("action").and_then(Value::as_str) {
        Some("pause") => Action::Pause,
        Some("resume") => Action::Resume,
        Some("stop") => Action::Stop,
        Some("remove") => Action::Remove,
        _ => return Err(invalid()),
    };
    Ok(ControlInput { agent_id, checker_id, action })
}

pub fn running(host: &AgentHost, agent_id: &str) -> bool {
    with_list(host, |list| list.iter().any(|checker| checker.agent_id == agent_id && checker.status == CheckerStatus::Running))
}

pub fn pause_all(host: &Arc<AgentHost>, agent_id: &str, now: i64) {
    let ids = with_list(host, |list| {
        let own = list.iter().filter(|checker| checker.agent_id == agent_id && checker.status == CheckerStatus::Running);
        own.map(|checker| checker.id.clone()).collect::<Vec<_>>()
    });
    for checker_id in ids {
        control(host, &ControlInput { agent_id: agent_id.to_string(), checker_id, action: Action::Pause }, None, now);
    }
}

pub fn control(host: &Arc<AgentHost>, input: &ControlInput, caller: Option<Value>, now: i64) -> Value {
    with_list(host, |list| {
        let Some(index) =
            list.iter().position(|checker| checker.id == input.checker_id && checker.agent_id == input.agent_id)
        else {
            return;
        };
        let checker = &mut list[index];
        match (input.action, checker.status) {
            (Action::Pause, CheckerStatus::Running) => {
                checker.status = CheckerStatus::Paused;
                checker.paused_at = Some(now);
            }
            (Action::Resume, CheckerStatus::Paused) => {
                checker.status = CheckerStatus::Running;
                checker.ends_at += now - checker.paused_at.take().unwrap_or(now);
                checker.next_at = now + checker.interval_ms();
                checker.creator = caller;
            }
            (Action::Stop, CheckerStatus::Running | CheckerStatus::Paused) => checker.end(EndReason::Stopped, now),
            (Action::Remove, CheckerStatus::Ended) => {
                list.remove(index);
            }
            _ => {}
        }
        trim_ended(list, &input.agent_id);
    });
    host.checkers().lock().retry_at.remove(&input.checker_id);
    host.checkers().arm();
    view(host, &input.agent_id)
}

pub fn register(registry: &mut Registry, host: &Arc<AgentHost>) {
    let listing = Arc::clone(host);
    registry.register(LIST_CHECKERS, move |call| {
        let host = Arc::clone(&listing);
        async move {
            host.remember(&call);
            let agent_id = parse_agent(&scoped_payload(&call.params)?)?;
            Ok(host.run(move |host| async move { view(&host, &agent_id) }).await?)
        }
    });
    let starting = Arc::clone(host);
    registry.register(START_CHECKER, move |call| {
        let host = Arc::clone(&starting);
        async move {
            host.remember(&call);
            let input = parse_start(&scoped_payload(&call.params)?)?;
            Ok(host
                .run(move |host| async move {
                    crate::startup::ready(&host).await;
                    start(&host, input, None, system_clock())
                })
                .await??)
        }
    });
    let controlling = Arc::clone(host);
    registry.register(CONTROL_CHECKER, move |call| {
        let host = Arc::clone(&controlling);
        async move {
            host.remember(&call);
            let input = parse_control(&scoped_payload(&call.params)?)?;
            Ok(host.run(move |host| async move { control(&host, &input, None, system_clock()) }).await?)
        }
    });
}
