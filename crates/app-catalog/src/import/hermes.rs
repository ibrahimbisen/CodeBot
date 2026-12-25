//! `HermesImportService` (`src/main/hermes-import-service.ts`): the preview of the Hermes profiles of a folder, and
//! each chosen profile as an agent (a profile imported before updates its agent; `codebot-hermes-imports-v1.json`
//! keeps which agent each profile folder became).
use std::path::{Path, PathBuf};
use std::sync::{Mutex, PoisonError};

use codebot_app_services::AppServices;
use serde_json::{Map, Value, json};

use super::hermes_reader::{self, Profile, limits};
use super::service::{bounded, server_timezone, service_error};
use crate::agent_text::{source_text, text};
use crate::error::{ChannelError, Outcome};
use crate::js::{IDENTIFIER_LIMIT, js_len, js_slice_to, now_ms};

const SKILL_STAGING: &str = ".codebot/import-skills";
const SOUL_POINTER: &str = "\n\nThe full persona is in imported/hermes/SOUL.md. Read it before your first task.";
const LINKS_VERSION: f64 = 1.0;
/// `HERMES_IMPORT_LINKS_FILE`.
pub const LINKS_FILE: &str = "codebot-hermes-imports-v1.json";
const AGENT_DESCRIPTION: usize = 2_000;
const AGENT_MEMORY_TEXT: usize = 500;
const AGENTS: usize = 100;

struct Staged {
    token: String,
    profiles: Vec<Profile>,
}

/// One chosen profile of `apply` (`{ key, allow }`).
pub struct Choice {
    pub key: String,
    pub allow: Vec<String>,
}

fn text_of(value: &Value, key: &str) -> String {
    value.get(key).and_then(Value::as_str).unwrap_or_default().to_owned()
}

fn message(error: &ChannelError) -> String {
    super::archive::error_text(error)
}

async fn blocking<T: Send + 'static>(work: impl FnOnce() -> Outcome<T> + Send + 'static) -> Outcome<T> {
    tokio::task::spawn_blocking(work).await.map_err(|error| ChannelError::plain(error.to_string()))?
}

/// `realpath(path)`.
fn realpath(path: &Path) -> Outcome<PathBuf> {
    std::fs::canonicalize(path).map_err(|error| crate::node_file::io_error(&error, "realpath", Some(path), None))
}

/// `personaInstructions(soul)`: the persona as the agent's instructions, cut at a paragraph when it is too long.
fn persona_instructions(soul: &str) -> (String, bool) {
    if js_len(soul) <= AGENT_DESCRIPTION {
        return (soul.to_owned(), false);
    }
    let room = AGENT_DESCRIPTION - js_len(SOUL_POINTER);
    let start = js_slice_to(soul, room);
    let paragraph = start.rfind("\n\n").map(|at| (at, js_len(&start[..at])));
    let kept = match paragraph {
        Some((at, units)) if units as f64 > room as f64 / 2.0 => &start[..at],
        _ => start,
    };
    (format!("{}{SOUL_POINTER}", kept.trim_end_matches(crate::js::is_js_space)), true)
}

/// `names(values)`.
fn names(values: &[String]) -> Vec<String> {
    values.iter().take(limits::NAMES).map(|value| js_slice_to(value, limits::NAME).to_owned()).collect()
}

/// One item of the preview: `{ names: [], count: 0, reason: null, ...entry }`.
fn item(id: String, kind: &str, status: &str, names: Vec<String>, count: usize, reason: Option<&str>) -> Value {
    json!({ "names": names, "count": count, "reason": reason, "id": id, "kind": kind, "status": status })
}

