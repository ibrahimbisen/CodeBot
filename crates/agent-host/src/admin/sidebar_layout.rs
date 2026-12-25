//! `SidebarLayoutStore` (src/backend/sidebar-layout-store.ts) and the folder helpers of
//! `packages/contracts/src/ipc-sidebar-layout.ts`: the sidebar sections of this computer's server, in
//! `<userData>/codebot-sidebar-layout-v1.json`.
//!
//! The same file (`{"version":2,...}` and a line end; version 1 is read and upgraded on the next write), the same rule
//! for a damaged file (set aside as `<file>.corrupt-<ms>`), the fallback file for a newer version (`<file>.v2`), the
//! same errors, revisions and `sidebar-layout-changed` events. Changes run one at a time (the TS `Semaphore(1)`); a
//! failed write keeps the old layout.
use super::js_object::JsObject;
use crate::files::{self, VersionedLoad};
use crate::error::{AgentError, AgentResult};
use crate::texts;
use codebot_runtime::js_text::{js_trim, utf16_len};
use serde_json::{Map, Value, json};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

pub const PEOPLE: &str = "people";
pub const UNASSIGNED: &str = "unassigned";
/// `SIDEBAR_FOLDER_LEVELS`.
pub const FOLDER_LEVELS: usize = 3;
/// `INPUT_LIMITS.sidebarSections`.
pub const SECTION_LIMIT: usize = 100;
/// `INPUT_LIMITS.sidebarSectionName`.
pub const SECTION_NAME_LIMIT: usize = 40;
const IDENTIFIER_LIMIT: usize = 128;
/// `SIDEBAR_LAYOUT_FILE` of `application-services.ts`.
pub const FILE_NAME: &str = "codebot-sidebar-layout-v1.json";
const CURRENT_VERSION: f64 = 2.0;
const SECTION_TEAMMATE_LIMIT: usize = 32;
const INTEGRATIONS_SECTION: &str = "Integrations";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Section {
    pub id: String,
    pub name: String,
    pub parent_id: Option<String>,
}

impl Section {
    fn to_json(&self) -> Value {
        let mut object = Map::new();
        object.insert("id".into(), json!(self.id));
        object.insert("name".into(), json!(self.name));
        if let Some(parent) = &self.parent_id {
            object.insert("parentId".into(), json!(parent));
        }
        Value::Object(object)
    }

    /// `withParent(section, parentId)`.
    fn with_parent(&self, parent_id: Option<&str>) -> Section {
        Section { id: self.id.clone(), name: self.name.clone(), parent_id: parent_id.map(str::to_string) }
    }
}

/// `SidebarLayoutSnapshot`.
#[derive(Debug, Clone, PartialEq)]
pub struct Layout {
    pub revision: f64,
    pub sections: Vec<Section>,
    pub order: Vec<String>,
    /// `Record<agentId, sectionId>` (values are strings).
    pub agent_assignments: JsObject,
    pub agent_order: Vec<String>,
}

impl Default for Layout {
    /// `DEFAULT_LAYOUT`.
    fn default() -> Self {
        Self {
            revision: 0.0,
            sections: Vec::new(),
            order: vec![PEOPLE.into(), UNASSIGNED.into()],
            agent_assignments: JsObject::new(),
            agent_order: Vec::new(),
        }
    }
}

impl Layout {
    pub fn to_json(&self) -> Value {
        json!({
            "revision": files::json_number(self.revision),
            "sections": self.sections.iter().map(Section::to_json).collect::<Vec<_>>(),
            "order": self.order,
            "agentAssignments": self.agent_assignments.to_json(),
            "agentOrder": self.agent_order,
        })
    }

    /// The stored text: `JSON.stringify({ version: 2, ...layout })` and a line end.
    fn stored_text(&self) -> String {
        let mut object = Map::new();
        object.insert("version".into(), json!(2));
        if let Value::Object(body) = self.to_json() {
            object.extend(body);
        }
        format!("{}\n", Value::Object(object))
    }

    fn assignment(&self, agent_id: &str) -> Option<&str> {
        self.agent_assignments.get(agent_id).and_then(Value::as_str)
    }

    fn section(&self, section_id: &str) -> Option<&Section> {
        self.sections.iter().find(|section| section.id == section_id)
    }

