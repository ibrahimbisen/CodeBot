use crate::delivery::{SendMessageInput, send_message};
use crate::error::{AgentError, AgentResult};
use crate::host::AgentHost;
use crate::request::{IDENTIFIER_LIMIT, object, require_string, scoped_payload};
use codebot_bridge::server::Registry;
use codebot_runtime::js_text::js_trim;
use serde_json::{Map, Value, json};
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

pub const GET_GOAL: &str = "agent:goal:get";
pub const SET_GOAL: &str = "agent:goal:set";
pub const UPDATE_GOAL: &str = "agent:goal:update";
pub const STOP_GOAL: &str = "agent:goal:stop";
pub const CLEAR_GOAL: &str = "agent:goal:clear";

pub const METHODS: &[&str] = &[GET_GOAL, SET_GOAL, UPDATE_GOAL, STOP_GOAL, CLEAR_GOAL];

pub const GOAL_CHANGED: &str = "goal-changed";
pub const GOAL_TEXT_LIMIT: usize = 4_000;
pub const DEFAULT_MAX_TURNS: u32 = 20;
pub const MAX_TURNS_LIMIT: u32 = 200;
const DETAIL_LIMIT: usize = 300;
const GOALS_FILE: &str = "agent-goals.json";
const MET_MARKER: &str = "GOAL_MET";
const BLOCKED_MARKER: &str = "GOAL_BLOCKED";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GoalStatus {
    Active,
    Met,
    Stopped,
}

impl GoalStatus {
    fn name(self) -> &'static str {
        match self {
            Self::Active => "active",
            Self::Met => "met",
            Self::Stopped => "stopped",
        }
    }

    fn parse(text: &str) -> Option<Self> {
        match text {
            "active" => Some(Self::Active),
            "met" => Some(Self::Met),
            "stopped" => Some(Self::Stopped),
            _ => None,
        }
    }
}

pub const STOP_REASONS: &[&str] = &[
    "blocked",
    "question",
    "approval",
    "failed",
    "interrupted",
    "usage-limit",
    "user-message",
    "user-stop",
    "max-turns",
    "send-failed",
];

#[derive(Debug, Clone, PartialEq)]
pub struct Goal {
    pub text: String,
    pub status: GoalStatus,
    pub max_turns: u32,
    pub turns_used: u32,
    pub stop_reason: Option<&'static str>,
    pub detail: Option<String>,
}

impl Goal {
    fn new(text: String, max_turns: u32) -> Self {
        Self { text, status: GoalStatus::Active, max_turns, turns_used: 0, stop_reason: None, detail: None }
    }

    fn to_json(&self, agent_id: &str) -> Value {
        json!({
            "agentId": agent_id,
            "text": self.text,
            "status": self.status.name(),
            "maxTurns": self.max_turns,
            "turnsUsed": self.turns_used,
            "stopReason": self.stop_reason,
            "detail": self.detail,
        })
    }

    fn from_json(value: &Value) -> Option<Self> {
        let text = value.get("text")?.as_str()?.to_owned();
        let status = GoalStatus::parse(value.get("status")?.as_str()?)?;
        let max_turns = u32::try_from(value.get("maxTurns")?.as_u64()?).ok()?.clamp(1, MAX_TURNS_LIMIT);
        let turns_used = u32::try_from(value.get("turnsUsed")?.as_u64()?).ok()?;
        let stop_reason =
            value.get("stopReason").and_then(Value::as_str).and_then(|reason| STOP_REASONS.iter().copied().find(|known| *known == reason));
        let detail = value.get("detail").and_then(Value::as_str).map(str::to_owned);
        Some(Self { text, status, max_turns, turns_used, stop_reason, detail })
    }

    pub fn is_active(&self) -> bool {
        self.status == GoalStatus::Active
    }

    fn stop(&mut self, reason: &'static str, detail: Option<String>) {
        self.status = GoalStatus::Stopped;
        self.stop_reason = Some(reason);
        self.detail = detail;
    }
}

#[derive(Default)]
pub struct Goals {
    state: Mutex<Option<BTreeMap<String, Goal>>>,
}