/// `previewProfile(profile, agent, mcpNames)`.
fn preview_profile(profile: &Profile, agent: Option<&Value>, mcp_names: &[String]) -> Value {
    let mut items = Vec::new();
    if let Some(soul) = &profile.soul {
        items.push(item("instructions".into(), "instructions", "ready", vec![], js_len(soul), None));
    } else if profile.soul_default {
        items.push(item("instructions".into(), "instructions", "skipped", vec![], 0, Some("defaultSoul")));
    }
    if !profile.memories.is_empty() {
        items.push(item("memories".into(), "memories", "ready", vec![], profile.memories.len(), None));
    }
    let plain: Vec<String> = profile.skills.iter().filter(|skill| !skill.scripts).map(|skill| skill.slug.clone()).collect();
    if !plain.is_empty() {
        items.push(item("skills".into(), "skills", "ready", names(&plain), plain.len(), None));
    }
    for skill in profile.skills.iter().filter(|skill| skill.scripts) {
        let id = format!("skill:{}", skill.slug);
        items.push(item(id, "skill", "approve", vec![skill.slug.clone()], 1, Some("scripts")));
    }
    for (name, reason) in &profile.skipped_skills {
        items.push(item(format!("skipped-skill:{name}"), "skill", "skipped", vec![name.clone()], 1, Some(reason)));
    }
    if profile.built_in_skills > 0 {
        items.push(item("builtInSkills".into(), "builtInSkills", "skipped", vec![], profile.built_in_skills, Some("builtIn")));
    }
    for server in &profile.mcp_servers {
        let name = text_of(server, "name");
        let taken = mcp_names.contains(&name.to_lowercase()) || name.is_empty();
        let (status, reason) = if taken { ("skipped", "mcpNameTaken") } else { ("approve", "mcpOff") };
        items.push(item(format!("mcp:{name}"), "mcpServer", status, vec![name], 1, Some(reason)));
    }
    if !profile.routines.is_empty() {
        let routine_names: Vec<String> = profile.routines.iter().map(|routine| routine.name.clone()).collect();
        items.push(item("routines".into(), "routines", "ready", names(&routine_names), routine_names.len(), None));
    }
    for (index, (name, reason)) in profile.skipped_routines.iter().enumerate() {
        items.push(item(format!("routine:{index}"), "routine", "skipped", vec![name.clone()], 1, Some(reason)));
    }
    if let Some(backend) = &profile.terminal_backend {
        items.push(item("terminal".into(), "terminal", "skipped", vec![backend.clone()], 0, Some("terminalBackend")));
    }
    if !profile.gateways.is_empty() {
        items.push(item("gateway".into(), "gateway", "skipped", names(&profile.gateways), 0, Some("gateway")));
    }
    if !profile.secret_names.is_empty() {
        let count = profile.secret_names.len();
        items.push(item("secrets".into(), "secrets", "skipped", names(&profile.secret_names), count, Some("secrets")));
    }
    if profile.has_history {
        items.push(item("history".into(), "history", "skipped", vec![], 0, Some("history")));
    }
    let items: Vec<Value> = items
        .into_iter()
        .take(limits::ITEMS)
        .map(|mut entry| {
            let id = js_slice_to(entry["id"].as_str().unwrap_or_default(), limits::NAME + 16).to_owned();
            entry["id"] = json!(id);
            entry
        })
        .collect();
    json!({
        "key": profile.key,
        "name": profile.name,
        "path": hermes_reader::display_path(&profile.directory),
        "model": profile.model,
        "agent": agent.map(|agent| json!({ "id": text_of(agent, "id"), "name": text_of(agent, "name") })),
        "items": items,
    })
}

/// `decodeLinks(value)`.
fn decode_links(value: &Value) -> Map<String, Value> {
    let mut links = Map::new();
    let Some(record) = value.as_object() else { return links };
    if record.get("version").and_then(Value::as_f64) != Some(LINKS_VERSION) {
        return links;
    }
    let Some(stored) = record.get("links").and_then(Value::as_object) else { return links };
    for (directory, agent_id) in stored {
        if let Some(id) = agent_id.as_str().filter(|id| !id.is_empty() && js_len(id) <= IDENTIFIER_LIMIT) {
            links.insert(directory.clone(), json!(id));
        }
    }
    links
}

fn link_of(links: &Map<String, Value>, directory: &Path) -> String {
    links.get(&*directory.to_string_lossy()).and_then(Value::as_str).unwrap_or_default().to_owned()
}

/// `HermesImportService`.
pub struct HermesImportService {
    services: AppServices,
    user_data: PathBuf,
    staged: Mutex<Option<Staged>>,
}