    pub fn section_teammates(&self, agent_id: &str, agents: &[Value]) -> Value {
        let section = self.assignment(agent_id).and_then(|id| self.section(id));
        let Some(section) = section.filter(|section| section.name != INTEGRATIONS_SECTION) else { return Value::Null };
        let rank = |id: &str| self.agent_order.iter().position(|known| known == id).unwrap_or(usize::MAX);
        let mut members: Vec<(usize, Value)> = agents
            .iter()
            .filter_map(|agent| {
                let id = agent.get("id").and_then(Value::as_str)?;
                let own = id != agent_id && self.assignment(id) == Some(section.id.as_str());
                own.then(|| (rank(id), json!({ "id": id, "name": agent.get("name"), "title": agent.get("title") })))
            })
            .collect();
        members.sort_by_key(|(rank, _)| *rank);
        members.truncate(SECTION_TEAMMATE_LIMIT);
        if members.is_empty() {
            return Value::Null;
        }
        json!({ "name": section.name, "members": members.into_iter().map(|(_, member)| member).collect::<Vec<_>>() })
    }
}

/// `SidebarLayoutAction` (already decoded by `parseSidebarFolderAction`).
#[derive(Debug, Clone, PartialEq)]
pub enum Action {
    Create { name: String, agent_id: Option<String>, parent_id: Option<String> },
    Rename { section_id: String, name: String },
    Delete { section_id: String },
    Move { section_id: String, up: bool, steps: Option<f64> },
    Assign { agent_id: String, section_id: Option<String> },
    MoveAgent { agent_id: String, section_id: Option<String>, before_agent_id: Option<String> },
    Nest { section_id: String, parent_id: Option<String>, before_section_id: Option<String> },
}

// ---------- folder helpers (ipc-sidebar-layout.ts) ----------

pub type Parents = HashMap<String, String>;

/// `sidebarFolderParents`: the valid parent of each nested section: known, not itself, no cycle, at most
/// [`FOLDER_LEVELS`] deep (a deeper one hangs under its ancestor of the second level).
pub fn folder_parents(sections: &[Section], order: &[String]) -> Parents {
    let known: HashSet<&str> = sections.iter().map(|section| section.id.as_str()).collect();
    let mut rank: HashMap<&str, usize> = HashMap::new();
    for (index, id) in order.iter().enumerate() {
        rank.insert(id.as_str(), index);
    }
    let mut ordered: Vec<&Section> = sections.iter().collect();
    // A stable sort, as `Array.prototype.sort`; unknown ranks are `Number.MAX_SAFE_INTEGER`.
    ordered.sort_by_key(|section| rank.get(section.id.as_str()).copied().unwrap_or(usize::MAX));
    let mut parents = Parents::new();
    for section in ordered {
        let Some(parent_id) = section.parent_id.as_deref() else { continue };
        if parent_id == section.id || !known.contains(parent_id) {
            continue;
        }
        let mut ancestor = Some(parent_id.to_string());
        while let Some(current) = ancestor.as_deref() {
            if current == section.id {
                break;
            }
            ancestor = parents.get(current).cloned();
        }
        if ancestor.is_none() {
            parents.insert(section.id.clone(), parent_id.to_string());
        }
    }
    for section_id in folder_tree_order(order, &parents) {
        let chain = folder_ancestors(&parents, &section_id);
        if chain.len() >= FOLDER_LEVELS
            && let Some(parent_id) = chain.get(FOLDER_LEVELS - 2)
        {
            parents.insert(section_id, parent_id.clone());
        }
    }
    parents
}

/// `sidebarFolderAncestors`: the ancestors of a section, the root first.
pub fn folder_ancestors(parents: &Parents, section_id: &str) -> Vec<String> {
    let mut chain: Vec<String> = Vec::new();
    let mut parent = parents.get(section_id);
    while let Some(parent_id) = parent {
        if chain.contains(parent_id) {
            break;
        }
        chain.insert(0, parent_id.clone());
        parent = parents.get(parent_id);
    }
    chain
}

/// `sidebarFolderHeight`: the number of levels below a section.
pub fn folder_height(parents: &Parents, section_id: &str) -> usize {
    let mut height = 0;
    for (child_id, parent_id) in parents {
        if parent_id == section_id {
            height = height.max(1 + folder_height(parents, child_id));
        }
    }
    height
}