impl Goals {
    fn lock(&self) -> MutexGuard<'_, Option<BTreeMap<String, Goal>>> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

fn goals_path(host: &AgentHost) -> PathBuf {
    host.user_data().join(GOALS_FILE)
}

fn read_file(host: &AgentHost) -> BTreeMap<String, Goal> {
    let Ok(text) = std::fs::read_to_string(goals_path(host)) else { return BTreeMap::new() };
    let Ok(Value::Object(map)) = serde_json::from_str::<Value>(&text) else { return BTreeMap::new() };
    map.iter().filter_map(|(agent_id, value)| Some((agent_id.clone(), Goal::from_json(value)?))).collect()
}

fn write_file(host: &AgentHost, goals: &BTreeMap<String, Goal>) {
    let map: Map<String, Value> = goals.iter().map(|(agent_id, goal)| (agent_id.clone(), goal.to_json(agent_id))).collect();
    let path = goals_path(host);
    let temporary = path.with_extension("json.tmp");
    let written = serde_json::to_vec_pretty(&Value::Object(map))
        .map_err(std::io::Error::other)
        .and_then(|bytes| std::fs::write(&temporary, bytes))
        .and_then(|()| std::fs::rename(&temporary, &path));
    if let Err(error) = written {
        tracing::warn!(%error, "The agent goals were not saved.");
    }
}

fn with_goals<T>(host: &AgentHost, change: impl FnOnce(&mut BTreeMap<String, Goal>) -> (T, bool)) -> T {
    let mut state = host.goals().lock();
    let goals = state.get_or_insert_with(|| read_file(host));
    let (result, changed) = change(goals);
    if changed {
        write_file(host, goals);
    }
    result
}

pub fn goal(host: &AgentHost, agent_id: &str) -> Option<Goal> {
    with_goals(host, |goals| (goals.get(agent_id).cloned(), false))
}

fn goal_json(agent_id: &str, goal: Option<&Goal>) -> Value {
    goal.map_or(Value::Null, |goal| goal.to_json(agent_id))
}

fn announce(host: &Arc<AgentHost>, agent_id: &str, goal: Option<&Goal>) {
    host.forward_agent_event(json!({ "type": GOAL_CHANGED, "agentId": agent_id, "goal": goal_json(agent_id, goal) }));
}

fn change_goal(host: &Arc<AgentHost>, agent_id: &str, change: impl FnOnce(&mut Goal) -> bool) -> Option<Goal> {
    let changed = with_goals(host, |goals| {
        let changed = goals.get_mut(agent_id).and_then(|goal| change(goal).then(|| goal.clone()));
        let saved = changed.is_some();
        (changed, saved)
    });
    if let Some(goal) = &changed {
        announce(host, agent_id, Some(goal));
    }
    changed
}

fn stop_active(host: &Arc<AgentHost>, agent_id: &str, reason: &'static str, detail: Option<String>) -> Option<Goal> {
    change_goal(host, agent_id, |goal| {
        if goal.status != GoalStatus::Active {
            return false;
        }
        goal.stop(reason, detail);
        true
    })
}

pub fn note_user_message(host: &Arc<AgentHost>, agent_id: &str) {
    stop_active(host, agent_id, "user-message", None);
}

pub fn kickoff_text(goal: &str) -> String {
    format!(
        "Goal: {goal}\n\nWork toward this goal until it is fully done. When it is fully done, end your reply with {MET_MARKER}. If you need the user (a decision, access or information), end your reply with {BLOCKED_MARKER}: <reason>."
    )
}

pub fn continue_text(goal: &str) -> String {
    format!(
        "Continue working toward the goal: {goal}\n\nSay {MET_MARKER} when it is fully done, or {BLOCKED_MARKER}: <reason> if you need the user."
    )
}

#[derive(Debug, Clone, PartialEq)]
pub enum Verdict {
    Met,
    Blocked(Option<String>),
    Question,
    Continue,
}

fn short_detail(text: &str) -> Option<String> {
    let line = text.trim_start_matches([':', ' ', '\t', '-']).lines().next().unwrap_or_default().trim();
    let line = line.trim_end_matches(['*', '`']).trim();
    (!line.is_empty()).then(|| line.chars().take(DETAIL_LIMIT).collect())
}

pub fn verdict(answer: &str) -> Verdict {
    let met = answer.rfind(MET_MARKER);
    let blocked = answer.rfind(BLOCKED_MARKER);
    match (met, blocked) {
        (Some(met), Some(blocked)) if met > blocked => return Verdict::Met,
        (Some(_), None) => return Verdict::Met,
        (_, Some(blocked)) => return Verdict::Blocked(short_detail(&answer[blocked + BLOCKED_MARKER.len()..])),
        (None, None) => {}
    }
    let last_line = answer.lines().rev().map(str::trim).find(|line| !line.is_empty()).unwrap_or_default();
    if last_line.trim_end_matches(['*', '_', ')']).ends_with('?') { Verdict::Question } else { Verdict::Continue }
}

pub(crate) fn turn_answer(messages: &[Value], turn_id: &str) -> Option<String> {
    messages.iter().rev().find_map(|message| {
        let field = |name: &str| message.get(name).and_then(Value::as_str);
        let text = field("text").unwrap_or_default();
        let answer = field("turnId") == Some(turn_id)
            && field("author") == Some("assistant")
            && !matches!(field("itemType"), Some("commentary" | "question_prompt" | "plan" | "subagents" | "routine_quiet_answer"))
            && !js_trim(text).is_empty();
        answer.then(|| text.to_owned())
    })
}

fn read_turn_answer(host: &Arc<AgentHost>, agent_id: &str, turn_id: &str) -> Option<String> {
    let thread_id = main_thread_of(host, agent_id)?;
    let snapshot = crate::routines::ensure_snapshot(host, agent_id, Some(&thread_id)).ok()?;
    turn_answer(snapshot.get("messages")?.as_array()?, turn_id)
}

pub(crate) fn main_thread_of(host: &Arc<AgentHost>, agent_id: &str) -> Option<String> {
    let agent = host.store().ok()?.get(agent_id)?;
    agent.get("threadId").and_then(Value::as_str).map(str::to_owned)
}

fn has_queued_message(host: &Arc<AgentHost>, agent_id: &str) -> bool {
    let snapshot = crate::mailbox::channels::list_queue(host, agent_id);
    snapshot
        .get("deliveries")
        .and_then(Value::as_array)
        .is_some_and(|deliveries| deliveries.iter().any(|delivery| delivery.get("status").and_then(Value::as_str) == Some("queued")))
}

pub(crate) fn waiting_for_user(host: &Arc<AgentHost>, agent_id: &str) -> Option<&'static str> {
    let waits = crate::attention::waits_for(host, agent_id).unwrap_or_default();
    if waits.contains(&"approval") {
        Some("approval")
    } else if waits.is_empty() {
        None
    } else {
        Some("question")
    }
}