impl HermesImportService {
    pub fn new(services: AppServices, user_data: PathBuf) -> Self {
        Self { services, user_data, staged: Mutex::new(None) }
    }

    fn links_path(&self) -> PathBuf {
        self.user_data.join(LINKS_FILE)
    }

    fn timezone(&self) -> String {
        server_timezone(&self.user_data)
    }

    /// `#readLinks()`: none when the file is missing or damaged.
    async fn read_links(&self) -> Map<String, Value> {
        let path = self.links_path();
        let read = tokio::task::spawn_blocking(move || std::fs::read_to_string(path).ok()).await.ok().flatten();
        read.filter(|text| !text.is_empty())
            .and_then(|text| serde_json::from_str::<Value>(&text).ok())
            .map(|value| decode_links(&value))
            .unwrap_or_default()
    }

    async fn write_links(&self, links: &Map<String, Value>) -> Outcome<()> {
        let (path, value) = (self.links_path(), json!({ "version": 1, "links": links }));
        blocking(move || crate::node_file::write_json_file(&path, &value)).await
    }

    /// `stage(root)`: the preview of the profiles under the folder, or none.
    pub async fn stage(&self, root: &Path) -> Outcome<Value> {
        *self.staged.lock().unwrap_or_else(PoisonError::into_inner) = None;
        let real = std::fs::canonicalize(root).unwrap_or_else(|_| root.to_owned());
        let (folder, timezone) = (real.clone(), self.timezone());
        let read = blocking(move || hermes_reader::read_profiles(&folder, &timezone, now_ms())).await?;
        let Some(read) = read else { return Ok(Value::Null) };
        let mut profiles = Vec::new();
        for mut profile in read {
            profile.directory = realpath(&profile.directory)?;
            profiles.push(profile);
        }
        let token = uuid::Uuid::new_v4().to_string();
        let staged = Staged { token: token.clone(), profiles: profiles.clone() };
        *self.staged.lock().unwrap_or_else(PoisonError::into_inner) = Some(staged);
        let links = self.read_links().await;
        let agents_service = self.services.agents();
        let agents = agents_service.list_agents().await.map_err(service_error)?;
        let mcp_names: Vec<String> = agents_service
            .list_mcp_servers()
            .await
            .map_err(service_error)?
            .iter()
            .map(|server| text_of(server, "name").to_lowercase())
            .collect();
        let previews: Vec<Value> = profiles
            .iter()
            .map(|profile| {
                let linked = link_of(&links, &profile.directory);
                let agent = agents.iter().find(|agent| text_of(agent, "id") == linked);
                preview_profile(profile, agent, &mcp_names)
            })
            .collect();
        Ok(json!({ "token": token, "home": hermes_reader::display_path(&real), "profiles": previews }))
    }

    /// `discard(token)`.
    pub fn discard(&self, token: &str) {
        let mut staged = self.staged.lock().unwrap_or_else(PoisonError::into_inner);
        if staged.as_ref().is_some_and(|staged| staged.token == token) {
            *staged = None;
        }
    }

