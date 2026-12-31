use crate::error::{AgentError, AgentResult};
use crate::host::AgentHost;
use crate::mailbox::queries::Chat;
use crate::mailbox::store::{MESSAGING_LANE, channel_lane};
use crate::tools::host_env::HostEnv;
use serde_json::Value;
use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

const KEPT_TURNS: usize = 4_000;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct Origin {
    turns: Vec<String>,
    unknown: bool,
    thread: Option<String>,
}

struct LastTurn {
    turn: String,
    before: Option<String>,
}

#[derive(Default)]
struct Kept {
    origins: HashMap<String, Origin>,
    order: VecDeque<String>,
    last_turns: HashMap<String, LastTurn>,
}

#[derive(Default)]
pub struct TurnOrigins {
    kept: Mutex<Kept>,
}

pub struct Asked {
    pub deliveries: Vec<Value>,
    pub complete: bool,
}

impl TurnOrigins {
    fn kept(&self) -> MutexGuard<'_, Kept> {
        self.kept.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn starts(&self, thread: &str, turn_id: &str) {
        let mut kept = self.kept();
        if kept.last_turns.len() >= KEPT_TURNS && !kept.last_turns.contains_key(thread) {
            kept.last_turns.clear();
        }
        let before = kept.last_turns.remove(thread);
        let last = match before {
            Some(last) if last.turn == turn_id => last,
            before => LastTurn { turn: turn_id.to_string(), before: before.map(|last| last.turn) },
        };
        kept.last_turns.insert(thread.to_string(), last);
    }

    fn thread_of_last(&self, turn_id: &str) -> Option<String> {
        self.kept().last_turns.iter().find(|(_, last)| last.turn == turn_id).map(|(thread, _)| thread.clone())
    }

    fn turn_before(&self, thread: Option<&str>, turn_id: &str) -> Option<String> {
        let kept = self.kept();
        let last = kept.last_turns.get(thread?)?;
        if last.turn == turn_id { last.before.clone() } else { None }
    }

    fn add(&self, turn_id: &str, thread: Option<&str>, mut continues: Vec<String>) {
        if continues.is_empty() {
            continues.extend(self.turn_before(thread, turn_id));
        }
        let mut kept = self.kept();
        if !kept.origins.contains_key(turn_id) {
            kept.order.push_back(turn_id.to_string());
            if kept.order.len() > KEPT_TURNS
                && let Some(oldest) = kept.order.pop_front()
            {
                kept.origins.remove(&oldest);
            }
        }
        let origin = kept.origins.entry(turn_id.to_string()).or_default();
        origin.unknown |= continues.is_empty();
        origin.thread = origin.thread.take().or_else(|| thread.map(str::to_string));
        for turn in continues {
            if !origin.turns.contains(&turn) {
                origin.turns.push(turn);
            }
        }
    }

    pub fn note(&self, method: &str, params: &Value) {
        let text = |path: &str| params.pointer(path).and_then(Value::as_str).filter(|text| !text.is_empty());
        let thread = text("/threadId");
        match method {
            "turn/started" => {
                let Some(turn_id) = text("/turn/id") else { return };
                if let Some(thread) = thread {
                    self.starts(thread, turn_id);
                }
                if params.get("unprompted") == Some(&Value::Bool(true)) {
                    self.add(turn_id, thread, strings_in(params.get("continues")));
                }
            }
            "codebot/turn-continues" => {
                if let Some(turn_id) = text("/turnId") {
                    self.add(turn_id, thread, text("/continues").map(str::to_string).into_iter().collect());
                }
            }
            _ => {}
        }
    }

    fn of(&self, turn_id: &str) -> Option<Origin> {
        self.kept().origins.get(turn_id).cloned()
    }
}

fn strings_in(value: Option<&Value>) -> Vec<String> {
    value.and_then(Value::as_array).into_iter().flatten().filter_map(Value::as_str).map(str::to_string).collect()
}

fn delivery_id(context: &Value) -> &str {
    context.pointer("/delivery/id").and_then(Value::as_str).unwrap_or_default()
}

