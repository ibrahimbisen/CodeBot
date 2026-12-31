//! `AgentImportService` (`src/main/agent-import-service.ts`) for this app: an agent export (zip) is staged for its
//! preview, then the chosen agents and channels are made from it (skills, files, routines, memories, avatar); an
//! agent or channel that fails is undone and named in the result. The exports that other computers send are in
//! `uploads.rs`.
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::Instant;

use base64::Engine;
use codebot_app_services::{AppServices, AvatarImage, ServiceError};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use super::archive::{self, Archive, Entry, Limits, MANIFEST_MAX_BYTES, error_text};
use super::manifest::{self, Agent, Channel, MANIFEST, limits};
use super::uploads::{self, CHOICE_WITHIN, Sent, Slot, Slots};
use crate::agent_text::{source_text, text};
use crate::error::{ChannelError, Outcome};
use crate::js::{js_len, js_slice_to, js_trim};
use crate::node_file::io_error;

const SKILL_STAGING: &str = ".codebot/import-skills";
const IMPORTED_FILES: &str = "imported";
const LOCAL_IMPORT_OWNER: &str = "local";
const SKILL_NAME_BASE: usize = 56;

pub(crate) fn service_error(error: ServiceError) -> ChannelError {
    ChannelError { message: error.message, reference: error.reference }
}

/// `IMPORT_ARCHIVE`.
pub fn import_limits() -> Limits {
    Limits {
        files: 200_000,
        bytes: None,
        expanded_too_large: source_text("error.import.tooManyFiles", &[("limit", "200000")]),
        invalid: text("error.import.zipInvalid"),
    }
}

/// `StagedImport`.
pub(super) struct Staged {
    path: PathBuf,
    fingerprint: String,
    limits: Limits,
    agents: Vec<Agent>,
    channels: Vec<Channel>,
    wrapper: String,
    avatars: HashMap<String, AvatarImage>,
    /// The file of another computer: it goes away with the import.
    _sent: Option<Sent>,
}

/// `AgentImportCaller`: the person of another computer who imports.
pub struct Caller {
    pub id: String,
    pub name: String,
    pub timezone: Option<String>,
    /// The import may change the skills that this computer has.
    pub revise_skills: bool,
    pub member_id: Option<String>,
}

/// `ImportSkill` and the result of `renameSkill`.
#[derive(Clone)]
struct ImportSkill {
    files: Vec<(String, Vec<u8>)>,
    slug: String,
}

/// `ImportContext`.
struct Context {
    actor: Value,
    timezone: String,
    revise_skills: bool,
    member_id: Option<String>,
    skills: HashMap<String, String>,
    renamed: HashMap<String, ImportSkill>,
}

/// `message(error)`.
fn message(error: &ChannelError) -> String {
    error_text(error)
}

/// `bounded(warnings)`.
pub fn bounded(warnings: &[String]) -> Vec<String> {
    warnings.iter().take(limits::WARNINGS).map(|text| js_slice_to(text, archive::MESSAGE_LIMIT).to_owned()).collect()
}

/// `wrapperFolder(names)`: the one top folder of every entry, when the manifest is not at the top.
fn wrapper_folder(names: &[&str]) -> String {
    if names.contains(&MANIFEST) {
        return String::new();
    }
    let mut roots: Vec<&str> = Vec::new();
    for name in names {
        let root = name.split('/').next().unwrap_or_default();
        if !roots.contains(&root) {
            roots.push(root);
        }
    }
    match roots.as_slice() {
        [root] if !root.is_empty() && names.iter().all(|name| name.contains('/')) => format!("{root}/"),
        _ => String::new(),
    }
}

/// `gigabytes(bytes, round)`: one decimal.
pub(super) fn gigabytes(bytes: u64, round: fn(f64) -> f64) -> String {
    format!("{:.1}", round(bytes as f64 / 1024f64.powi(3) * 10.0) / 10.0)
}

/// `diskSpace(path).freeBytes`.
pub fn free_bytes(path: &Path) -> Option<u64> {
    codebot_os::machine::read_disk(path).map(|disk| disk.free_bytes)
}

/// `skillDigest(files)`.
fn skill_digest(files: &[(String, Vec<u8>)]) -> String {
    let mut sorted: Vec<&(String, Vec<u8>)> = files.iter().collect();
    sorted.sort_by(|a, b| a.0.encode_utf16().cmp(b.0.encode_utf16()));
    let mut hash = Sha256::new();
    for (name, data) in sorted {
        hash.update(format!("{name}\0{}\0", data.len()).as_bytes());
        hash.update(data);
    }
    format!("{:x}", hash.finalize())
}