    /// `apply(input)`.
    pub async fn apply(&self, token: &str, choices: &[Choice]) -> Outcome<Value> {
        let profiles = {
            let staged = self.staged.lock().unwrap_or_else(PoisonError::into_inner);
            match staged.as_ref() {
                Some(staged) if staged.token == token => staged.profiles.clone(),
                _ => return Err(ChannelError::plain(text("error.import.hermesClosed"))),
            }
        };
        let selected: Vec<(&Profile, &Vec<String>)> = choices
            .iter()
            .filter_map(|choice| profiles.iter().find(|profile| profile.key == choice.key).map(|p| (p, &choice.allow)))
            .collect();
        if selected.len() != choices.len() {
            return Err(ChannelError::plain(text("error.import.hermesProfileMissing")));
        }
        let mut links = self.read_links().await;
        let agents = self.services.agents();
        let existing = agents.list_agents().await.map_err(service_error)?;
        let target_of = |links: &Map<String, Value>, profile: &Profile| {
            let linked = link_of(links, &profile.directory);
            existing.iter().find(|agent| text_of(agent, "id") == linked).cloned()
        };
        let creates = selected.iter().filter(|(profile, _)| target_of(&links, profile).is_none()).count();
        if existing.len() + creates > AGENTS {
            return Err(ChannelError::plain(source_text(
                "error.import.serverAgentLimit",
                &[("limit", &AGENTS.to_string())],
            )));
        }
        *self.staged.lock().unwrap_or_else(PoisonError::into_inner) = None;
        let (mut imported, mut skipped, mut warnings, mut done) = (Vec::new(), Vec::new(), Vec::new(), Vec::new());
        for (profile, allow) in &selected {
            let target = target_of(&links, profile);
            match self.import_profile(profile, allow, target.as_ref(), &mut warnings).await {
                Err(error) => {
                    skipped.push(json!({ "key": profile.key, "name": profile.name, "reason": message(&error) }));
                    continue;
                }
                Ok(agent) => {
                    links.insert(profile.directory.to_string_lossy().into_owned(), json!(text_of(&agent, "id")));
                    imported.push(agent);
                    done.push((*profile, *allow));
                }
            }
            if self.write_links(&links).await.is_err() {
                warnings.push(source_text("error.import.hermesLinkNotSaved", &[("name", &profile.name)]));
            }
        }
        self.add_mcp_servers(&done, &mut warnings).await?;
        let now = agents.list_agents().await.map_err(service_error)?;
        let agents_now: Vec<Value> = imported
            .into_iter()
            .map(|agent| now.iter().find(|known| text_of(known, "id") == text_of(&agent, "id")).cloned().unwrap_or(agent))
            .collect();
        Ok(json!({
            "agents": agents_now,
            "skipped": skipped,
            "channels": [],
            "skippedChannels": [],
            "warnings": bounded(&warnings),
        }))
    }

    async fn import_profile(
        &self,
        profile: &Profile,
        allow: &[String],
        target: Option<&Value>,
        warnings: &mut Vec<String>,
    ) -> Outcome<Value> {
        let instructions = profile.soul.as_deref().map(persona_instructions);
        let agents = self.services.agents();
        let agent = match (target, &instructions) {
            (Some(target), Some((description, _))) => agents
                .update_agent(json!({ "agentId": text_of(target, "id"), "description": description }), None, false)
                .await
                .map_err(service_error)?,
            (Some(target), None) => target.clone(),
            (None, _) => {
                let description = instructions.as_ref().map(|(text, _)| text.clone()).unwrap_or_default();
                let input = json!({
                    "name": profile.name,
                    "description": description,
                    "avatarSeed": avatar_seed(&profile.key),
                    "avatarHue": null,
                });
                agents.create_agent_profile(input).await.map_err(service_error)?
            }
        };
        let mut published: Vec<(String, u64)> = Vec::new();
        let filled = self.fill_profile(&agent, profile, allow, instructions.as_ref(), warnings, &mut published).await;
        if let Err(error) = filled {
            if target.is_none() {
                let _ = agents.delete_agent(&text_of(&agent, "id")).await;
                let skills = self.services.skills();
                for (id, revision) in published.iter().rev() {
                    let _ = skills.library_withdraw(id, *revision).await;
                }
            }
            return Err(error);
        }
        Ok(agent)
    }