/// `sidebarFolderTreeOrder`: the order with each folder followed by its children (depth first).
pub fn folder_tree_order(order: &[String], parents: &Parents) -> Vec<String> {
    let present: HashSet<&str> = order.iter().map(String::as_str).collect();
    let mut roots: Vec<String> = Vec::new();
    let mut children: HashMap<String, Vec<String>> = HashMap::new();
    for section_id in order {
        match parents.get(section_id).filter(|parent| present.contains(parent.as_str())) {
            Some(parent) => children.entry(parent.clone()).or_default().push(section_id.clone()),
            None => roots.push(section_id.clone()),
        }
    }
    let mut result: Vec<String> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    fn visit(id: &str, children: &HashMap<String, Vec<String>>, result: &mut Vec<String>, seen: &mut HashSet<String>) {
        if !seen.insert(id.to_string()) {
            return;
        }
        result.push(id.to_string());
        for child in children.get(id).into_iter().flatten() {
            visit(child, children, result, seen);
        }
    }
    for id in &roots {
        visit(id, &children, &mut result, &mut seen);
    }
    for id in order {
        visit(id, &children, &mut result, &mut seen);
    }
    result
}

/// `isCompleteSectionOrder`.
fn is_complete_section_order(order: &[Value], section_ids: &HashSet<String>) -> bool {
    let mut expected: HashSet<&str> = section_ids.iter().map(String::as_str).collect();
    expected.insert(PEOPLE);
    expected.insert(UNASSIGNED);
    let mut seen: HashSet<&str> = HashSet::new();
    order.len() == expected.len()
        && order.iter().all(|id| id.as_str().is_some_and(|id| expected.contains(id) && seen.insert(id)))
}

/// `withFolderTree`: the sections with their valid parent only, and the order in tree order.
fn with_folder_tree(layout: Layout) -> Layout {
    let parents = folder_parents(&layout.sections, &layout.order);
    let sections = layout
        .sections
        .iter()
        .map(|section| section.with_parent(parents.get(&section.id).map(String::as_str)))
        .collect();
    let order = folder_tree_order(&layout.order, &parents);
    Layout { sections, order, ..layout }
}

fn folder_depth(layout: &Layout, section_id: &str) -> usize {
    folder_ancestors(&folder_parents(&layout.sections, &layout.order), section_id).len()
}

/// `requireCustomSection`.
fn require_custom_section<'a>(layout: &'a Layout, section_id: &str) -> AgentResult<&'a Section> {
    layout.section(section_id).ok_or_else(|| AgentError::new("Unknown sidebar section."))
}

/// `validSectionName`: trimmed, not empty, at most 40 UTF-16 units, unique without case.
fn valid_section_name<'a>(name: &str, existing: impl IntoIterator<Item = &'a Section>) -> AgentResult<String> {
    let trimmed = js_trim(name);
    if trimmed.is_empty() {
        return Err(AgentError::text("error.backend.sectionNameRequired"));
    }
    if utf16_len(trimmed) > SECTION_NAME_LIMIT {
        return Err(AgentError::text("error.backend.sectionNameTooLong"));
    }
    let lower = files::js_lower(trimmed);
    if existing.into_iter().any(|section| files::js_lower(&section.name) == lower) {
        return Err(AgentError::text("error.backend.sectionNameDuplicate"));
    }
    Ok(trimmed.to_string())
}

/// `normalizedAgentOrder`: the stored order, then the other chats, each once, only known chats.
fn normalized_agent_order(order: &[String], agent_ids: &[String]) -> Vec<String> {
    let known: HashSet<&str> = agent_ids.iter().map(String::as_str).collect();
    let mut seen: HashSet<&str> = HashSet::new();
    order
        .iter()
        .chain(agent_ids)
        .filter(|id| known.contains(id.as_str()) && seen.insert(id.as_str()))
        .cloned()
        .collect()
}

/// Sets `agentId` to `section` (or deletes it), as `{ ...assignments }` then `[agentId] = ...` / `delete`.
fn assigned(current: &JsObject, agent_id: &str, section: Option<&str>) -> JsObject {
    let mut assignments = current.clone();
    match section {
        Some(section) => assignments.insert(agent_id, json!(section)),
        None => {
            assignments.remove(agent_id);
        }
    }
    assignments
}

/// The result of an action: `None` when the layout stays as it is (the TS `next === current`).
type Applied = AgentResult<Option<Layout>>;

