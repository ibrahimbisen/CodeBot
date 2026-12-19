use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde_json::{Map, Value, json};

use super::contract::DockAction;

pub const FILE: &str = "codebot-agent-dock-seats-v1.json";
pub const SEATS_MAX: usize = 24;
pub const TEXT_FULL: &str = "The dock is full. Remove an agent to add this one.";
pub const TEXT_SEAT_GONE: &str = "This agent or channel is not available now. Try again.";
pub const TEXT_SERVER_CHANGED: &str = "The dock shows another server now. Try again.";

const LISTS: [(&str, &str); 2] = [("agent", "available"), ("channel", "availableChannels")];

#[derive(Debug, Default)]
pub struct SeatEdits {
    file: Option<PathBuf>,
    servers: BTreeMap<String, Vec<Value>>,
}

impl SeatEdits {
    pub fn load(file: PathBuf) -> Self {
        let servers = std::fs::read(&file).ok().and_then(|text| serde_json::from_slice::<Value>(&text).ok());
        let servers = servers.as_ref().and_then(Value::as_object).map(read_servers).unwrap_or_default();
        Self { file: Some(file), servers }
    }

    pub fn get(&self, server: &str) -> Option<&Vec<Value>> {
        self.servers.get(server)
    }

    pub fn set(&mut self, server: &str, seats: Vec<Value>) {
        self.servers.insert(server.to_owned(), seats);
        self.save();
    }

    pub fn settle(&mut self, server: &str) {
        if self.servers.remove(server).is_some() {
            self.save();
        }
    }

    fn save(&self) {
        let Some(file) = &self.file else { return };
        if let Err(error) = write(file, &self.servers) {
            tracing::warn!(%error, "The dock seats could not be saved");
        }
    }
}

fn write(file: &Path, servers: &BTreeMap<String, Vec<Value>>) -> std::io::Result<()> {
    if !servers.is_empty() {
        return crate::prefs::write_json_atomically(file, &json!(servers));
    }
    match std::fs::remove_file(file) {
        Err(error) if error.kind() != std::io::ErrorKind::NotFound => Err(error),
        _ => Ok(()),
    }
}

fn read_servers(servers: &Map<String, Value>) -> BTreeMap<String, Vec<Value>> {
    servers
        .iter()
        .filter_map(|(server, seats)| {
            let seats = seats.as_array()?.iter().filter_map(saved_ref).collect();
            Some((server.clone(), seats))
        })
        .collect()
}

fn saved_ref(value: &Value) -> Option<Value> {
    let kind = value.get("kind")?.as_str().filter(|kind| LISTS.iter().any(|(known, _)| known == kind))?;
    let id = value.get("id")?.as_str().filter(|id| !id.is_empty())?;
    Some(json!({ "kind": kind, "id": id }))
}

fn items<'a>(presentation: &'a Value, key: &str) -> &'a [Value] {
    presentation.get(key).and_then(Value::as_array).map_or(&[], Vec::as_slice)
}

fn seat_ref(seat: &Value) -> Option<Value> {
    let kind = seat.get("kind")?.as_str()?;
    Some(json!({ "kind": kind, "id": seat.get(kind)?.get("id")? }))
}

fn temporary(seat: &Value) -> bool {
    seat["temporary"] == true
}

fn shown(presentation: &Value) -> Vec<Value> {
    items(presentation, "seats").iter().filter(|seat| !temporary(seat)).filter_map(seat_ref).collect()
}

fn seat_of(presentation: &Value, wanted: &Value) -> Option<Value> {
    if let Some(seat) = items(presentation, "seats").iter().find(|seat| seat_ref(seat).as_ref() == Some(wanted)) {
        let mut seat = seat.clone();
        seat["temporary"] = json!(false);
        return Some(seat);
    }
    let kind = wanted["kind"].as_str()?;
    let (_, list) = LISTS.iter().find(|(known, _)| *known == kind)?;
    let entry = items(presentation, list).iter().find(|entry| entry["id"] == wanted["id"])?;
    let mut seat = json!({ "kind": kind, "state": null, "temporary": false });
    seat[kind] = entry.clone();
    if kind == "agent" {
        seat["mood"] = json!("idle");
    }
    Some(seat)
}

pub fn edited(presentation: &Value, edit: Option<&Vec<Value>>, action: &DockAction) -> Result<Vec<Value>, &'static str> {
    if presentation["serverId"] != action.value["serverId"] {
        return Err(TEXT_SERVER_CHANGED);
    }
    let wanted = saved_ref(&action.value["seat"]).ok_or(TEXT_SEAT_GONE)?;
    let saved = || presentation.get("saved").and_then(Value::as_array).map(|seats| seats.iter().filter_map(saved_ref).collect());
    let seats: Vec<Value> = edit.cloned().or_else(saved).unwrap_or_else(|| shown(presentation));
    let others = || seats.iter().filter(|seat| **seat != wanted).cloned().collect::<Vec<_>>();
    if action.kind == "remove" {
        return Ok(others());
    }
    let on_dock = shown(presentation);
    if !on_dock.contains(&wanted) {
        if seat_of(presentation, &wanted).is_none() {
            return Err(TEXT_SEAT_GONE);
        }
        if on_dock.len() >= SEATS_MAX {
            return Err(TEXT_FULL);
        }
    }
    if action.kind == "add" && on_dock.contains(&wanted) && seats.contains(&wanted) {
        return Ok(seats);
    }
    let mut next = others();
    let before = saved_ref(&action.value["before"]);
    let place = before.and_then(|before| next.iter().position(|seat| *seat == before)).unwrap_or(next.len());
    next.insert(place, wanted);
    Ok(next)
}