/// `serverTimezone.effective()`: the zone of `codebot-server-timezone-v1.json`, else the system zone.
pub fn server_timezone(user_data: &Path) -> String {
    let chosen = std::fs::read_to_string(user_data.join("codebot-server-timezone-v1.json"))
        .ok()
        .and_then(|text| serde_json::from_str::<Value>(&text).ok())
        .filter(|value| value.get("version").and_then(Value::as_f64) == Some(1.0))
        .and_then(|value| value.get("timezone").and_then(Value::as_str).map(str::to_owned))
        .filter(|zone| codebot_catalog::agents::valid_timezone(zone));
    chosen.unwrap_or_else(system_timezone)
}

/// `Intl.DateTimeFormat().resolvedOptions().timeZone`.
pub fn system_timezone() -> String {
    jiff::tz::TimeZone::system()
        .iana_name()
        .and_then(codebot_workflows::zone::resolved_name)
        .unwrap_or_else(|| "UTC".to_owned())
}

/// The YAML text of a new name in the style of the old one (`frontmatter.set("name", name)` keeps the scalar's
/// quotes; a plain name that YAML would read as something else is quoted).
fn yaml_scalar(name: &str, style: char) -> String {
    let double = || serde_json::to_string(name).unwrap_or_default();
    match style {
        '"' => double(),
        '\'' => format!("'{}'", name.replace('\'', "''")),
        _ => {
            let first = name.chars().next().unwrap_or(' ');
            let plain = !name.is_empty()
                && !name.starts_with(char::is_whitespace)
                && !name.ends_with(char::is_whitespace)
                && !"-?:,[]{}#&*!|>'\"%@`".contains(first)
                && !name.contains(": ")
                && !name.contains(" #")
                && !name.ends_with(':')
                && !name.contains('\n')
                && serde_yaml_ng::from_str::<serde_yaml_ng::Value>(name).ok().is_some_and(|value| value.is_string());
            if plain { name.to_owned() } else { double() }
        }
    }
}

/// The comment after a scalar value of one line (the text after its `#`), which `yaml` keeps when the value changes.
fn line_comment(value: &str, style: char) -> Option<&str> {
    let rest = match style {
        '"' => {
            let mut escaped = false;
            let end = value.char_indices().skip(1).find(|(_, c)| {
                let closes = *c == '"' && !escaped;
                escaped = *c == '\\' && !escaped;
                closes
            })?;
            &value[end.0 + 1..]
        }
        '\'' => {
            let bytes = value.as_bytes();
            let mut at = 1;
            loop {
                match bytes.get(at) {
                    None => return None,
                    Some(b'\'') if bytes.get(at + 1) == Some(&b'\'') => at += 2,
                    Some(b'\'') => break &value[at + 1..],
                    Some(_) => at += 1,
                }
            }
        }
        _ => {
            if let Some(text) = value.strip_prefix('#') {
                return Some(text);
            }
            let at = value.find(" #").or_else(|| value.find("\t#"))?;
            return Some(&value[at + 2..]);
        }
    };
    rest.trim_start().strip_prefix('#')
}

/// The frontmatter text with its `name` set (a top-level `name:` line is changed, else one is added).
fn with_name(frontmatter: &str, name: &str) -> String {
    let mut lines: Vec<String> = frontmatter.split('\n').map(str::to_owned).collect();
    let found = lines.iter().position(|line| {
        line.strip_prefix("name").is_some_and(|rest| rest.trim_start_matches([' ', '\t']).starts_with(':'))
    });
    match found {
        Some(at) => {
            let value = lines[at].split_once(':').map(|(_, value)| value.trim()).unwrap_or_default();
            let style = value.chars().next().filter(|c| *c == '"' || *c == '\'').unwrap_or(' ');
            let comment = line_comment(value, style).map(|text| format!(" #{}", text.trim_end())).unwrap_or_default();
            lines[at] = format!("name: {}{comment}", yaml_scalar(name, style));
        }
        None => {
            if lines.last().is_some_and(String::is_empty) {
                lines.pop();
            }
            lines.push(format!("name: {}", yaml_scalar(name, ' ')));
        }
    }
    let mut text = lines.join("\n");
    if !text.ends_with('\n') {
        text.push('\n');
    }
    text
}

/// `String(frontmatter.get("name")).trim()`.
fn frontmatter_name(frontmatter: &str) -> String {
    let value = serde_yaml_ng::from_str::<serde_yaml_ng::Value>(frontmatter).ok();
    let name = value.as_ref().and_then(|value| value.get("name"));
    let shown = match name {
        None => "undefined".to_owned(),
        Some(serde_yaml_ng::Value::String(text)) => text.clone(),
        Some(serde_yaml_ng::Value::Null) => "null".to_owned(),
        Some(serde_yaml_ng::Value::Bool(flag)) => flag.to_string(),
        Some(serde_yaml_ng::Value::Number(number)) => number.to_string(),
        Some(_) => "[object Object]".to_owned(),
    };
    js_trim(&shown).to_owned()
}

