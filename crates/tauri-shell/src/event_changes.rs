use std::collections::HashMap;

use serde_json::{Map, Value, json};

const REPEATED: [&str; 5] =
    ["conversation", "agent-task-conversation", "queue-changed", "runtime-snapshot", "agents-changed"];

pub fn repeated_event(channel: &str, value: &Value) -> Option<String> {
    if channel != "agent:event" {
        return None;
    }
    let event = value.get("event")?;
    let kind = event.get("type")?.as_str()?;
    if !REPEATED.contains(&kind) {
        return None;
    }
    let text = |value: Option<&Value>| value.and_then(Value::as_str).unwrap_or_default().to_owned();
    let agent = text(event.get("snapshot").and_then(|snapshot| snapshot.get("agentId")));
    let server = text(value.get("serverId"));
    let task = text(event.get("taskId"));
    Some(format!("{server}\n{kind}\n{agent}\n{task}"))
}

pub fn changes(old: &Value, new: &Value) -> Option<Value> {
    match (old, new) {
        (Value::Object(old), Value::Object(new)) => changed_fields(old, new),
        (Value::Array(old), Value::Array(new)) => changed_items(old, new),
        (Value::String(old), Value::String(new)) if !old.is_empty() && new.len() > old.len() => {
            Some(new.strip_prefix(old.as_str()).map_or_else(|| json!({ "v": new }), |added| json!({ "s": added })))
        }
        _ if old == new => None,
        _ => Some(json!({ "v": new })),
    }
}

fn changed_fields(old: &Map<String, Value>, new: &Map<String, Value>) -> Option<Value> {
    let mut fields = Map::new();
    for (key, value) in new {
        let change = match old.get(key) {
            Some(before) => changes(before, value),
            None => Some(json!({ "v": value })),
        };
        if let Some(change) = change {
            fields.insert(key.clone(), change);
        }
    }
    let removed: Vec<&String> = old.keys().filter(|key| !new.contains_key(*key)).collect();
    if fields.is_empty() && removed.is_empty() {
        return None;
    }
    if removed.is_empty() { Some(json!({ "o": fields })) } else { Some(json!({ "o": fields, "d": removed })) }
}

fn item_id(item: &Value) -> Option<&str> {
    item.get("id").and_then(Value::as_str)
}