/// `applySidebarLayoutAction`. `chat_ids` is `sidebarChatIds()` in its order (channels, then agents).
pub fn apply(current: &Layout, action: &Action, chat_ids: &[String], new_id: &mut dyn FnMut() -> String) -> Applied {
    let Some(next) = apply_flat(current, action, chat_ids, new_id)? else { return Ok(None) };
    let normalized = with_folder_tree(next);
    if matches!(action, Action::Move { .. }) && normalized.order == current.order {
        return Ok(None);
    }
    Ok(Some(normalized))
}

fn apply_flat(current: &Layout, action: &Action, chat_ids: &[String], new_id: &mut dyn FnMut() -> String) -> Applied {
    let known = |id: &str| chat_ids.iter().any(|candidate| candidate == id);
    match action {
        Action::Create { name, agent_id, parent_id } => {
            if current.sections.len() >= SECTION_LIMIT {
                return Err(AgentError::new(texts::text_with(
                    "error.backend.sidebarSectionLimit",
                    &[("limit", SECTION_LIMIT.into())],
                )));
            }
            let name = valid_section_name(name, &current.sections)?;
            if let Some(agent_id) = agent_id
                && !known(agent_id)
            {
                return Err(AgentError::new("Unknown agent."));
            }
            if let Some(parent_id) = parent_id {
                require_custom_section(current, parent_id)?;
                if folder_depth(current, parent_id) + 1 >= FOLDER_LEVELS {
                    return Err(AgentError::text("error.backend.sidebarFolderTooDeep"));
                }
            }
            let section = Section { id: new_id(), name, parent_id: parent_id.clone() };
            let mut sections = current.sections.clone();
            let mut order = current.order.clone();
            order.push(section.id.clone());
            let agent_assignments = match agent_id {
                Some(agent_id) => assigned(&current.agent_assignments, agent_id, Some(&section.id)),
                None => current.agent_assignments.clone(),
            };
            sections.push(section);
            Ok(Some(Layout {
                revision: current.revision + 1.0,
                sections,
                order,
                agent_assignments,
                agent_order: current.agent_order.clone(),
            }))
        }
        Action::Rename { section_id, name } => {
            let section = require_custom_section(current, section_id)?;
            let name = valid_section_name(name, current.sections.iter().filter(|candidate| candidate.id != section.id))?;
            if name == section.name {
                return Ok(None);
            }
            let sections = current
                .sections
                .iter()
                .map(|candidate| {
                    if candidate.id == section.id { Section { name: name.clone(), ..candidate.clone() } } else { candidate.clone() }
                })
                .collect();
            Ok(Some(Layout { revision: current.revision + 1.0, sections, ..current.clone() }))
        }
        Action::Delete { section_id } => {
            require_custom_section(current, section_id)?;
            let parent_id = folder_parents(&current.sections, &current.order).get(section_id).cloned();
            let sections = current
                .sections
                .iter()
                .filter(|section| section.id != *section_id)
                .map(|section| {
                    if section.parent_id.as_deref() == Some(section_id.as_str()) {
                        section.with_parent(parent_id.as_deref())
                    } else {
                        section.clone()
                    }
                })
                .collect();
            let mut agent_assignments = JsObject::new();
            for (agent_id, assigned_section) in current.agent_assignments.iter() {
                if assigned_section.as_str() != Some(section_id.as_str()) {
                    agent_assignments.insert(agent_id.clone(), assigned_section.clone());
                } else if let Some(parent_id) = &parent_id {
                    agent_assignments.insert(agent_id.clone(), json!(parent_id));
                }
            }
            Ok(Some(Layout {
                revision: current.revision + 1.0,
                sections,
                order: current.order.iter().filter(|id| *id != section_id).cloned().collect(),
                agent_assignments,
                agent_order: current.agent_order.clone(),
            }))
        }
        Action::Nest { section_id, parent_id, before_section_id } => {
            if section_id == PEOPLE || section_id == UNASSIGNED {
                if parent_id.is_some() {
                    return Err(AgentError::text("error.backend.sidebarFolderMoveInvalid"));
                }
            } else {
                require_custom_section(current, section_id)?;
            }
            let parents = folder_parents(&current.sections, &current.order);
            if let Some(parent_id) = parent_id {
                require_custom_section(current, parent_id)?;
                if parent_id == section_id || folder_ancestors(&parents, parent_id).contains(section_id) {
                    return Err(AgentError::text("error.backend.sidebarFolderMoveInvalid"));
                }
            }
            let depth = match parent_id {
                None => 0,
                Some(parent_id) => folder_depth(current, parent_id) + 1,
            };
            if depth + folder_height(&parents, section_id) >= FOLDER_LEVELS {
                return Err(AgentError::text("error.backend.sidebarFolderTooDeep"));
            }
            if let Some(before) = before_section_id {
                if before == section_id || !current.order.contains(before) {
                    return Err(AgentError::new("Unknown sidebar section order target."));
                }
                if parents.get(before) != parent_id.as_ref() {
                    return Err(AgentError::text("error.backend.sidebarFolderMoveInvalid"));
                }
            }
            let mut order: Vec<String> = current.order.iter().filter(|id| *id != section_id).cloned().collect();
            let insertion = match before_section_id {
                None => order.len(),
                // Found: the target is in the order and is not the moved section. `indexOf` would give -1 otherwise,
                // and `splice(-1, 0, x)` inserts before the last item.
                Some(before) => js_splice_index(order.iter().position(|id| id == before), order.len()),
            };
            order.insert(insertion, section_id.clone());
            let sections = current
                .sections
                .iter()
                .map(|section| if section.id == *section_id { section.with_parent(parent_id.as_deref()) } else { section.clone() })
                .collect();
            let next = with_folder_tree(Layout { sections, order, ..current.clone() });
            if next.order == current.order && parents.get(section_id) == parent_id.as_ref() {
                return Ok(None);
            }
            Ok(Some(Layout { revision: current.revision + 1.0, ..next }))
        }
        Action::Move { section_id, up, steps } => {
            let Some(index) = current.order.iter().position(|id| id == section_id) else {
                return Err(AgentError::new("Unknown sidebar section."));
            };
            let steps = steps.unwrap_or(1.0);
            let target = index as f64 + if *up { -steps } else { steps };
            if target < 0.0 || target >= current.order.len() as f64 {
                return Ok(None);
            }
            let mut order = current.order.clone();
            let moved = order.remove(index);
            order.insert(target as usize, moved);
            Ok(Some(Layout { revision: current.revision + 1.0, order, ..current.clone() }))
        }
        Action::Assign { agent_id, section_id } => {
            if !known(agent_id) {
                return Err(AgentError::new("Unknown agent."));
            }
            if let Some(section_id) = section_id {
                require_custom_section(current, section_id)?;
            }
            if current.assignment(agent_id) == section_id.as_deref() {
                return Ok(None);
            }
            let agent_assignments = assigned(&current.agent_assignments, agent_id, section_id.as_deref());
            Ok(Some(Layout { revision: current.revision + 1.0, agent_assignments, ..current.clone() }))
        }
        Action::MoveAgent { agent_id, section_id, before_agent_id } => {
            if !known(agent_id) {
                return Err(AgentError::new("Unknown agent."));
            }
            if let Some(section_id) = section_id {
                require_custom_section(current, section_id)?;
            }
            if let Some(before) = before_agent_id {
                if !known(before) || before == agent_id {
                    return Err(AgentError::new("Unknown agent order target."));
                }
                if current.assignment(before) != section_id.as_deref() {
                    return Err(AgentError::new("Agent order target belongs to another section."));
                }
            }
            let mut agent_order: Vec<String> =
                normalized_agent_order(&current.agent_order, chat_ids).into_iter().filter(|id| id != agent_id).collect();
            let insertion = match before_agent_id {
                Some(before) => js_splice_index(agent_order.iter().position(|id| id == before), agent_order.len()),
                None => {
                    let mut insertion = agent_order.len();
                    for (index, id) in agent_order.iter().enumerate() {
                        if current.assignment(id) == section_id.as_deref() {
                            insertion = index + 1;
                        }
                    }
                    insertion
                }
            };
            agent_order.insert(insertion, agent_id.clone());
            let agent_assignments = assigned(&current.agent_assignments, agent_id, section_id.as_deref());
            if agent_order == current.agent_order
                && agent_assignments.get(agent_id) == current.agent_assignments.get(agent_id)
            {
                return Ok(None);
            }
            Ok(Some(Layout { revision: current.revision + 1.0, agent_assignments, agent_order, ..current.clone() }))
        }
    }
}

