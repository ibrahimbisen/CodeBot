//! `codebot-import.json` of an agent export (`src/main/agent-import-manifest.ts`): its agents and channels, with the
//! warnings for the parts that are left out.
use serde_json::{Map, Value, json};

use crate::agent_text::source_text;
use crate::error::{ChannelError, Outcome};
use crate::js::{is_bounded_string, iso_string, js_len, js_slice_to, js_trim};

pub const MANIFEST: &str = "codebot-import.json";
const FORMAT: &str = "codebot-agent-import";
const VERSION: f64 = 1.0;

/// `INPUT_LIMITS` and `AGENT_IMPORT_LIMITS` that the manifest uses.
pub mod limits {
    pub const AGENTS: usize = 100;
    pub const AGENT_NAME: usize = 80;
    pub const AGENT_TITLE: usize = 120;
    pub const AGENT_DESCRIPTION: usize = 2_000;
    pub const AGENT_SKILLS: usize = 32;
    pub const AGENT_ROUTINES: usize = 64;
    pub const ROUTINE_NAME: usize = 80;
    pub const ROUTINE_INSTRUCTION: usize = 100_000;
    pub const AGENT_MEMORY_TEXT: usize = 500;
    pub const CHANNEL_MEMORIES: usize = 32;
    pub const KEY: usize = 64;
    pub const SOURCE_APP: usize = 64;
    pub const CHANNELS: usize = 100;
    pub const WARNINGS: usize = 200;
}

/// `ImportRoutine`.
#[derive(Clone, Debug, PartialEq)]
pub struct Routine {
    pub name: String,
    pub instruction: String,
    pub active: bool,
    pub timezone: Option<String>,
    pub schedule: Value,
}

/// `ImportAgent`.
#[derive(Clone, Debug, PartialEq)]
pub struct Agent {
    pub key: String,
    pub name: String,
    pub title: String,
    pub description: String,
    pub avatar: Option<String>,
    pub skills: Vec<String>,
    pub files: Option<String>,
    pub routines: Vec<Routine>,
    pub memories: Vec<String>,
}

/// `ImportChannel`.
#[derive(Clone, Debug, PartialEq)]
pub struct Channel {
    pub key: String,
    pub name: String,
    pub title: String,
    pub instructions: String,
    pub members: Vec<String>,
    pub lead: Option<String>,
    pub routines: Vec<Routine>,
    pub memories: Vec<String>,
}

/// `ImportManifest`.
#[derive(Clone, Debug, PartialEq)]
pub struct Manifest {
    pub source_app: String,
    pub exported_at: Option<String>,
    pub agents: Vec<Agent>,
    pub channels: Vec<Channel>,
}

fn fail<T>(message: impl Into<String>) -> Outcome<T> {
    Err(ChannelError::plain(message))
}

fn record(value: &Value) -> Option<&Map<String, Value>> {
    value.as_object()
}

fn string(value: Option<&Value>) -> Option<&str> {
    value.and_then(Value::as_str)
}

/// `isAgentImportKey(value)`.
pub fn is_import_key(value: Option<&Value>) -> bool {
    let Some(text) = string(value) else { return false };
    let bytes = text.as_bytes();
    let allowed = |b: &u8| b.is_ascii_lowercase() || b.is_ascii_digit();
    js_len(text) <= limits::KEY
        && !bytes.is_empty()
        && allowed(&bytes[0])
        && allowed(&bytes[bytes.len() - 1])
        && bytes.iter().all(|b| allowed(b) || *b == b'-')
}

/// `value === undefined || value === null ? "" : value` with `isBoundedString`.
fn optional_text(value: Option<&Value>, maximum: usize) -> Option<String> {
    match value {
        None | Some(Value::Null) => Some(String::new()),
        other => is_bounded_string(other, maximum).then(|| string(other).unwrap_or_default().to_owned()),
    }
}

/// A list that may be missing (`value === undefined ? [] : value`), else `None` when it is not a list.
fn optional_list(value: Option<&Value>) -> Option<Vec<Value>> {
    match value {
        None => Some(Vec::new()),
        Some(Value::Array(items)) => Some(items.clone()),
        Some(_) => None,
    }
}