pub fn seated(presentation: &Value, saved: &[Value]) -> Value {
    let mut next = presentation.clone();
    let mut seats: Vec<Value> = saved.iter().filter_map(|wanted| seat_of(presentation, wanted)).take(SEATS_MAX).collect();
    let kept: Vec<Value> = seats.iter().filter_map(seat_ref).collect();
    let (extra, gone): (Vec<&Value>, Vec<&Value>) = items(presentation, "seats")
        .iter()
        .filter(|seat| seat_ref(seat).is_some_and(|seat| !kept.contains(&seat)))
        .partition(|seat| temporary(seat));
    seats.extend(extra.into_iter().take(SEATS_MAX - seats.len()).cloned());
    for (kind, list) in LISTS {
        let on_dock = |entry: &Value| kept.contains(&json!({ "kind": kind, "id": entry["id"] }));
        let back = gone.iter().filter(|seat| seat["kind"] == kind).map(|seat| &seat[kind]);
        let free: Vec<Value> = items(presentation, list).iter().filter(|entry| !on_dock(entry)).chain(back).cloned().collect();
        next[list] = Value::Array(free);
    }
    next["seats"] = Value::Array(seats);
    next
}

#[cfg(test)]
mod tests {
    use super::*;

    fn agent(id: &str) -> Value {
        json!({ "id": id })
    }

    fn seat(id: &str, temporary: bool) -> Value {
        json!({ "kind": "agent", "agent": agent(id), "mood": "idle", "state": null, "temporary": temporary })
    }

    fn wanted(id: &str) -> Value {
        json!({ "kind": "agent", "id": id })
    }

    fn action(kind: &str, id: &str, before: Value) -> DockAction {
        DockAction { kind: kind.into(), value: json!({ "type": kind, "serverId": "s", "seat": wanted(id), "before": before }) }
    }

    fn names(presentation: &Value) -> Vec<String> {
        shown(presentation).iter().map(|seat| seat["id"].as_str().unwrap().to_owned()).collect()
    }

    fn dock(seats: Vec<Value>, available: Vec<Value>) -> Value {
        json!({ "serverId": "s", "seats": seats, "available": available, "availableChannels": [] })
    }

    #[test]
    fn a_seat_is_added_moved_and_removed() {
        let first = dock(vec![seat("a", false), seat("b", false), seat("t", true)], vec![agent("c")]);
        let added = edited(&first, None, &action("add", "c", Value::Null)).unwrap();
        let next = seated(&first, &added);
        assert_eq!(names(&next), ["a", "b", "c"]);
        assert_eq!(next["seats"].as_array().unwrap().len(), 4);
        assert!(next["available"].as_array().unwrap().is_empty());
        let moved = edited(&next, Some(&added), &action("move", "c", wanted("a"))).unwrap();
        let next = seated(&next, &moved);
        assert_eq!(names(&next), ["c", "a", "b"]);
        let removed = edited(&next, Some(&moved), &action("remove", "a", Value::Null)).unwrap();
        let next = seated(&next, &removed);
        assert_eq!(names(&next), ["c", "b"]);
        assert_eq!(next["available"], json!([agent("a")]));
    }

    #[test]
    fn a_hidden_saved_seat_stays_saved() {
        let mut first = dock(vec![seat("a", false)], vec![agent("b")]);
        first["saved"] = json!([wanted("gone"), wanted("a")]);
        assert_eq!(edited(&first, None, &action("add", "b", Value::Null)).unwrap(), [wanted("gone"), wanted("a"), wanted("b")]);
    }

    #[test]
    fn a_seat_that_cannot_be_added_gives_a_reason() {
        let full = dock((0..SEATS_MAX).map(|index| seat(&index.to_string(), false)).collect(), vec![agent("c")]);
        assert_eq!(edited(&full, None, &action("add", "c", Value::Null)), Err(TEXT_FULL));
        assert_eq!(edited(&full, None, &action("add", "gone", Value::Null)), Err(TEXT_SEAT_GONE));
        let other = json!({ "serverId": "other", "seats": [], "available": [agent("c")], "availableChannels": [] });
        assert_eq!(edited(&other, None, &action("add", "c", Value::Null)), Err(TEXT_SERVER_CHANGED));
    }

    #[test]
    fn edits_survive_a_restart_until_they_settle() {
        let folder = tempfile::tempdir().unwrap();
        let file = folder.path().join(FILE);
        SeatEdits::load(file.clone()).set("s", vec![wanted("a")]);
        let mut again = SeatEdits::load(file.clone());
        assert_eq!(again.get("s"), Some(&vec![wanted("a")]));
        again.settle("s");
        assert!(!file.exists());
    }
}