async fn send_goal_message(host: &Arc<AgentHost>, agent_id: &str, text: String) -> AgentResult<()> {
    let sender = crate::identity::conversation_sender(host).await?;
    let input = SendMessageInput { agent_id: agent_id.to_owned(), text, ..SendMessageInput::default() };
    send_message(host, input, sender, None, false).await.map(drop)
}

async fn turn_ended(host: Arc<AgentHost>, agent_id: String, turn_id: String, status: String) {
    let Some(current) = goal(&host, &agent_id).filter(|goal| goal.status == GoalStatus::Active) else { return };
    match status.as_str() {
        "completed" => {}
        "failed" => {
            stop_active(&host, &agent_id, "failed", None);
            return;
        }
        _ => {
            stop_active(&host, &agent_id, "interrupted", None);
            return;
        }
    }
    if has_queued_message(&host, &agent_id) {
        return;
    }
    if let Some(reason) = waiting_for_user(&host, &agent_id) {
        stop_active(&host, &agent_id, reason, None);
        return;
    }
    let answer = read_turn_answer(&host, &agent_id, &turn_id).unwrap_or_default();
    match verdict(&answer) {
        Verdict::Met => {
            change_goal(&host, &agent_id, |goal| {
                if goal.status != GoalStatus::Active {
                    return false;
                }
                goal.status = GoalStatus::Met;
                goal.stop_reason = None;
                goal.detail = None;
                true
            });
            return;
        }
        Verdict::Blocked(detail) => {
            stop_active(&host, &agent_id, "blocked", detail);
            return;
        }
        Verdict::Question => {
            stop_active(&host, &agent_id, "question", None);
            return;
        }
        Verdict::Continue => {}
    }
    if current.turns_used >= current.max_turns {
        stop_active(&host, &agent_id, "max-turns", None);
        return;
    }
    let counted = change_goal(&host, &agent_id, |goal| {
        if goal.status != GoalStatus::Active || goal.text != current.text {
            return false;
        }
        goal.turns_used += 1;
        true
    });
    if counted.is_none() {
        return;
    }
    if let Err(error) = send_goal_message(&host, &agent_id, continue_text(&current.text)).await {
        stop_active(&host, &agent_id, "send-failed", short_detail(&error.message));
    }
}

fn text_field<'a>(value: &'a Value, key: &str) -> Option<&'a str> {
    value.get(key).and_then(Value::as_str)
}

fn event_agent(event: &Value) -> Option<&str> {
    match text_field(event, "type")? {
        "approval" => event.get("approval").and_then(|approval| text_field(approval, "agentId")),
        _ => text_field(event, "agentId"),
    }
}