/// `decodeImportManifest(bytes, agentMemoryLimit, now)`.
pub fn decode(bytes: &[u8], memory_limit: usize, now_ms: i64) -> Outcome<(Manifest, Vec<String>)> {
    let not_json = || source_text("error.import.manifestNotJson", &[("manifest", MANIFEST)]);
    let Ok(text) = std::str::from_utf8(bytes) else { return fail(not_json()) };
    let text = text.strip_prefix('\u{FEFF}').unwrap_or(text);
    let Ok(value) = serde_json::from_str::<Value>(text) else { return fail(not_json()) };
    let manifest = match record(&value) {
        Some(manifest) if manifest.get("format").and_then(Value::as_str) == Some(FORMAT) => manifest,
        _ => return fail(source_text("error.import.notAgentExport", &[("manifest", MANIFEST)])),
    };
    if manifest.get("version").and_then(Value::as_f64) != Some(VERSION) {
        return fail(source_text("error.import.newerExportSkill", &[]));
    }
    let empty = Map::new();
    let source = manifest.get("source").and_then(Value::as_object).unwrap_or(&empty);
    let source_app = match string(source.get("app")) {
        Some(app) if !app.is_empty() && js_len(app) <= limits::SOURCE_APP => app.to_owned(),
        _ => "unknown".to_owned(),
    };
    let exported_at = string(source.get("exportedAt"))
        .filter(|at| js_len(at) <= 64 && crate::js::date_parse(at).is_some())
        .map(str::to_owned);
    let agent_values = match manifest.get("agents") {
        Some(Value::Array(items)) if !items.is_empty() => items,
        _ => return fail(source_text("error.import.noAgents", &[])),
    };
    if agent_values.len() > limits::AGENTS {
        return fail(source_text("error.import.tooManyAgents", &[("limit", &limits::AGENTS.to_string())]));
    }
    let mut warnings = Vec::new();
    let mut agents: Vec<Agent> = Vec::new();
    for (index, item) in agent_values.iter().enumerate() {
        let agent = decode_agent(item, index, &mut warnings, now_ms, memory_limit)?;
        if agents.iter().any(|known| known.key == agent.key) {
            return fail(format!("Two agents use the key \"{}\".", agent.key));
        }
        agents.push(agent);
    }
    let channel_values = match manifest.get("channels") {
        None => Vec::new(),
        Some(Value::Array(items)) => items.clone(),
        Some(_) => return fail("The channel list is invalid."),
    };
    if channel_values.len() > limits::CHANNELS {
        return fail(source_text("error.import.tooManyChannels", &[("limit", &limits::CHANNELS.to_string())]));
    }
    let keys: Vec<&str> = agents.iter().map(|agent| agent.key.as_str()).collect();
    let mut channel_keys: Vec<String> = Vec::new();
    let mut channels = Vec::new();
    for (index, item) in channel_values.iter().enumerate() {
        let channel = decode_channel(item, index, &keys, &mut warnings, now_ms)?;
        if channel_keys.contains(&channel.key) {
            return fail(format!("Two channels use the key \"{}\".", channel.key));
        }
        channel_keys.push(channel.key.clone());
        if channel.members.is_empty() {
            warnings.push(source_text("error.import.channelSkipped", &[("name", &channel.name)]));
            continue;
        }
        channels.push(channel);
    }
    warnings.truncate(limits::WARNINGS);
    Ok((Manifest { source_app, exported_at, agents, channels }, warnings))
}