/// `Array.prototype.splice(start, 0, item)` with `start` from `indexOf`: -1 is the place before the last item.
fn js_splice_index(found: Option<usize>, len: usize) -> usize {
    match found {
        Some(index) => index,
        None => len.saturating_sub(1),
    }
}

// ---------- the stored file ----------

fn is_identifier_like(id: &str) -> bool {
    !id.is_empty() && utf16_len(id) <= IDENTIFIER_LIMIT
}

/// `isStoredSidebarLayoutBody` then the snapshot of it (`snapshotFromStored` / `snapshotFromLegacyStored`).
fn decode_body(file: &Map<String, Value>) -> Option<(f64, Vec<Section>, Vec<String>, JsObject)> {
    let revision = file.get("revision")?.as_f64()?;
    if revision.fract() != 0.0 || revision < 0.0 {
        return None;
    }
    let sections_value = file.get("sections")?.as_array()?;
    if sections_value.len() > SECTION_LIMIT {
        return None;
    }
    let order = file.get("order")?.as_array()?;
    let assignments = file.get("agentAssignments")?.as_object()?;
    let mut sections = Vec::new();
    let mut ids: HashSet<String> = HashSet::new();
    let mut names: HashSet<String> = HashSet::new();
    for candidate in sections_value {
        let candidate = candidate.as_object()?;
        let id = candidate.get("id")?.as_str()?;
        let name = candidate.get("name")?.as_str()?;
        if !files::is_uuid_v4(id) || name != js_trim(name) || name.is_empty() {
            return None;
        }
        if utf16_len(name) > SECTION_NAME_LIMIT {
            return None;
        }
        let lower = files::js_lower(name);
        if ids.contains(id) || names.contains(&lower) {
            return None;
        }
        ids.insert(id.to_string());
        names.insert(lower);
        // `storedSection`: the parent is kept when it is a string.
        let parent_id = candidate.get("parentId").and_then(Value::as_str).map(str::to_string);
        sections.push(Section { id: id.to_string(), name: name.to_string(), parent_id });
    }
    if !is_complete_section_order(order, &ids) {
        return None;
    }
    let agent_assignments = JsObject::from_map(assignments);
    let valid = agent_assignments
        .iter()
        .all(|(agent_id, section)| is_identifier_like(agent_id) && section.as_str().is_some_and(|s| ids.contains(s)));
    if !valid {
        return None;
    }
    let order = order.iter().filter_map(Value::as_str).map(str::to_string).collect();
    Some((revision, sections, order, agent_assignments))
}