pub fn asked_by_turn(host: &Arc<AgentHost>, agent_id: &str, turn_id: &str) -> AgentResult<Asked> {
    let mut deliveries = Vec::new();
    let mut complete = true;
    let mut seen: HashSet<String> = HashSet::new();
    let mut turns = vec![turn_id.to_string()];
    while let Some(turn) = turns.pop() {
        if !seen.insert(turn.clone()) {
            continue;
        }
        let found = host.mailbox().with(|mailbox| mailbox.every_delivery_of_turn(agent_id, &turn))?;
        let origin = host.turn_origins().of(&turn);
        complete &= match &origin {
            Some(origin) => !origin.unknown,
            None => !found.is_empty(),
        };
        turns.extend(origin.map(|origin| origin.turns).unwrap_or_default());
        deliveries.extend(found);
    }
    let asked = with_requests_of_waits(host, deliveries)?;
    Ok(Asked { deliveries: asked.deliveries, complete: complete && asked.complete })
}

pub fn with_requests_of_waits(host: &Arc<AgentHost>, mut open: Vec<Value>) -> AgentResult<Asked> {
    let mut deliveries = Vec::new();
    let mut complete = true;
    let mut seen: HashSet<String> = HashSet::new();
    while let Some(context) = open.pop() {
        let id = delivery_id(&context).to_string();
        if !seen.insert(id.clone()) {
            continue;
        }
        for wait in crate::waits::woken_by(host, &id)? {
            let request = wait.get("requestMessageId").and_then(Value::as_str).unwrap_or_default();
            match host.mailbox().with(|mailbox| mailbox.get_delivery(request))? {
                Some(request) => open.push(request),
                None => complete = false,
            }
        }
        deliveries.push(context);
    }
    Ok(Asked { deliveries, complete })
}

fn thread_of(host: &Arc<AgentHost>, agent_id: &str, turn_id: &str) -> Option<String> {
    if let Some(thread) = host.turn_origins().of(turn_id).and_then(|origin| origin.thread) {
        return Some(thread);
    }
    if let Some(thread) = host.turn_origins().thread_of_last(turn_id) {
        return Some(thread);
    }
    let active = host.conversation().with(host, |runtime| runtime.active_snapshots()).unwrap_or_default();
    active.into_iter().find_map(|(agent, snapshot)| {
        let runs = agent == agent_id && snapshot.get("activeTurnId").and_then(Value::as_str) == Some(turn_id);
        snapshot.get("threadId").and_then(Value::as_str).filter(|_| runs).map(str::to_string)
    })
}

fn chat_of(host: &Arc<AgentHost>, agent_id: &str, thread_id: &str) -> AgentResult<Chat> {
    let shown = crate::attention::ports::stand_in::public_thread_id(host, agent_id, thread_id);
    for thread in [thread_id, shown.as_str()] {
        if let Some(channel) = crate::channels::store::store(host).channel_for_thread(thread)? {
            return Ok(Chat::Lane(Some(channel_lane(&channel))));
        }
        if crate::attention::ports::stand_in::messaging_thread(host, thread) {
            return Ok(Chat::Lane(Some(MESSAGING_LANE.to_string())));
        }
        if let Some(task) = crate::threads::tasks::task_for_thread(host, thread)? {
            return Ok(Chat::Lane(Some(task)));
        }
    }
    Ok(Chat::Lane(None))
}

pub fn last_known_askers(host: &Arc<AgentHost>, agent_id: &str, chat: Option<&Chat>, not_turn: &str) -> AgentResult<Vec<Value>> {
    let last = chat.and_then(|chat| host.mailbox().with(|mailbox| mailbox.last_turn_in(agent_id, chat, not_turn)));
    let mut deliveries = Vec::new();
    if let Some(last) = last {
        let asked = asked_by_turn(host, agent_id, &last)?;
        if asked.complete {
            return Ok(asked.deliveries);
        }
        deliveries = asked.deliveries;
    }
    let env = HostEnv::detached(host);
    for context in host.mailbox().with(|mailbox| mailbox.a_delivery_of_each_asker(agent_id))? {
        let people = crate::member_rules::people_behind_deliveries(host, &env, std::slice::from_ref(&context))
            .map_err(|_| AgentError::new("The people of a message could not be read."))?;
        if people.iter().any(|person| host.is_current_member(person)) {
            deliveries.push(context);
        }
    }
    Ok(deliveries)
}