fn decode_channel(
    value: &Value,
    index: usize,
    agent_keys: &[&str],
    warnings: &mut Vec<String>,
    now_ms: i64,
) -> Outcome<Channel> {
    let Some(channel) = record(value) else { return fail(format!("Channel {} is invalid.", index + 1)) };
    if !is_import_key(channel.get("key")) {
        return fail(format!("Channel {} has an invalid key.", index + 1));
    }
    let key = string(channel.get("key")).unwrap_or_default().to_owned();
    let invalid = |field: &str| fail::<Channel>(format!("Channel \"{key}\" has an invalid {field}."));
    let name = string(channel.get("name")).map(js_trim).unwrap_or_default().to_owned();
    if name.is_empty() || js_len(&name) > limits::AGENT_NAME {
        return invalid("name");
    }
    let Some(title) = optional_text(channel.get("title"), limits::AGENT_TITLE) else { return invalid("title") };
    let Some(instructions) = optional_text(channel.get("instructions"), limits::AGENT_DESCRIPTION) else {
        return invalid("instructions");
    };
    let member_values = match channel.get("members") {
        Some(Value::Array(items)) if items.len() <= limits::AGENTS => items,
        _ => return invalid("member list"),
    };
    let mut members: Vec<String> = Vec::new();
    for member in member_values.iter().filter_map(Value::as_str) {
        if !members.iter().any(|known| known == member) {
            members.push(member.to_owned());
        }
    }
    let known: Vec<String> = members.iter().filter(|member| agent_keys.contains(&member.as_str())).cloned().collect();
    if known.len() < members.len() || members.len() < member_values.len() {
        warnings.push(source_text("error.import.membersLeftOut", &[("name", &name)]));
    }
    let lead = match channel.get("lead") {
        None | Some(Value::Null) => None,
        Some(Value::String(lead)) if known.contains(lead) => Some(lead.clone()),
        Some(_) => {
            warnings.push(source_text("error.import.leadNotMember", &[("name", &name)]));
            None
        }
    };
    let Some(routines) = optional_list(channel.get("routines")) else { return invalid("routine list") };
    let Some(memories) = optional_list(channel.get("memories")) else { return invalid("memory list") };
    Ok(Channel {
        routines: decode_routines(&routines, &name, warnings, now_ms),
        memories: decode_memories(&memories, &name, warnings, limits::CHANNEL_MEMORIES),
        key,
        name,
        title,
        instructions,
        members: known,
        lead,
    })
}

fn decode_agent(value: &Value, index: usize, warnings: &mut Vec<String>, now_ms: i64, memory_limit: usize) -> Outcome<Agent> {
    let Some(agent) = record(value) else { return fail(format!("Agent {} is invalid.", index + 1)) };
    if !is_import_key(agent.get("key")) {
        return fail(format!("Agent {} has an invalid key.", index + 1));
    }
    let key = string(agent.get("key")).unwrap_or_default().to_owned();
    let invalid = |field: &str| ChannelError::plain(format!("Agent \"{key}\" has an invalid {field}."));
    let name = string(agent.get("name")).map(js_trim).unwrap_or_default().to_owned();
    if name.is_empty() || js_len(&name) > limits::AGENT_NAME {
        return Err(invalid("name"));
    }
    let title = optional_text(agent.get("title"), limits::AGENT_TITLE).ok_or_else(|| invalid("title"))?;
    if !is_bounded_string(agent.get("description"), limits::AGENT_DESCRIPTION) {
        return Err(invalid("description"));
    }
    let description = string(agent.get("description")).unwrap_or_default().to_owned();
    let prefix = format!("agents/{key}/");
    let path = |candidate: Option<&Value>, field: &str| -> Outcome<Option<String>> {
        match candidate {
            None | Some(Value::Null) => Ok(None),
            Some(Value::String(text)) => {
                let normalized = text.trim_end_matches('/');
                if !normalized.starts_with(&prefix) || codebot_catalog::skills::is_unsafe_archive_path(normalized) {
                    return Err(invalid(field));
                }
                Ok(Some(normalized.to_owned()))
            }
            Some(_) => Err(invalid(field)),
        }
    };
    let skills = match optional_list(agent.get("skills")) {
        Some(skills) if skills.len() <= limits::AGENT_SKILLS => skills,
        _ => return Err(invalid("skill list")),
    };
    let routines = optional_list(agent.get("routines")).ok_or_else(|| invalid("routine list"))?;
    let memories = optional_list(agent.get("memories")).ok_or_else(|| invalid("memory list"))?;
    let avatar = path(agent.get("avatar"), "avatar path")?;
    let mut skill_paths = Vec::new();
    for skill in &skills {
        skill_paths.push(path(Some(skill), "skill path")?.ok_or_else(|| invalid("skill path"))?);
    }
    let files = path(agent.get("files"), "files path")?;
    Ok(Agent {
        routines: decode_routines(&routines, &name, warnings, now_ms),
        memories: decode_memories(&memories, &name, warnings, memory_limit),
        key,
        name,
        title,
        description,
        avatar,
        skills: skill_paths,
        files,
    })
}