struct Renamed {
    skill: ImportSkill,
    from: String,
    name: String,
}

/// `renameSkill(files, planned, library)`: the first free `name N` of a skill whose slug is taken by another skill.
fn rename_skill(
    files: &[(String, Vec<u8>)],
    planned: &HashMap<String, String>,
    library: &HashMap<String, String>,
) -> Outcome<Renamed> {
    let index = files.iter().position(|(name, _)| name == "SKILL.md");
    let bytes = index.map_or(&[][..], |at| files[at].1.as_slice());
    let content = std::str::from_utf8(bytes)
        .map_err(|_| ChannelError::plain("The encoded data was not valid for encoding utf-8"))?;
    let content = content.strip_prefix('\u{FEFF}').unwrap_or(content);
    let pattern = regex::Regex::new(r"^---\s*\r?\n([\s\S]*?)\r?\n---(?:\r?\n|$)").expect("frontmatter pattern");
    let found = pattern.captures(content);
    let frontmatter = found.as_ref().and_then(|captures| captures.get(1)).map_or("", |part| part.as_str());
    let rest = &content[found.as_ref().and_then(|captures| captures.get(0)).map_or(0, |whole| whole.end())..];
    let from = frontmatter_name(frontmatter);
    let base = js_slice_to(&from, SKILL_NAME_BASE).trim_end_matches(crate::js::is_js_space).to_owned();
    for number in 2..=planned.len() + library.len() + 2 {
        let name = format!("{base} {number}");
        let skill_file = format!("---\n{}---\n{rest}", with_name(frontmatter, &name)).into_bytes();
        let slug = archive::skill_slug(&[("SKILL.md".to_owned(), skill_file.clone())])?;
        if !planned.contains_key(&slug) && library.get(&slug).is_none_or(|known| *known == name) {
            let files = files
                .iter()
                .enumerate()
                .map(|(at, file)| if Some(at) == index { ("SKILL.md".to_owned(), skill_file.clone()) } else { file.clone() })
                .collect();
            return Ok(Renamed { skill: ImportSkill { files, slug }, from, name });
        }
    }
    Err(ChannelError::plain(text("error.skill.localNameTaken")))
}

/// `filesUnder(entries, folder)`.
fn files_under<'a>(inner: &'a [(String, Entry)], folder: &str) -> Vec<&'a (String, Entry)> {
    let prefix = format!("{folder}/");
    inner.iter().filter(|(name, _)| name.starts_with(&prefix)).collect()
}

/// `isChannelDraft(draft)` for the draft of an imported channel.
fn is_channel_draft(draft: &Value) -> bool {
    let text = |key: &str| draft.get(key).and_then(Value::as_str);
    let members: Vec<&str> = draft
        .get("members")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|member| member.get("agentId").and_then(Value::as_str))
        .collect();
    let unique = members.iter().enumerate().all(|(at, id)| !members[..at].contains(id));
    let lead = draft.get("leadAgentId");
    text("name").is_some_and(|name| js_len(name) <= limits::AGENT_NAME && !js_trim(name).is_empty())
        && text("title").is_some_and(|title| js_len(title) <= limits::AGENT_TITLE)
        && text("instructions").is_some_and(|instructions| js_len(instructions) <= limits::AGENT_DESCRIPTION)
        && members.len() <= limits::AGENTS
        && members.iter().all(|id| !id.is_empty() && js_len(id) <= crate::js::IDENTIFIER_LIMIT)
        && unique
        && (lead == Some(&Value::Null) || lead.and_then(Value::as_str).is_some_and(|id| members.contains(&id)))
}

fn text_of(value: &Value, key: &str) -> String {
    value.get(key).and_then(Value::as_str).unwrap_or_default().to_owned()
}

fn revision_of(value: &Value) -> u64 {
    value.get("version").and_then(Value::as_u64).unwrap_or_default()
}

pub(super) async fn blocking<T: Send + 'static>(work: impl FnOnce() -> Outcome<T> + Send + 'static) -> Outcome<T> {
    tokio::task::spawn_blocking(work).await.map_err(|error| ChannelError::plain(error.to_string()))?
}

/// `AgentImportService`: the owner of an export is `local` for this app, else the id of a member.
pub struct AgentImportService {
    services: AppServices,
    user_data: PathBuf,
    slots: Slots,
}

impl AgentImportService {
    pub fn new(services: AppServices, user_data: PathBuf) -> Self {
        Self { services, user_data, slots: Slots::default() }
    }

    /// `stage(path)`: the preview of an export; an earlier staged export of this app is let go.
    pub async fn stage(&self, path: &Path) -> Outcome<Value> {
        self.slots.release(LOCAL_IMPORT_OWNER);
        self.stage_file(path, LOCAL_IMPORT_OWNER, import_limits(), None).await
    }