fn changed_items(old: &[Value], new: &[Value]) -> Option<Value> {
    let mut places = HashMap::new();
    for (index, item) in old.iter().enumerate() {
        if let Some(id) = item_id(item) {
            places.entry(id).or_insert(index);
        }
    }
    let mut parts: Vec<Value> = Vec::new();
    let mut run: Option<(usize, usize)> = None;
    let mut next = 0;
    for item in new {
        let found = match item_id(item) {
            Some(id) if old.get(next).and_then(item_id) == Some(id) => Some(next),
            Some(id) => places.get(id).copied(),
            None => old
                .get(next..)
                .and_then(|rest| rest.iter().position(|before| before == item))
                .map(|offset| next + offset)
                .or_else(|| old.get(next).filter(|before| item_id(before).is_none()).map(|_| next)),
        };
        let change = match found {
            Some(index) => changes(&old[index], item).map(|change| json!({ "i": index, "p": change })),
            None => Some(json!({ "v": item })),
        };
        if let Some(index) = found {
            next = index + 1;
        }
        match (change, found, run) {
            (None, Some(index), Some((start, count))) if start + count == index => run = Some((start, count + 1)),
            (None, Some(index), before) => {
                parts.extend(before.map(|(start, count)| json!([start, count])));
                run = Some((index, 1));
            }
            (change, _, before) => {
                parts.extend(before.map(|(start, count)| json!([start, count])));
                parts.extend(change);
                run = None;
            }
        }
    }
    if parts.is_empty() && run.map_or(0, |(_, count)| count) == old.len() && old.len() == new.len() {
        return None;
    }
    parts.extend(run.map(|(start, count)| json!([start, count])));
    Some(json!({ "a": parts }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn applied(before: &Value, change: &Value) -> Value {
        if change.is_null() {
            return before.clone();
        }
        if let Some(value) = change.get("v") {
            return value.clone();
        }
        if let Some(added) = change.get("s") {
            return json!(format!("{}{}", before.as_str().unwrap(), added.as_str().unwrap()));
        }
        if let Some(parts) = change.get("a") {
            let mut items = Vec::new();
            for part in parts.as_array().unwrap() {
                if let Some(run) = part.as_array() {
                    let (start, count) = (run[0].as_u64().unwrap() as usize, run[1].as_u64().unwrap() as usize);
                    items.extend_from_slice(&before.as_array().unwrap()[start..start + count]);
                } else if let Some(value) = part.get("v") {
                    items.push(value.clone());
                } else {
                    items.push(applied(&before[part["i"].as_u64().unwrap() as usize], &part["p"]));
                }
            }
            return Value::Array(items);
        }
        let mut fields = before.as_object().unwrap().clone();
        for key in change.get("d").and_then(Value::as_array).into_iter().flatten() {
            fields.shift_remove(key.as_str().unwrap());
        }
        for (key, item) in change["o"].as_object().unwrap() {
            let value = applied(fields.get(key).unwrap_or(&Value::Null), item);
            fields.insert(key.clone(), value);
        }
        Value::Object(fields)
    }

    fn message(id: usize, steps: std::ops::Range<usize>) -> Value {
        let steps: Vec<_> = steps.map(|step| json!({ "kind": "command", "text": format!("step {step} of the work") })).collect();
        json!({ "id": format!("message-{id}"), "text": "The text of the message ".repeat(20), "subagents": [{ "id": "a", "steps": steps }] })
    }

    #[test]
    fn a_change_gives_the_new_value() {
        let cases = [
            (json!(null), json!(false)),
            (json!({ "a": 1, "b": [1, 2] }), json!({ "b": [2], "c": null })),
            (json!([]), json!([1])),
            (json!([1, 1, 2]), json!([])),
            (json!([1, 2, 3, 4]), json!([2, 3, 4, 5])),
            (json!([{ "id": "a" }, { "id": "b", "t": "x" }]), json!([{ "id": "b", "t": "xy" }, { "id": "a" }, 7])),
            (json!([{ "id": "a" }, { "id": "a", "n": 1 }]), json!([{ "id": "a", "n": 1 }])),
            (json!({ "text": "ab" }), json!({ "text": "a" })),
            (json!({ "text": "héé" }), json!({ "text": "hééé 😀" })),
            (json!([{ "v": 1 }]), json!([{ "v": 2 }, { "a": 1 }])),
            (json!([message(1, 0..40), message(2, 3..9)]), json!([message(2, 4..10), message(3, 0..1)])),
        ];
        for (old, new) in cases {
            let change = changes(&old, &new).expect("a change");
            assert_eq!(applied(&old, &change), new, "{change}");
            assert_eq!(changes(&new, &new), None);
        }
    }

    #[test]
    fn one_new_step_sends_a_small_change() {
        let old: Vec<_> = (0..100).map(|id| message(id, 0..40)).collect();
        let mut new = old.clone();
        new[60] = message(60, 1..41);
        let change = changes(&json!(old), &json!(new)).expect("a change").to_string();
        assert!(change.len() < 200, "{change}");
        assert!(json!(new).to_string().len() > 200_000);
    }

    #[test]
    fn only_whole_states_are_repeated_events() {
        let snapshot = json!({ "agentId": "agent-1", "messages": [] });
        let event = |kind: &str| json!({ "serverId": "local", "event": { "type": kind, "snapshot": snapshot } });
        assert!(repeated_event("agent:event", &event("conversation")).is_some());
        assert_ne!(
            repeated_event("agent:event", &event("conversation")),
            repeated_event("agent:event", &event("queue-changed"))
        );
        assert!(repeated_event("agent:event", &event("conversation-delta")).is_none());
        assert!(repeated_event("other", &event("conversation")).is_none());
    }
}