/// The releases of `SIDEBAR_LAYOUT_FORMAT`: version 1 (no agent order) and version 2.
fn decode_release(version: f64, file: &Map<String, Value>) -> Option<Layout> {
    if version != 1.0 && version != 2.0 {
        return None;
    }
    let (revision, sections, order, agent_assignments) = decode_body(file)?;
    if version == 1.0 {
        return Some(with_folder_tree(Layout { revision, sections, order, agent_assignments, agent_order: Vec::new() }));
    }
    let stored_order = file.get("agentOrder")?.as_array()?;
    let mut seen: HashSet<&str> = HashSet::new();
    let mut agent_order = Vec::new();
    for id in stored_order {
        let id = id.as_str()?;
        if !is_identifier_like(id) || !seen.insert(id) {
            return None;
        }
        agent_order.push(id.to_string());
    }
    Some(with_folder_tree(Layout { revision, sections, order, agent_assignments, agent_order }))
}

/// The sidebar layout of this computer's server.
pub struct SidebarLayoutStore {
    path: PathBuf,
    write_path: PathBuf,
    layout: Layout,
    /// `randomUUID` for new sections (a fixed list in the parity replays).
    new_id: Box<dyn FnMut() -> String + Send>,
}

impl SidebarLayoutStore {
    /// `new SidebarLayoutStore(<userData>/codebot-sidebar-layout-v1.json)` and `initialize()`: makes the folder (0700)
    /// and reads the file.
    pub fn open(folder: &Path) -> AgentResult<Self> {
        Self::open_with_ids(folder, Box::new(files::random_uuid))
    }