    /// `stageUpload(read, owner)`: the preview of an export that another computer sends as a whole.
    pub async fn stage_whole(&self, zip: Vec<u8>, owner: &str) -> Outcome<Value> {
        let sent = self.slots.file(&self.user_data, owner).await?;
        let path = sent.path.clone();
        let target = path.clone();
        blocking(move || std::fs::write(&target, zip).map_err(|error| io_error(&error, "write", Some(&target), None)))
            .await?;
        self.stage_file(&path, owner, uploads::whole_limits(), Some(sent)).await
    }

    /// `openUpload(size, owner)`: the id of an export that comes in parts.
    pub async fn open_upload(&self, size: u64, owner: &str) -> Outcome<String> {
        self.slots.open(&self.user_data, size, owner).await
    }

    /// `writeUpload(uploadId, offset, read, owner)`: the bytes that are here after this part.
    pub async fn write_upload(&self, id: &str, offset: u64, part: Vec<u8>, owner: &str) -> Outcome<u64> {
        self.slots.write(id, offset, part, owner).await
    }

    /// `stageParts(uploadId, owner)`: the preview of an export that came in parts.
    pub async fn stage_parts(&self, id: &str, owner: &str) -> Outcome<Value> {
        let sent = self.slots.complete(id, owner)?;
        let path = sent.path.clone();
        self.stage_file(&path, owner, import_limits(), Some(sent)).await
    }

    /// `#stageFile(path, owner, temporary, limits)`.
    async fn stage_file(&self, path: &Path, owner: &str, limits: Limits, sent: Option<Sent>) -> Outcome<Value> {
        let (archive_path, archive_limits) = (path.to_owned(), limits.clone());
        let archive = blocking(move || archive::read_archive(&archive_path, &archive_limits)).await?;
        let names: Vec<&str> = archive.entries().iter().map(|entry| entry.name.as_str()).collect();
        let wrapper = wrapper_folder(&names);
        let inner: Vec<(String, Entry)> =
            archive.entries().iter().map(|entry| (entry.name[wrapper.len()..].to_owned(), entry.clone())).collect();
        let manifest_name = format!("{wrapper}{MANIFEST}");
        if !archive.has(&manifest_name) {
            return Err(ChannelError::plain(source_text("error.import.manifestMissing", &[("manifest", MANIFEST)])));
        }
        let (copy, wanted) = (archive.clone(), manifest_name.clone());
        let mut read = blocking(move || archive::read_entries(&copy, [wanted.as_str()], MANIFEST_MAX_BYTES)).await?;
        let manifest_bytes = read.remove(&manifest_name).unwrap_or_default();
        let agents_service = self.services.agents();
        let memory_limit = agents_service.memory_limit().await.map_err(service_error)? as usize;
        let (manifest, mut warnings) = manifest::decode(&manifest_bytes, memory_limit, crate::js::now_ms())?;
        if archive.skipped > 0 {
            warnings.push(source_text("error.import.foldersSkipped", &[("count", &archive.skipped.to_string())]));
        }
        let mut avatar_paths: Vec<String> = Vec::new();
        for agent in &manifest.agents {
            if let Some(avatar) = &agent.avatar {
                let path = format!("{wrapper}{avatar}");
                if !avatar_paths.contains(&path) {
                    avatar_paths.push(path);
                }
            }
        }
        let (copy, paths) = (archive.clone(), avatar_paths.clone());
        let mut avatar_bytes = blocking(move || {
            archive::read_entries(&copy, paths.iter().map(String::as_str), archive::AVATAR_SOURCE_BYTES)
        })
        .await?;
        let existing: Vec<String> = agents_service
            .list_agents()
            .await
            .map_err(service_error)?
            .iter()
            .map(|agent| text_of(agent, "name").to_lowercase())
            .collect();
        let mut avatars: HashMap<String, AvatarImage> = HashMap::new();
        for agent in &manifest.agents {
            for skill in &agent.skills {
                let wanted = format!("{skill}/SKILL.md");
                if !inner.iter().any(|(name, _)| *name == wanted) {
                    return Err(ChannelError::plain(source_text(
                        "error.import.skillFolderMissing",
                        &[("name", &agent.name), ("skill", skill)],
                    )));
                }
            }
            if let Some(avatar) = &agent.avatar {
                let key = format!("{wrapper}{avatar}");
                let bytes = avatar_bytes.get(&key).cloned();
                match archive::avatar_image(bytes) {
                    Some(image) => {
                        avatars.insert(agent.key.clone(), image);
                    }
                    None => warnings.push(source_text("error.import.avatarSkipped", &[("name", &agent.name)])),
                }
            }
        }
        avatar_bytes.clear();
        let token = uuid::Uuid::new_v4().to_string();
        let agents: Vec<Value> = manifest
            .agents
            .iter()
            .map(|agent| {
                let files = agent.files.as_deref().map(|folder| files_under(&inner, folder)).unwrap_or_default();
                let avatar_url = avatars.get(&agent.key).map_or(Value::Null, |image| {
                    let encoded = base64::engine::general_purpose::STANDARD.encode(&image.bytes);
                    json!(format!("data:{};base64,{encoded}", image.mime_type))
                });
                json!({
                    "key": agent.key,
                    "name": agent.name,
                    "title": agent.title,
                    "description": agent.description,
                    "avatarUrl": avatar_url,
                    "skillCount": agent.skills.len(),
                    "routineCount": agent.routines.len(),
                    "memoryCount": agent.memories.len(),
                    "fileCount": files.len(),
                    "fileBytes": files.iter().map(|(_, entry)| entry.size).sum::<u64>(),
                    "nameExists": existing.contains(&agent.name.to_lowercase()),
                })
            })
            .collect();
        let channels: Vec<Value> = manifest
            .channels
            .iter()
            .map(|channel| {
                json!({
                    "key": channel.key,
                    "name": channel.name,
                    "title": channel.title,
                    "memberKeys": channel.members,
                    "leadKey": channel.lead,
                    "memoryCount": channel.memories.len(),
                    "routineCount": channel.routines.len(),
                })
            })
            .collect();
        let preview = json!({
            "token": token,
            "sourceApp": manifest.source_app,
            "exportedAt": manifest.exported_at,
            "agents": agents,
            "channels": channels,
            "warnings": bounded(&warnings),
        });
        let until = sent.as_ref().map(|_| Instant::now() + CHOICE_WITHIN);
        let staged = Staged {
            path: archive.path.clone(),
            fingerprint: archive.fingerprint.clone(),
            limits,
            agents: manifest.agents,
            channels: manifest.channels,
            wrapper,
            avatars,
            _sent: sent,
        };
        self.slots.keep(Slot { token, owner: owner.to_owned(), staged, until });
        Ok(preview)
    }

