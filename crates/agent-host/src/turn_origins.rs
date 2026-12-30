use crate::error::AgentResult;
use crate::host::AgentHost;
use serde_json::Value;
use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

const KEPT_TURNS: usize = 4_000;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct Origin {
    turns: Vec<String>,
    unknown: bool,
}

#[derive(Default)]
struct Kept {
    origins: HashMap<String, Origin>,
    order: VecDeque<String>,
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

    fn add(&self, turn_id: &str, continues: Vec<String>) {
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
        for turn in continues {
            if !origin.turns.contains(&turn) {
                origin.turns.push(turn);
            }
        }
    }

    pub fn note(&self, method: &str, params: &Value) {
        let text = |path: &str| params.pointer(path).and_then(Value::as_str).filter(|text| !text.is_empty());
        match method {
            "turn/started" if params.get("unprompted") == Some(&Value::Bool(true)) => {
                if let Some(turn_id) = text("/turn/id") {
                    self.add(turn_id, strings_in(params.get("continues")));
                }
            }
            "codebot/turn-continues" => {
                if let Some(turn_id) = text("/turnId") {
                    self.add(turn_id, text("/continues").map(str::to_string).into_iter().collect());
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

pub fn asked_or_every_asker(host: &Arc<AgentHost>, agent_id: &str, turn_id: &str) -> AgentResult<Vec<Value>> {
    let Asked { mut deliveries, complete } = asked_by_turn(host, agent_id, turn_id)?;
    if !complete {
        for context in host.mailbox().with(|mailbox| mailbox.a_delivery_of_each_asker(agent_id))? {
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
        assert_eq!(origins.of("wake"), Some(Origin { turns: vec!["asked".into(), "other".into()], unknown: false }));
        origins.note("codebot/turn-continues", &json!({ "turnId": "wake", "continues": null }));
        assert!(origins.of("wake").unwrap().unknown);
        origins.note("turn/started", &json!({ "turn": { "id": "lost" }, "unprompted": true }));
        assert_eq!(origins.of("lost"), Some(Origin { turns: Vec::new(), unknown: true }));
    }

    #[test]
    fn the_oldest_turns_are_forgotten() {
        let origins = TurnOrigins::default();
        for turn in 0..=KEPT_TURNS {
            origins.add(&turn.to_string(), vec!["asked".into()]);
        }
        assert_eq!(origins.of("0"), None);
        assert!(origins.of(&KEPT_TURNS.to_string()).is_some());
    }
}