    pub fn open_with_ids(folder: &Path, new_id: Box<dyn FnMut() -> String + Send>) -> AgentResult<Self> {
        let path = folder.join(FILE_NAME);
        files::make_private_folder(folder).map_err(files::io_failure)?;
        let VersionedLoad { value, write_path } = files::read_versioned(&path, CURRENT_VERSION, decode_release);
        Ok(Self { path, write_path, layout: value.unwrap_or_default(), new_id })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Where the next write goes (the file, or `<file>.v2` beside a file from a newer app).
    pub fn write_path(&self) -> &Path {
        &self.write_path
    }

    /// `getSnapshot()`.
    pub fn snapshot(&self) -> Value {
        self.layout.to_json()
    }

    pub fn layout(&self) -> &Layout {
        &self.layout
    }

    /// `mutate(action, sidebarChatIds())`: the layout after the action, and whether it changed (then the caller sends
    /// `sidebar-layout-changed` with it).
    pub fn mutate(&mut self, action: &Action, chat_ids: &[String]) -> AgentResult<(Value, bool)> {
        let Some(next) = apply(&self.layout, action, chat_ids, &mut self.new_id)? else {
            return Ok((self.snapshot(), false));
        };
        self.commit(next)?;
        Ok((self.snapshot(), true))
    }

    /// `withProfileAssignment(sectionId, operation)`: checks the section, runs `operation` with an `assign` step (the
    /// agent goes into the section), and when `operation` fails after the layout changed, writes the layout of before
    /// with the next revision (the TS rollback). Gives the operation's result.
    pub fn with_profile_assignment<T>(
        &mut self,
        section_id: Option<&str>,
        operation: impl FnOnce(&mut dyn FnMut(&str) -> AgentResult<Value>) -> AgentResult<T>,
    ) -> AgentResult<T> {
        if let Some(section_id) = section_id {
            require_custom_section(&self.layout, section_id)?;
        }
        let previous = self.layout.clone();
        let result = {
            let mut assign = |agent_id: &str| -> AgentResult<Value> {
                let action = Action::Assign { agent_id: agent_id.to_string(), section_id: section_id.map(str::to_string) };
                if let Some(next) = apply(&self.layout, &action, &[agent_id.to_string()], &mut self.new_id)? {
                    self.commit(next)?;
                }
                Ok(self.snapshot())
            };
            operation(&mut assign)
        };
        if result.is_err() && self.layout.revision != previous.revision {
            let revision = self.layout.revision + 1.0;
            self.commit(Layout { revision, ..previous })?;
        }
        result
    }

    /// The steps of [`Self::with_profile_assignment`] for an operation that waits between them (the profile save of a
    /// new agent sends its first message): the section check, which gives the layout of before.
    pub fn begin_profile_assignment(&self, section_id: Option<&str>) -> AgentResult<Layout> {
        if let Some(section_id) = section_id {
            require_custom_section(&self.layout, section_id)?;
        }
        Ok(self.layout.clone())
    }

    /// The `assign(agentId)` step: the agent goes into the section. Gives the layout and whether it changed.
    pub fn assign_profile(&mut self, agent_id: &str, section_id: Option<&str>) -> AgentResult<(Value, bool)> {
        let action = Action::Assign { agent_id: agent_id.to_string(), section_id: section_id.map(str::to_string) };
        let Some(next) = apply(&self.layout, &action, &[agent_id.to_string()], &mut self.new_id)? else {
            return Ok((self.snapshot(), false));
        };
        self.commit(next)?;
        Ok((self.snapshot(), true))
    }

    /// The rollback after a failed operation: the layout of before with the next revision, when the layout changed.
    pub fn undo_profile_assignment(&mut self, previous: Layout) -> AgentResult<Option<Value>> {
        if self.layout.revision == previous.revision {
            return Ok(None);
        }
        let revision = self.layout.revision + 1.0;
        self.commit(Layout { revision, ..previous })?;
        Ok(Some(self.snapshot()))
    }

    /// `removeAgent(agentId)`: the agent leaves its section and the order (no write when it has neither).
    pub fn remove_agent(&mut self, agent_id: &str) -> AgentResult<(Value, bool)> {
        if !self.layout.agent_assignments.contains_key(agent_id) && !self.layout.agent_order.iter().any(|id| id == agent_id) {
            return Ok((self.snapshot(), false));
        }
        let mut next = self.layout.clone();
        next.revision += 1.0;
        next.agent_assignments.remove(agent_id);
        next.agent_order.retain(|candidate| candidate != agent_id);
        self.commit(next)?;
        Ok((self.snapshot(), true))
    }

    /// `placeDuplicateAfter(sourceAgentId, duplicateAgentId, orderedAgentIds)`: the copy goes into the source's section,
    /// before the next chat of that section after the source.
    pub fn place_duplicate_after(
        &mut self,
        source_agent_id: &str,
        duplicate_agent_id: &str,
        ordered_agent_ids: &[String],
    ) -> AgentResult<(Value, bool)> {
        let known = |id: &str| ordered_agent_ids.iter().any(|candidate| candidate == id);
        if !known(source_agent_id) || !known(duplicate_agent_id) {
            return Err(AgentError::new("Unknown agent."));
        }
        let section_id = self.layout.assignment(source_agent_id).map(str::to_string);
        let mut unique = ordered_agent_ids.to_vec();
        let mut seen = HashSet::new();
        unique.retain(|id| seen.insert(id.clone()));
        let order: Vec<String> = normalized_agent_order(&self.layout.agent_order, &unique)
            .into_iter()
            .filter(|id| id != duplicate_agent_id)
            .collect();
        let Some(source_index) = order.iter().position(|id| id == source_agent_id) else {
            return Err(AgentError::new("Unknown source agent order."));
        };
        let before_agent_id = order[source_index + 1..]
            .iter()
            .find(|id| self.layout.assignment(id).map(str::to_string) == section_id)
            .cloned();
        let action = Action::MoveAgent { agent_id: duplicate_agent_id.to_string(), section_id, before_agent_id };
        let Some(next) = apply(&self.layout, &action, &unique, &mut self.new_id)? else {
            return Ok((self.snapshot(), false));
        };
        self.commit(next)?;
        Ok((self.snapshot(), true))
    }

    /// `reconcileAgents(agentIds)`: assignments and order keep only known agents; a `bot-` id of a known agent takes
    /// that agent's id (unless the agent has its own entry). A list without any chat more likely means that the app
    /// could not read them, so it takes nothing away.
    pub fn reconcile_agents(&mut self, agent_ids: &[String]) -> AgentResult<(Value, bool)> {
        if agent_ids.is_empty() {
            return Ok((self.snapshot(), false));
        }
        let known: HashSet<&str> = agent_ids.iter().map(String::as_str).collect();
        let mut renamed_from: HashMap<String, String> = HashMap::new();
        for agent_id in agent_ids {
            let legacy = crate::contracts::legacy_agent_id(agent_id);
            if legacy != *agent_id {
                renamed_from.insert(legacy, agent_id.clone());
            }
        }
        let current_id = |agent_id: &str| -> String {
            if known.contains(agent_id) {
                agent_id.to_string()
            } else {
                renamed_from.get(agent_id).cloned().unwrap_or_else(|| agent_id.to_string())
            }
        };
        let mut agent_assignments = JsObject::new();
        for (agent_id, section_id) in self.layout.agent_assignments.iter() {
            let id = current_id(agent_id);
            if !known.contains(id.as_str()) || (id != *agent_id && self.layout.agent_assignments.contains_key(&id)) {
                continue;
            }
            agent_assignments.insert(id, section_id.clone());
        }
        let mut agent_order: Vec<String> = Vec::new();
        for entry in &self.layout.agent_order {
            let agent_id = current_id(entry);
            if known.contains(agent_id.as_str()) && !agent_order.contains(&agent_id) {
                agent_order.push(agent_id);
            }
        }
        let current = &self.layout;
        if agent_assignments.len() == current.agent_assignments.len()
            && agent_assignments.iter().all(|(agent_id, _)| current.agent_assignments.contains_key(agent_id))
            && agent_order == current.agent_order
        {
            return Ok((self.snapshot(), false));
        }
        let next = Layout { revision: current.revision + 1.0, agent_assignments, agent_order, ..current.clone() };
        self.commit(next)?;
        Ok((self.snapshot(), true))
    }

    /// `#commit`: the file first, then the layout.
    fn commit(&mut self, next: Layout) -> AgentResult<()> {
        files::write_file_atomically(&self.write_path, next.stored_text().as_bytes(), false).map_err(files::io_failure)?;
        self.layout = next;
        Ok(())
    }
}