    /// `discard(token)`.
    pub fn discard(&self, token: &str) {
        self.discard_of(token, LOCAL_IMPORT_OWNER);
    }

    /// `discard(token, owner)`.
    pub fn discard_of(&self, token: &str, owner: &str) {
        self.slots.discard(token, owner);
    }

    /// `apply(input)`: the chosen agents and channels of a staged export.
    pub async fn apply(&self, token: &str, keys: &[String], channel_keys: &[String]) -> Outcome<Value> {
        let staged = self.slots.take(token, LOCAL_IMPORT_OWNER)?;
        let actor = self.services.host().channel_actor().await.map_err(service_error)?;
        self.import_staged(staged, keys, channel_keys, actor, None, true, None).await
    }

    /// `apply(input, caller)`: the same for a person of another computer.
    pub async fn apply_of(&self, token: &str, keys: &[String], channel_keys: &[String], caller: Caller) -> Outcome<Value> {
        let staged = self.slots.take(token, &caller.id)?;
        let actor = json!({ "id": caller.id, "name": caller.name });
        self.import_staged(staged, keys, channel_keys, actor, caller.timezone, caller.revise_skills, caller.member_id).await
    }

    async fn import_staged(
        &self,
        staged: Staged,
        keys: &[String],
        channel_keys: &[String],
        actor: Value,
        timezone: Option<String>,
        revise_skills: bool,
        member_id: Option<String>,
    ) -> Outcome<Value> {
        let timezone = timezone.filter(|zone| codebot_catalog::agents::valid_timezone(zone));
        let mut context = Context {
            actor,
            timezone: timezone.unwrap_or_else(|| server_timezone(&self.user_data)),
            revise_skills,
            member_id,
            skills: HashMap::new(),
            renamed: HashMap::new(),
        };
        self.import_selected(&staged, keys, channel_keys, &mut context).await
    }