fn asked_by_message_that_starts(host: &Arc<AgentHost>, agent_id: &str, turn_id: &str, chat: Option<&Chat>) -> AgentResult<Option<Vec<Value>>> {
    let origins = host.turn_origins();
    let (Some(Chat::Lane(lane)), None, Some(_)) = (chat, origins.of(turn_id), origins.thread_of_last(turn_id)) else { return Ok(None) };
    let starting = host.mailbox().with(|mailbox| mailbox.starting_deliveries_for_agent(agent_id, Some(lane.as_deref())))?;
    if starting.is_empty() {
        return Ok(None);
    }
    let asked = with_requests_of_waits(host, starting)?;
    Ok(asked.complete.then_some(asked.deliveries))
}

pub fn asked_or_last_askers(host: &Arc<AgentHost>, agent_id: &str, turn_id: &str) -> AgentResult<Vec<Value>> {
    let Asked { mut deliveries, complete } = asked_by_turn(host, agent_id, turn_id)?;
    if !complete {
        let chat = thread_of(host, agent_id, turn_id).map(|thread| chat_of(host, agent_id, &thread)).transpose()?;
        if deliveries.is_empty()
            && let Some(starting) = asked_by_message_that_starts(host, agent_id, turn_id, chat.as_ref())?
        {
            return Ok(starting);
        }
        for context in last_known_askers(host, agent_id, chat.as_ref(), turn_id)? {
            if deliveries.iter().all(|known| delivery_id(known) != delivery_id(&context)) {
                deliveries.push(context);
            }
        }
    }
    Ok(deliveries)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_turn_that_wakes_by_itself_keeps_the_turns_that_it_continues() {
        let origins = TurnOrigins::default();
        origins.note("turn/started", &json!({ "turn": { "id": "asked" } }));
        assert_eq!(origins.of("asked"), None);
        origins.note("turn/started", &json!({ "turn": { "id": "wake" }, "unprompted": true, "continues": ["asked"] }));
        origins.note("codebot/turn-continues", &json!({ "turnId": "wake", "continues": "other" }));
        assert_eq!(origins.of("wake"), Some(Origin { turns: vec!["asked".into(), "other".into()], unknown: false, thread: None }));
        origins.note("codebot/turn-continues", &json!({ "turnId": "wake", "continues": null }));
        assert!(origins.of("wake").unwrap().unknown);
        origins.note("turn/started", &json!({ "turn": { "id": "lost" }, "unprompted": true }));
        assert_eq!(origins.of("lost"), Some(Origin { turns: Vec::new(), unknown: true, thread: None }));
    }

    #[test]
    fn a_turn_with_no_named_start_follows_the_turn_before_it_in_the_same_thread() {
        let origins = TurnOrigins::default();
        let starts = |thread: &str, turn: &str, unprompted: bool| {
            origins.note("turn/started", &json!({ "threadId": thread, "turn": { "id": turn }, "unprompted": unprompted }));
        };
        starts("chat", "asked", false);
        starts("task", "other", false);
        starts("chat", "wake", true);
        starts("chat", "wake", true);
        let follows = |turn: &str| Some(Origin { turns: vec![turn.into()], unknown: false, thread: Some("chat".into()) });
        assert_eq!(origins.of("wake"), follows("asked"));
        assert_eq!((origins.thread_of_last("wake"), origins.thread_of_last("asked")), (Some("chat".into()), None));
        starts("chat", "next", false);
        origins.note("codebot/turn-continues", &json!({ "threadId": "chat", "turnId": "next", "continues": null }));
        assert_eq!(origins.of("next"), follows("wake"));
        starts("new", "first", true);
        assert!(origins.of("first").unwrap().unknown);
    }

    #[test]
    fn the_oldest_turns_are_forgotten() {
        let origins = TurnOrigins::default();
        for turn in 0..=KEPT_TURNS {
            origins.add(&turn.to_string(), None, vec!["asked".into()]);
        }
        assert_eq!(origins.of("0"), None);
        assert!(origins.of(&KEPT_TURNS.to_string()).is_some());
    }
}