/// `decodeRoutines(values, agent, warnings, now)`.
fn decode_routines(values: &[Value], agent: &str, warnings: &mut Vec<String>, now_ms: i64) -> Vec<Routine> {
    let mut routines = Vec::new();
    for (index, value) in values.iter().enumerate() {
        let label = value.get("name").and_then(Value::as_str).filter(|_| value.is_object()).map_or_else(
            || format!("routine {}", index + 1),
            str::to_owned,
        );
        if routines.len() >= limits::AGENT_ROUTINES {
            warnings.push(source_text(
                "error.import.routineLimit",
                &[("name", agent), ("limit", &limits::AGENT_ROUTINES.to_string())],
            ));
            break;
        }
        let Some(routine) = record(value) else {
            warnings.push(format!("{agent}: {label} is skipped because it is invalid."));
            continue;
        };
        let schedule = match routine.get("schedule") {
            Some(Value::Object(schedule))
                if schedule.get("kind").and_then(Value::as_str) == Some("interval") && !schedule.contains_key("anchorAt") =>
            {
                let mut schedule = schedule.clone();
                schedule.insert("anchorAt".to_owned(), json!(iso_string(now_ms)));
                Value::Object(schedule)
            }
            other => other.cloned().unwrap_or(Value::Null),
        };
        let name = string(routine.get("name")).map(js_trim).unwrap_or_default().to_owned();
        let instruction = string(routine.get("instruction"));
        let valid = !name.is_empty()
            && js_len(&name) <= limits::ROUTINE_NAME
            && instruction.is_some_and(|text| !js_trim(text).is_empty() && js_len(text) <= limits::ROUTINE_INSTRUCTION)
            && codebot_workflows::schedule::Schedule::from_value(&schedule).is_some();
        if !valid {
            warnings.push(source_text(
                "error.import.routineInvalid",
                &[("name", agent), ("routine", js_slice_to(&label, 80))],
            ));
            continue;
        }
        routines.push(Routine {
            name,
            instruction: instruction.unwrap_or_default().to_owned(),
            active: routine.get("active").and_then(Value::as_bool).unwrap_or(true),
            timezone: string(routine.get("timezone")).map(str::to_owned),
            schedule,
        });
    }
    routines
}

/// `decodeMemories(values, owner, warnings, limit)`.
fn decode_memories(values: &[Value], owner: &str, warnings: &mut Vec<String>, limit: usize) -> Vec<String> {
    let memories: Vec<&str> =
        values.iter().filter_map(Value::as_str).map(js_trim).filter(|text| !text.is_empty()).collect();
    let kept: Vec<String> =
        memories.into_iter().filter(|text| js_len(text) <= limits::AGENT_MEMORY_TEXT).map(str::to_owned).collect();
    if kept.len() < values.len() {
        warnings.push(source_text(
            "error.import.memoriesSkipped",
            &[
                ("name", owner),
                ("count", &(values.len() - kept.len()).to_string()),
                ("limit", &limits::AGENT_MEMORY_TEXT.to_string()),
            ],
        ));
    }
    if kept.len() > limit {
        warnings.push(source_text("error.import.memoryLimit", &[("name", owner), ("limit", &limit.to_string())]));
    }
    kept.into_iter().take(limit).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_manifest_is_decoded_with_its_warnings() {
        let manifest = json!({
            "format": FORMAT, "version": 1, "source": { "app": "grok-bot", "exportedAt": "2026-01-02T03:04:05Z" },
            "agents": [{ "key": "a", "name": " Ann ", "description": "d", "skills": ["agents/a/skills/x/"],
                "routines": [{ "name": "r", "instruction": "do", "schedule": { "kind": "interval", "amount": 1,
                "unit": "hours" } }, 5], "memories": [" m ", "", 3] }],
            "channels": [{ "key": "c", "name": "C", "members": ["a", "z"], "lead": "z" }, { "key": "d", "name": "D",
                "members": [] }]
        });
        let (decoded, warnings) = decode(manifest.to_string().as_bytes(), 50, 0).unwrap();
        assert_eq!(decoded.source_app, "grok-bot");
        assert_eq!(decoded.agents[0].name, "Ann");
        assert_eq!(decoded.agents[0].skills, ["agents/a/skills/x"]);
        assert_eq!(decoded.agents[0].routines[0].schedule["anchorAt"], "1970-01-01T00:00:00.000Z");
        assert_eq!(decoded.agents[0].memories, ["m"]);
        assert_eq!(decoded.channels.len(), 1);
        assert_eq!(decoded.channels[0].members, ["a"]);
        assert_eq!(warnings.len(), 5);
        assert_eq!(warnings[0], "Ann: routine 2 is skipped because it is invalid.");
        assert!(decode(b"{}", 50, 0).is_err());
        assert!(decode(b"\xff", 50, 0).unwrap_err().message.contains(MANIFEST));
    }
}