    async fn import_selected(
        &self,
        staged: &Staged,
        keys: &[String],
        channel_keys: &[String],
        context: &mut Context,
    ) -> Outcome<Value> {
        let selected: Vec<&Agent> = staged.agents.iter().filter(|agent| keys.contains(&agent.key)).collect();
        if selected.len() != keys.len() {
            return Err(ChannelError::plain(text("error.import.agentNotInExport")));
        }
        let selected_channels: Vec<&Channel> =
            staged.channels.iter().filter(|channel| channel_keys.contains(&channel.key)).collect();
        if selected_channels.len() != channel_keys.len() {
            return Err(ChannelError::plain(text("error.import.channelNotInExport")));
        }
        let count = self.services.agents().list_agents().await.map_err(service_error)?.len();
        if count + selected.len() > limits::AGENTS {
            return Err(ChannelError::plain(source_text(
                "error.import.serverAgentLimit",
                &[("limit", &limits::AGENTS.to_string())],
            )));
        }
        let (path, archive_limits) = (staged.path.clone(), staged.limits.clone());
        let archive = blocking(move || archive::read_archive(&path, &archive_limits)).await?;
        if archive.fingerprint != staged.fingerprint {
            return Err(ChannelError::plain(text("error.import.exportChanged")));
        }
        let (mut imported, mut skipped, mut warnings) = (Vec::new(), Vec::new(), Vec::new());
        let mut agent_ids: HashMap<String, String> = HashMap::new();
        for agent in selected {
            match self.import_agent(&archive, staged, agent, context, &mut warnings).await {
                Ok(summary) => {
                    agent_ids.insert(agent.key.clone(), text_of(&summary, "id"));
                    imported.push(summary);
                }
                Err(error) => skipped.push(json!({ "key": agent.key, "name": agent.name, "reason": message(&error) })),
            }
        }
        let (mut channels, mut skipped_channels) = (Vec::new(), Vec::new());
        for channel in selected_channels {
            match self.import_channel(channel, &agent_ids, context, &mut warnings).await {
                Ok(created) => channels.push(created),
                Err(error) => {
                    skipped_channels.push(json!({ "key": channel.key, "name": channel.name, "reason": message(&error) }));
                }
            }
        }
        Ok(json!({
            "agents": imported,
            "skipped": skipped,
            "channels": channels,
            "skippedChannels": skipped_channels,
            "warnings": bounded(&warnings),
        }))
    }

    async fn import_channel(
        &self,
        source: &Channel,
        agent_ids: &HashMap<String, String>,
        context: &Context,
        warnings: &mut Vec<String>,
    ) -> Outcome<Value> {
        let members: Vec<Value> =
            source.members.iter().filter_map(|key| agent_ids.get(key)).map(|id| json!({ "agentId": id })).collect();
        if members.is_empty() {
            return Err(ChannelError::plain(text("error.import.noMembersImported")));
        }
        let lead = source.lead.as_ref().and_then(|lead| agent_ids.get(lead)).cloned();
        if source.lead.is_some() && lead.is_none() {
            warnings.push(source_text("error.import.leadNotImported", &[("name", &source.name)]));
        }
        let draft = json!({
            "name": source.name,
            "title": source.title,
            "instructions": source.instructions,
            "members": members,
            "leadAgentId": lead,
        });
        if !is_channel_draft(&draft) {
            return Err(ChannelError::plain("The channel is invalid."));
        }
        let agents = self.services.agents();
        let command = json!({
            "type": "save",
            "operationId": uuid::Uuid::new_v4().to_string(),
            "channelId": uuid::Uuid::new_v4().to_string(),
            "draft": draft,
        });
        let channel = agents.channel_command(command, context.actor.clone()).await.map_err(service_error)?;
        let channel_id = text_of(&channel, "id");
        let filled: Outcome<()> = async {
            for memory in &source.memories {
                agents
                    .create_channel_memory(json!({ "channelId": channel_id, "text": memory }))
                    .await
                    .map_err(service_error)?;
            }
            for routine in &source.routines {
                let input = json!({
                    "channelId": channel_id,
                    "name": routine.name,
                    "instruction": routine.instruction,
                    "active": routine.active,
                    "timezone": routine_timezone(routine, &context.timezone),
                    "schedule": routine.schedule,
                });
                if let Err(error) = agents.create_channel_routine(input).await {
                    let reason = message(&service_error(error));
                    warnings.push(source_text(
                        "error.import.routineSkipped",
                        &[("name", &source.name), ("routine", &routine.name), ("reason", &reason)],
                    ));
                }
            }
            Ok(())
        }
        .await;
        if let Err(error) = filled {
            let _ = agents.delete_channel(&channel_id).await;
            return Err(error);
        }
        Ok(json!({ "id": channel_id, "name": channel.get("name").cloned().unwrap_or(Value::Null) }))
    }

