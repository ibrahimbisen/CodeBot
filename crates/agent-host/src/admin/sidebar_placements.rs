//! The places of projects and server folders in the sidebar, per person (`codebot-sidebar-placements-v1.json`:
//! `{"version":1,"members":{...}}`): the owner (`owner`) and each team member keep their own nesting, as they keep their
//! own pinned chats. A place is `{ parentId, beforeSectionId }`; the key is a project id or `folder:<section id>`.
//! A new set replaces the whole list of the member. No write when nothing changed.
use crate::error::{AgentError, AgentResult};
use crate::files;
use codebot_db::schema::now_iso;
use codebot_runtime::js_text::utf16_len;
use serde_json::{Map, Value, json};
use std::path::{Path, PathBuf};

/// The key of the owner of this computer.
pub const OWNER_KEY: &str = "owner";
pub const FILE_NAME: &str = "codebot-sidebar-placements-v1.json";
/// The most places that one person keeps.
pub const PLACEMENT_LIMIT: usize = 2000;
const KEY_LIMIT: usize = 200;

fn refused() -> AgentError {
    AgentError::invalid("Invalid sidebar places request.")
}

fn is_key(value: &str) -> bool {
    !value.is_empty() && utf16_len(value) <= KEY_LIMIT
}

fn is_place(value: &Value) -> bool {
    let Some(place) = value.as_object() else { return false };
    place.len() == 2
        && ["parentId", "beforeSectionId"].iter().all(|name| match place.get(*name) {
            Some(Value::Null) => true,
            Some(Value::String(id)) => is_key(id),
            _ => false,
        })
}

/// A list of places: an object of at most [`PLACEMENT_LIMIT`] entries.
fn is_places(value: &Value) -> bool {
    value.as_object().is_some_and(|map| map.len() <= PLACEMENT_LIMIT && map.iter().all(|(key, place)| is_key(key) && is_place(place)))
}

/// `{ placements }` with valid places.
pub fn parse_set_sidebar_placements_input(value: &Value) -> AgentResult<Map<String, Value>> {
    let object = value.as_object().ok_or_else(refused)?;
    if object.keys().any(|key| key != "placements") {
        return Err(refused());
    }
    let places = object.get("placements").ok_or_else(refused)?;
    if !is_places(places) {
        return Err(refused());
    }
    Ok(places.as_object().cloned().unwrap_or_default())
}

#[derive(Debug, Clone, PartialEq)]
struct MemberPlaces {
    placements: Map<String, Value>,
    updated_at: String,
}

fn decode_file(parsed: &Value) -> Option<Vec<(String, MemberPlaces)>> {
    let file = parsed.as_object()?;
    if file.get("version").and_then(Value::as_f64) != Some(1.0) {
        return None;
    }
    let mut decoded = Vec::new();
    for (key, value) in file.get("members")?.as_object()? {
        let Some(member) = value.as_object() else { continue };
        let (Some(places), Some(Value::String(updated_at))) = (member.get("placements"), member.get("updatedAt")) else {
            continue;
        };
        if !is_places(places) {
            continue;
        }
        decoded.push((key.clone(), MemberPlaces { placements: places.as_object().cloned().unwrap_or_default(), updated_at: updated_at.clone() }));
    }
    Some(decoded)
}

/// The places of this computer's server.
pub struct SidebarPlacementStore {
    path: PathBuf,
    members: Vec<(String, MemberPlaces)>,
}

impl SidebarPlacementStore {
    pub fn load(user_data: &Path) -> AgentResult<Self> {
        let path = user_data.join(FILE_NAME);
        let members = files::read_preference(&path, decode_file)?.unwrap_or_default();
        Ok(Self { path, members })
    }

    /// `{ placements, updatedAt }` of one person (`updatedAt` is null before the first save).
    pub fn snapshot(&self, key: &str) -> Value {
        let member = self.members.iter().find(|(member, _)| member == key).map(|(_, places)| places);
        json!({
            "placements": member.map(|member| Value::Object(member.placements.clone())).unwrap_or_else(|| json!({})),
            "updatedAt": member.map(|member| member.updated_at.clone()),
        })
    }

    /// Replaces the places of one person: true when they changed.
    pub fn set(&mut self, key: &str, placements: Map<String, Value>) -> AgentResult<bool> {
        let current = self.members.iter().find(|(member, _)| member == key).map(|(_, places)| places);
        if current.map(|places| &places.placements) == Some(&placements) || (current.is_none() && placements.is_empty()) {
            return Ok(false);
        }
        let mut members = self.members.clone();
        let next = MemberPlaces { placements, updated_at: now_iso() };
        match members.iter_mut().find(|(member, _)| member == key) {
            Some(entry) => entry.1 = next,
            None => members.push((key.to_string(), next)),
        }
        let mut stored = Map::new();
        for (member, places) in &members {
            stored.insert(member.clone(), json!({ "placements": places.placements, "updatedAt": places.updated_at }));
        }
        files::write_json_atomically(&self.path, &json!({ "version": 1, "members": stored }), false).map_err(files::io_failure)?;
        self.members = members;
        Ok(true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_person_keeps_own_places() {
        let folder = tempfile::tempdir().unwrap();
        let mut store = SidebarPlacementStore::load(folder.path()).unwrap();
        assert_eq!(store.snapshot(OWNER_KEY), json!({ "placements": {}, "updatedAt": null }));
        let one = parse_set_sidebar_placements_input(&json!({ "placements": { "p1": { "parentId": "project:p2", "beforeSectionId": null } } })).unwrap();
        assert!(store.set(OWNER_KEY, one.clone()).unwrap());
        assert!(!store.set(OWNER_KEY, one).unwrap(), "no change");
        assert_eq!(store.snapshot("7")["placements"], json!({}));
        let again = SidebarPlacementStore::load(folder.path()).unwrap();
        assert_eq!(again.snapshot(OWNER_KEY)["placements"]["p1"]["parentId"], "project:p2");
    }

    #[test]
    fn places_of_chats_in_a_project_stay_after_a_restart() {
        let folder = tempfile::tempdir().unwrap();
        let mut store = SidebarPlacementStore::load(folder.path()).unwrap();
        let places = parse_set_sidebar_placements_input(&json!({ "placements": {
            "project-1": { "parentId": null, "beforeSectionId": "unassigned" },
            "chat:group-1": { "parentId": "project:project-1", "beforeSectionId": "agent-2" },
            "chat:agent-2": { "parentId": "project:project-1", "beforeSectionId": null },
        } }))
        .unwrap();
        assert!(store.set(OWNER_KEY, places.clone()).unwrap());
        drop(store);
        let restarted = SidebarPlacementStore::load(folder.path()).unwrap();
        let saved = restarted.snapshot(OWNER_KEY);
        assert_eq!(saved["placements"], Value::Object(places));
        assert_eq!(saved["placements"]["chat:group-1"]["beforeSectionId"], "agent-2");
    }

    #[test]
    fn refuses_bad_requests() {
        assert!(parse_set_sidebar_placements_input(&json!({ "placements": {}, "x": 1 })).is_err());
        assert!(parse_set_sidebar_placements_input(&json!({ "placements": { "p": { "parentId": 1, "beforeSectionId": null } } })).is_err());
        assert!(parse_set_sidebar_placements_input(&json!({ "placements": { "p": { "parentId": null } } })).is_err());
        assert!(parse_set_sidebar_placements_input(&json!({ "placements": { "p": { "parentId": null, "beforeSectionId": null } } })).is_ok());
    }
}