fn observe(host: &Arc<AgentHost>, event: &Value) {
    let kind = event.get("type").and_then(Value::as_str).unwrap_or_default();
    if !matches!(kind, "turn-completed" | "prompt" | "approval" | "usage-limit-reached") {
        return;
    }
    let Some(agent_id) = event_agent(event).map(str::to_owned) else { return };
    let active = with_goals(host, |goals| (goals.get(&agent_id).is_some_and(|goal| goal.status == GoalStatus::Active), false));
    if !active {
        return;
    }
    let thread_id = event.get("threadId").and_then(Value::as_str).map(str::to_owned);
    match kind {
        "usage-limit-reached" => {
            stop_active(host, &agent_id, "usage-limit", None);
        }
        "approval" => {
            stop_active(host, &agent_id, "approval", None);
        }
        "prompt" => {
            if thread_id.is_some() && thread_id == main_thread_of(host, &agent_id) {
                stop_active(host, &agent_id, "question", None);
            }
        }
        _ => {
            if event.get("continues").and_then(Value::as_bool) == Some(true) {
                return;
            }
            if thread_id.is_none() || thread_id != main_thread_of(host, &agent_id) {
                return;
            }
            let turn_id = event.get("turnId").and_then(Value::as_str).unwrap_or_default().to_owned();
            let status = event.get("status").and_then(Value::as_str).unwrap_or_default().to_owned();
            host.spawn(move |host| turn_ended(host, agent_id, turn_id, status));
        }
    }
}

pub fn install(host: &Arc<AgentHost>) {
    host.observe_events_after(observe);
}

/// The goals after a start of the app: the turn that worked on a goal ended with the app, and a turn that nobody asked
/// for does not start. A goal with a message in the queue goes on with the turn of that message.
pub fn recover(host: &Arc<AgentHost>) -> AgentResult<()> {
    let store = host.store()?;
    let agents = with_goals(host, |goals| {
        let before = goals.len();
        goals.retain(|agent_id, _| store.get(agent_id).is_some());
        let active = goals.iter().filter(|(_, goal)| goal.status == GoalStatus::Active);
        (active.map(|(agent_id, _)| agent_id.clone()).collect::<Vec<_>>(), goals.len() != before)
    });
    for agent_id in agents {
        if !has_queued_message(host, &agent_id) && !crate::restart_resume::will_continue(host, &agent_id, None) {
            stop_active(host, &agent_id, "interrupted", None);
        }
    }
    Ok(())
}

fn agent_id_of(payload: &Value) -> AgentResult<String> {
    let record = object(payload).ok_or_else(|| AgentError::invalid("Invalid goal request."))?;
    require_string(record.get("agentId"), "agentId", IDENTIFIER_LIMIT)
}

fn max_turns_of(value: Option<&Value>) -> AgentResult<Option<u32>> {
    match value {
        None | Some(Value::Null) => Ok(None),
        Some(value) => value
            .as_u64()
            .and_then(|turns| u32::try_from(turns).ok())
            .filter(|turns| (1..=MAX_TURNS_LIMIT).contains(turns))
            .map(Some)
            .ok_or_else(|| AgentError::invalid(format!("maxTurns must be a whole number from 1 to {MAX_TURNS_LIMIT}."))),
    }
}

pub struct SetGoalInput {
    pub agent_id: String,
    pub text: String,
    pub max_turns: Option<u32>,
}

pub fn parse_set_goal(payload: &Value) -> AgentResult<SetGoalInput> {
    let agent_id = agent_id_of(payload)?;
    let record = object(payload).ok_or_else(|| AgentError::invalid("Invalid goal request."))?;
    let text = require_string(record.get("text"), "text", GOAL_TEXT_LIMIT)?;
    let max_turns = max_turns_of(record.get("maxTurns"))?;
    Ok(SetGoalInput { agent_id, text: js_trim(&text).to_owned(), max_turns })
}

pub fn parse_update_goal(payload: &Value) -> AgentResult<(String, u32)> {
    let agent_id = agent_id_of(payload)?;
    let record = object(payload).ok_or_else(|| AgentError::invalid("Invalid goal request."))?;
    let max_turns = max_turns_of(record.get("maxTurns"))?.ok_or_else(|| AgentError::invalid("maxTurns is required."))?;
    Ok((agent_id, max_turns))
}