    async fn fill_profile(
        &self,
        agent: &Value,
        profile: &Profile,
        allow: &[String],
        instructions: Option<&(String, bool)>,
        warnings: &mut Vec<String>,
        published: &mut Vec<(String, u64)>,
    ) -> Outcome<()> {
        let agent_id = text_of(agent, "id");
        let workspace = PathBuf::from(text_of(agent, "workspacePath"));
        if let (Some((_, true)), Some(soul)) = (instructions, &profile.soul) {
            let (folder, soul) = (workspace.join("imported").join("hermes"), soul.clone());
            blocking(move || {
                std::fs::create_dir_all(&folder)
                    .map_err(|error| crate::node_file::io_error(&error, "mkdir", Some(&folder), None))?;
                let path = folder.join("SOUL.md");
                std::fs::write(&path, soul).map_err(|error| crate::node_file::io_error(&error, "open", Some(&path), None))
            })
            .await?;
            warnings.push(source_text(
                "error.import.hermesSoulLong",
                &[("name", &profile.name), ("limit", &AGENT_DESCRIPTION.to_string())],
            ));
        }
        for skill in &profile.skills {
            let allowed = allow.contains(&format!("skill:{}", skill.slug));
            if skill.scripts && !allowed {
                continue;
            }
            if let Err(error) = self.install_skill(&agent_id, &workspace, skill, allowed, published).await {
                warnings.push(source_text(
                    "error.import.hermesSkillSkipped",
                    &[("name", &profile.name), ("skill", &skill.slug), ("reason", &message(&error))],
                ));
            }
        }
        let agents = self.services.agents();
        let routine_names: Vec<String> = agents
            .list_routines(&agent_id)
            .await
            .map_err(service_error)?
            .iter()
            .map(|routine| text_of(routine, "name"))
            .collect();
        for routine in &profile.routines {
            if routine_names.contains(&routine.name) {
                continue;
            }
            let timezone = self.timezone();
            let Some(schedule) = hermes_reader::routine_schedule(&routine.source, &timezone, now_ms()) else {
                warnings.push(source_text("error.import.routineInvalid", &[("name", &profile.name), ("routine", &routine.name)]));
                continue;
            };
            let input = json!({
                "agentId": agent_id,
                "name": routine.name,
                "instruction": routine.instruction,
                "active": routine.active,
                "timezone": timezone,
                "schedule": schedule,
            });
            if let Err(error) = agents.create_routine(input, json!({ "recordConversationEvent": false })).await {
                warnings.push(source_text(
                    "error.import.routineSkipped",
                    &[("name", &profile.name), ("routine", &routine.name), ("reason", &message(&service_error(error)))],
                ));
            }
        }
        self.add_memories(&agent_id, profile, warnings).await
    }

    /// `#installSkill(agent, skill, allowed, published)`.
    async fn install_skill(
        &self,
        agent_id: &str,
        workspace: &Path,
        skill: &hermes_reader::Skill,
        allowed: bool,
        published: &mut Vec<(String, u64)>,
    ) -> Outcome<()> {
        let directory = skill.directory.clone();
        let files = blocking(move || hermes_reader::read_skill_files(&directory)).await?;
        if !allowed && hermes_reader::has_skill_code(files.iter().map(|(path, _)| path.as_str())) {
            return Err(ChannelError::plain(text("error.import.hermesSkillCodeAdded")));
        }
        let skills = self.services.skills();
        let library = skills.library_list().await.map_err(service_error)?;
        let current = library.iter().find(|candidate| text_of(candidate, "slug") == skill.slug);
        let folder = format!("{SKILL_STAGING}/{}", skill.slug);
        let mut target = workspace.to_path_buf();
        for part in folder.split('/') {
            target.push(part);
        }
        let clear = |target: PathBuf| async move {
            let _ = tokio::task::spawn_blocking(move || std::fs::remove_dir_all(target)).await;
        };
        clear(target.clone()).await;
        let staged: Outcome<()> = async {
            let (root, tree) = (target.clone(), files);
            blocking(move || super::archive::write_tree(&root, &tree)).await?;
            let revision = match current {
                Some(current) => {
                    let version = current.get("version").and_then(Value::as_u64).unwrap_or_default();
                    skills.library_revise(agent_id, &text_of(current, "id"), version, &folder).await
                }
                None => skills.library_create(agent_id, &folder).await,
            }
            .map_err(service_error)?;
            let (id, version) = (text_of(&revision, "id"), revision.get("version").and_then(Value::as_u64).unwrap_or_default());
            published.push((id.clone(), version));
            skills.install_local(agent_id, &id, version).await.map(drop).map_err(service_error)
        }
        .await;
        clear(target).await;
        staged
    }