    async fn import_agent(
        &self,
        archive: &Archive,
        staged: &Staged,
        source: &Agent,
        context: &mut Context,
        warnings: &mut Vec<String>,
    ) -> Outcome<Value> {
        let prefix = format!("{}agents/{}/", staged.wrapper, source.key);
        let agent_entries: Vec<&Entry> =
            archive.entries().iter().filter(|entry| entry.name.starts_with(&prefix)).collect();
        let under = |path: &str| -> Vec<(String, Entry)> {
            let folder = format!("{}{path}/", staged.wrapper);
            agent_entries
                .iter()
                .filter(|entry| entry.name.starts_with(&folder))
                .map(|entry| (entry.name[folder.len()..].to_owned(), (*entry).clone()))
                .collect()
        };
        let skills_service = self.services.skills();
        let mut skills: Vec<ImportSkill> = Vec::new();
        let mut planned = context.skills.clone();
        let mut renames = context.renamed.clone();
        for path in &source.skills {
            let (copy, files) = (archive.clone(), under(path));
            let (files, slug) = blocking(move || archive::read_skill(&copy, &files)).await?;
            let digest = skill_digest(&files);
            let key = format!("{slug}\0{digest}");
            if let Some(before) = renames.get(&key) {
                skills.push(before.clone());
                continue;
            }
            if planned.get(&slug).is_none_or(|earlier| *earlier == digest) {
                planned.insert(slug.clone(), digest);
                skills.push(ImportSkill { files, slug });
                continue;
            }
            let library = skills_service.library_list().await.map_err(service_error)?;
            let names: HashMap<String, String> =
                library.iter().map(|skill| (text_of(skill, "slug"), text_of(skill, "name"))).collect();
            let renamed = rename_skill(&files, &planned, &names)?;
            warnings.push(source_text(
                "error.import.skillRenamed",
                &[("name", &source.name), ("skill", &renamed.from), ("renamed", &renamed.name)],
            ));
            planned.insert(renamed.skill.slug.clone(), digest);
            renames.insert(key, renamed.skill.clone());
            skills.push(renamed.skill);
        }
        let files = source.files.as_deref().map(under).unwrap_or_default();
        let mut profile = serde_json::Map::new();
        profile.insert("name".to_owned(), json!(source.name));
        if !source.title.is_empty() {
            profile.insert("title".to_owned(), json!(source.title));
        }
        profile.insert("description".to_owned(), json!(source.description));
        profile.insert("avatarSeed".to_owned(), json!(format!("{}-{}", source.key, uuid::Uuid::new_v4())));
        profile.insert("avatarHue".to_owned(), Value::Null);
        if let Some(member_id) = &context.member_id {
            profile.insert("memberId".to_owned(), json!(member_id));
        }
        let agents = self.services.agents();
        let created = agents.create_agent_profile(Value::Object(profile)).await.map_err(service_error)?;
        let mut published: Vec<(String, u64)> = Vec::new();
        let filled = self
            .fill_agent(archive, staged, source, created, &skills, files, context, warnings, &mut published)
            .await;
        match filled {
            Ok(agent) => {
                context.skills.extend(planned);
                context.renamed.extend(renames);
                Ok(agent)
            }
            Err((agent_id, error)) => {
                let _ = agents.delete_agent(&agent_id).await;
                for (id, revision) in published.iter().rev() {
                    let _ = skills_service.library_withdraw(id, *revision).await;
                }
                Err(error)
            }
        }
    }