pub async fn set_goal(host: &Arc<AgentHost>, input: SetGoalInput) -> AgentResult<Value> {
    if host.store()?.get(&input.agent_id).is_none() {
        return Err(AgentError::text("error.agent.gone"));
    }
    let previous = goal(host, &input.agent_id);
    let max_turns = input.max_turns.or(previous.as_ref().map(|goal| goal.max_turns)).unwrap_or(DEFAULT_MAX_TURNS);
    let fresh = Goal::new(input.text.clone(), max_turns);
    with_goals(host, |goals| {
        goals.insert(input.agent_id.clone(), fresh.clone());
        ((), true)
    });
    announce(host, &input.agent_id, Some(&fresh));
    if let Err(error) = send_goal_message(host, &input.agent_id, kickoff_text(&input.text)).await {
        stop_active(host, &input.agent_id, "send-failed", short_detail(&error.message));
        return Err(error);
    }
    Ok(goal_json(&input.agent_id, goal(host, &input.agent_id).as_ref()))
}

fn update_goal(host: &Arc<AgentHost>, agent_id: &str, max_turns: u32) -> Value {
    change_goal(host, agent_id, |goal| {
        goal.max_turns = max_turns;
        true
    });
    goal_json(agent_id, goal(host, agent_id).as_ref())
}

fn stop_goal(host: &Arc<AgentHost>, agent_id: &str) -> Value {
    stop_active(host, agent_id, "user-stop", None);
    goal_json(agent_id, goal(host, agent_id).as_ref())
}

pub fn clear_goal(host: &Arc<AgentHost>, agent_id: &str) {
    let removed = with_goals(host, |goals| {
        let removed = goals.remove(agent_id).is_some();
        (removed, removed)
    });
    if removed {
        announce(host, agent_id, None);
    }
}

pub fn register(registry: &mut Registry, host: &Arc<AgentHost>) {
    let getting = Arc::clone(host);
    registry.register(GET_GOAL, move |call| {
        let host = Arc::clone(&getting);
        async move {
            host.remember(&call);
            let agent_id = agent_id_of(&scoped_payload(&call.params)?)?;
            Ok(host.run(move |host| async move { goal_json(&agent_id, goal(&host, &agent_id).as_ref()) }).await?)
        }
    });
    let setting = Arc::clone(host);
    registry.register(SET_GOAL, move |call| {
        let host = Arc::clone(&setting);
        async move {
            host.remember(&call);
            let input = parse_set_goal(&scoped_payload(&call.params)?)?;
            Ok(host
                .run(move |host| async move {
                    crate::startup::ready(&host).await;
                    set_goal(&host, input).await
                })
                .await??)
        }
    });
    let updating = Arc::clone(host);
    registry.register(UPDATE_GOAL, move |call| {
        let host = Arc::clone(&updating);
        async move {
            host.remember(&call);
            let (agent_id, max_turns) = parse_update_goal(&scoped_payload(&call.params)?)?;
            Ok(host.run(move |host| async move { update_goal(&host, &agent_id, max_turns) }).await?)
        }
    });
    let stopping = Arc::clone(host);
    registry.register(STOP_GOAL, move |call| {
        let host = Arc::clone(&stopping);
        async move {
            host.remember(&call);
            let agent_id = agent_id_of(&scoped_payload(&call.params)?)?;
            Ok(host.run(move |host| async move { stop_goal(&host, &agent_id) }).await?)
        }
    });
    let clearing = Arc::clone(host);
    registry.register(CLEAR_GOAL, move |call| {
        let host = Arc::clone(&clearing);
        async move {
            host.remember(&call);
            let agent_id = agent_id_of(&scoped_payload(&call.params)?)?;
            host.run(move |host| async move { clear_goal(&host, &agent_id) }).await?;
            Ok(Value::Null)
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_the_markers() {
        assert_eq!(verdict("All tests pass.\n\nGOAL_MET"), Verdict::Met);
        assert_eq!(verdict("GOAL_BLOCKED: I need the API key.\nMore text"), Verdict::Blocked(Some("I need the API key.".into())));
        assert_eq!(verdict("GOAL_BLOCKED"), Verdict::Blocked(None));
        assert_eq!(verdict("Earlier GOAL_BLOCKED: x, now fixed. GOAL_MET"), Verdict::Met);
        assert_eq!(verdict("Should I use Postgres or SQLite?"), Verdict::Question);
        assert_eq!(verdict("I fixed two tests. Three remain."), Verdict::Continue);
        assert_eq!(verdict(""), Verdict::Continue);
    }

    #[test]
    fn a_goal_reads_back() {
        let goal = Goal { stop_reason: Some("max-turns"), detail: Some("x".into()), ..Goal::new("Ship it".into(), 5) };
        assert_eq!(Goal::from_json(&goal.to_json("a1")), Some(goal));
    }
}