    /// `#addMemories(agent, profile, warnings)`: the memories the agent does not have yet, as many as fit.
    async fn add_memories(&self, agent_id: &str, profile: &Profile, warnings: &mut Vec<String>) -> Outcome<()> {
        let agents = self.services.agents();
        let memories = agents.list_memories(agent_id).await.map_err(service_error)?;
        let known: Vec<String> = memories.iter().map(|memory| text_of(memory, "text")).collect();
        let fresh: Vec<&String> = profile.memories.iter().filter(|text| !known.contains(text)).collect();
        let fitting: Vec<&String> = fresh.iter().copied().filter(|text| js_len(text) <= AGENT_MEMORY_TEXT).collect();
        if fitting.len() < fresh.len() {
            warnings.push(source_text(
                "error.import.memoriesSkipped",
                &[
                    ("name", &profile.name),
                    ("count", &(fresh.len() - fitting.len()).to_string()),
                    ("limit", &AGENT_MEMORY_TEXT.to_string()),
                ],
            ));
        }
        let limit = agents.memory_limit().await.map_err(service_error)? as usize;
        let room = limit.saturating_sub(memories.len());
        if fitting.len() > room {
            warnings.push(source_text("error.import.memoryLimit", &[("name", &profile.name), ("limit", &limit.to_string())]));
        }
        for memory in fitting.into_iter().take(room) {
            agents.create_memory(json!({ "agentId": agent_id, "text": memory })).await.map_err(service_error)?;
        }
        if memories.is_empty() {
            agents.initialize_memory_selection(agent_id).await.map_err(service_error)?;
        }
        Ok(())
    }

    /// `#addMcpServers(selected, warnings)`: the approved MCP servers whose names are free, turned off.
    async fn add_mcp_servers(&self, selected: &[(&Profile, &Vec<String>)], warnings: &mut Vec<String>) -> Outcome<()> {
        let agents = self.services.agents();
        let mut names: Vec<String> = agents
            .list_mcp_servers()
            .await
            .map_err(service_error)?
            .iter()
            .map(|server| text_of(server, "name").to_lowercase())
            .collect();
        for (profile, allow) in selected {
            for server in &profile.mcp_servers {
                let name = text_of(server, "name");
                if !allow.contains(&format!("mcp:{name}")) || names.contains(&name.to_lowercase()) {
                    continue;
                }
                if let Err(error) = agents.save_mcp_server(json!({ "config": server })).await {
                    warnings.push(source_text(
                        "error.import.transferSettingSkipped",
                        &[("name", &name), ("reason", &message(&service_error(error)))],
                    ));
                    continue;
                }
                names.push(name.to_lowercase());
                warnings.push(source_text("error.import.transferMcpValues", &[("name", &name)]));
            }
        }
        Ok(())
    }
}

fn avatar_seed(key: &str) -> String {
    format!("hermes-{}-{}", key.replace('_', "-"), uuid::Uuid::new_v4())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_profile_key_with_an_underscore_gives_a_valid_seed() {
        for key in ["writer_bot", "coder", &"a_".repeat(32)] {
            let seed = avatar_seed(key);
            assert!(seed.len() <= 128, "{seed}");
            assert!(seed.bytes().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b':' || c == b'-'), "{seed}");
        }
        assert!(avatar_seed("writer_bot").starts_with("hermes-writer-bot-"));
    }

    #[test]
    fn a_long_persona_is_cut_at_a_paragraph() {
        assert_eq!(persona_instructions("short"), ("short".to_owned(), false));
        let soul = format!("{}\n\n{}", "a".repeat(1500), "b".repeat(1000));
        let (description, long) = persona_instructions(&soul);
        assert!(long);
        assert_eq!(description, format!("{}{SOUL_POINTER}", "a".repeat(1500)));
        let soul = format!("{}\n\n{}", "a".repeat(100), "b".repeat(3000));
        let (description, _) = persona_instructions(&soul);
        assert_eq!(js_len(&description), AGENT_DESCRIPTION);
    }

    #[test]
    fn links_keep_valid_agent_ids() {
        let links = decode_links(&json!({ "version": 1, "links": { "/a": "id1", "/b": "", "/c": 3 } }));
        assert_eq!(Value::Object(links), json!({ "/a": "id1" }));
        assert!(decode_links(&json!({ "version": 2, "links": { "/a": "id1" } })).is_empty());
    }
}