    /// The steps of an imported agent after its profile; a failure gives the agent's id for the undo.
    #[allow(clippy::too_many_arguments)]
    async fn fill_agent(
        &self,
        archive: &Archive,
        staged: &Staged,
        source: &Agent,
        created: Value,
        skills: &[ImportSkill],
        files: Vec<(String, Entry)>,
        context: &Context,
        warnings: &mut Vec<String>,
        published: &mut Vec<(String, u64)>,
    ) -> Result<Value, (String, ChannelError)> {
        let agent_id = text_of(&created, "id");
        let failed = |error: ChannelError| (agent_id.clone(), error);
        let workspace = PathBuf::from(text_of(&created, "workspacePath"));
        let agents = self.services.agents();
        let skills_service = self.services.skills();
        if !files.is_empty() {
            let needed: u64 = files.iter().map(|(_, entry)| entry.size.div_ceil(4096) * 4096).sum();
            let free = free_bytes(&workspace);
            if let Some(free) = free.filter(|free| needed > *free) {
                return Err(failed(ChannelError::plain(source_text(
                    "error.import.diskSpace",
                    &[("name", &source.name), ("size", &gigabytes(needed, f64::ceil)), ("free", &gigabytes(free, f64::floor))],
                ))));
            }
            let (copy, root, name) = (archive.clone(), workspace.join(IMPORTED_FILES), source.name.clone());
            let written = blocking(move || {
                let mut found = Vec::new();
                archive::write_imported_files(&root, &copy, &files, &name, &mut found, false).map(|()| found)
            })
            .await
            .map_err(failed)?;
            warnings.extend(written);
        }
        for skill in skills {
            let library = skills_service.library_list().await.map_err(|error| failed(service_error(error)))?;
            let current = library.iter().find(|candidate| text_of(candidate, "slug") == skill.slug);
            if let Some(current) = current.filter(|_| !context.revise_skills) {
                warnings.push(source_text("error.import.skillKept", &[("name", &source.name), ("skill", &skill.slug)]));
                skills_service
                    .install_local(&agent_id, &text_of(current, "id"), revision_of(current))
                    .await
                    .map_err(|error| failed(service_error(error)))?;
                continue;
            }
            let folder = format!("{SKILL_STAGING}/{}", skill.slug);
            let mut target = workspace.clone();
            for part in folder.split('/') {
                target.push(part);
            }
            let staged_skill: Outcome<()> = async {
                let (root, tree) = (target.clone(), skill.files.clone());
                blocking(move || archive::write_tree(&root, &tree)).await?;
                let revision = match current {
                    Some(current) => {
                        skills_service.library_revise(&agent_id, &text_of(current, "id"), revision_of(current), &folder).await
                    }
                    None => skills_service.library_create(&agent_id, &folder).await,
                }
                .map_err(service_error)?;
                let (id, version) = (text_of(&revision, "id"), revision_of(&revision));
                published.push((id.clone(), version));
                skills_service.install_local(&agent_id, &id, version).await.map(drop).map_err(service_error)
            }
            .await;
            let cleanup = target.clone();
            let _ = tokio::task::spawn_blocking(move || std::fs::remove_dir_all(cleanup)).await;
            staged_skill.map_err(failed)?;
        }
        let mut options = json!({ "recordConversationEvent": false });
        if let Some(member_id) = &context.member_id {
            options["requesterIds"] = json!([member_id]);
        }
        for routine in &source.routines {
            let input = json!({
                "agentId": agent_id,
                "name": routine.name,
                "instruction": routine.instruction,
                "active": routine.active,
                "timezone": routine_timezone(routine, &context.timezone),
                "schedule": routine.schedule,
            });
            if let Err(error) = agents.create_routine(input, options.clone()).await {
                let reason = message(&service_error(error));
                warnings.push(source_text(
                    "error.import.routineSkipped",
                    &[("name", &source.name), ("routine", &routine.name), ("reason", &reason)],
                ));
            }
        }
        let memory_limit = agents.memory_limit().await.map_err(|error| failed(service_error(error)))? as usize;
        if source.memories.len() > memory_limit {
            warnings.push(source_text(
                "error.import.memoryLimit",
                &[("name", &source.name), ("limit", &memory_limit.to_string())],
            ));
        }
        for memory in source.memories.iter().take(memory_limit) {
            agents
                .create_memory(json!({ "agentId": agent_id, "text": memory }))
                .await
                .map_err(|error| failed(service_error(error)))?;
        }
        agents.initialize_memory_selection(&agent_id).await.map_err(|error| failed(service_error(error)))?;
        let mut agent = created.clone();
        if let Some(avatar) = staged.avatars.get(&source.key) {
            agent = agents.set_avatar(&agent_id, Some(avatar.clone())).await.map_err(|error| failed(service_error(error)))?;
        }
        Ok(agent)
    }
}

/// `routine.timezone && validTimezone(routine.timezone) ? routine.timezone : context.timezone`.
fn routine_timezone(routine: &manifest::Routine, fallback: &str) -> String {
    routine
        .timezone
        .as_deref()
        .filter(|zone| !zone.is_empty() && codebot_catalog::agents::valid_timezone(zone))
        .unwrap_or(fallback)
        .to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn helpers_follow_the_typescript() {
        assert_eq!(wrapper_folder(&["export/codebot-import.json", "export/agents/a/x"]), "export/");
        assert_eq!(wrapper_folder(&["codebot-import.json", "agents/a/x"]), "");
        assert_eq!(wrapper_folder(&["a/x", "b/y"]), "");
        assert_eq!(gigabytes(1_610_612_736, f64::ceil), "1.5");
        assert_eq!(gigabytes(1, f64::floor), "0.0");
        assert_eq!(with_name("name: Web Tool\ndescription: x", "Web Tool 2"), "name: Web Tool 2\ndescription: x\n");
        assert_eq!(with_name("name: \"A\"", "A 2"), "name: \"A 2\"\n");
        assert_eq!(with_name("description: x", "B 2"), "description: x\nname: B 2\n");
        assert_eq!(
            with_name("name:   'Web'   # trailing\n# c\ndescription: x", "Web 2"),
            "name: 'Web 2' # trailing\n# c\ndescription: x\n"
        );
        assert_eq!(with_name("name: Web # c", "Web 2"), "name: Web 2 # c\n");
        assert_eq!(with_name("name: \"A\\\" #\" #x", "A 2"), "name: \"A 2\" #x\n");
        assert_eq!(with_name("name: 'it''s' # y", "B 2"), "name: 'B 2' # y\n");
        assert_eq!(frontmatter_name("name:  Hi  \n"), "Hi");
        assert_eq!(frontmatter_name("x: 1"), "undefined");
        let digest = skill_digest(&[("b".to_owned(), b"2".to_vec()), ("a".to_owned(), b"1".to_vec())]);
        assert_eq!(digest, skill_digest(&[("a".to_owned(), b"1".to_vec()), ("b".to_owned(), b"2".to_vec())]));
    }
}
