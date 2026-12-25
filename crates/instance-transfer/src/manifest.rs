//! The manifest of a transfer file (`src/main/instance-transfer-manifest.ts`): the Effect schemas of its agents,
//! settings and channels, checked as `Schema.decodeUnknownResult` does (unknown keys are dropped, string limits count
//! UTF-16 units), and `decodeTransferManifest` with its warnings.
use std::collections::HashSet;

use codebot_agent_host::contracts::{
    is_agent_provider, is_agent_task_limit, is_avatar_hue, is_busy_message_mode, is_reasoning_effort,
};
use codebot_app_catalog::agent_text::source_text;
use codebot_app_catalog::import::manifest::is_import_key;
use codebot_catalog::skills::is_unsafe_archive_path;
use serde_json::{Map, Value, json};

pub const INSTANCE_TRANSFER_FORMAT: &str = "codebot-instance-transfer";
pub const INSTANCE_TRANSFER_VERSION: f64 = 1.0;
/// `INSTANCE_TRANSFER_MANIFEST` (`@codebot/team-client/instance-transfer-copy`).
pub const INSTANCE_TRANSFER_MANIFEST: &str = "codebot-transfer.json";
pub const SHARED_FOLDER: &str = "shared";
pub const SERVER_FOLDER: &str = "server";
pub const LIBRARY_FOLDER: &str = "library";
const TRANSFER_MEMBERS: usize = 1000;
pub const TRANSFER_SHARED_SKILLS: usize = 1000;
pub const SHARED_SKILL_BYTES: usize = 10 * 1024 * 1024;
pub const TRANSFER_CHANNELS: usize = 1000;
const INSTANCE_TRANSFER_CHANNEL_FILES: usize = 50_000;
/// `TRANSFER_WORKFLOWS` (`instance-transfer-workflows.ts`).
pub const TRANSFER_WORKFLOWS: usize = 200;

/// `INPUT_LIMITS` used here.
mod limits {
    pub const IDENTIFIER: usize = 128;
    pub const AGENT_NAME: usize = 80;
    pub const AGENT_TITLE: usize = 120;
    pub const AGENT_DESCRIPTION: usize = 2_000;
    pub const AGENT_SKILLS: usize = 32;
    pub const CHANNEL_MEMORIES: usize = 32;
    pub const AGENT_MEMORY_TEXT: usize = 500;
    pub const AGENT_ROUTINES: usize = 64;
    pub const ROUTINE_NAME: usize = 80;
    pub const ROUTINE_INSTRUCTION: usize = 100_000;
    pub const ROUTINE_RUNS_PAGE: usize = 100;
    pub const AGENTS: usize = 100;
    pub const PATH: usize = 4_096;
    pub const MCP_SERVERS: usize = 100;
    pub const MCP_SERVER_NAME: usize = 80;
    pub const MCP_COMMAND: usize = 4_096;
    pub const MCP_ARGS: usize = 64;
    pub const MCP_ARG_VALUE: usize = 4_096;
    pub const MCP_ENV_VARIABLES: usize = 64;
    pub const MCP_ENV_NAME: usize = 255;
    pub const MCP_ENV_VALUE: usize = 8_192;
    pub const MCP_HEADERS: usize = 32;
    pub const MCP_HEADER_VALUE: usize = 8_192;
    pub const MCP_URL: usize = 2_048;
}

const ROUTINE_LIMIT_POLICIES: &[&str] = &["wait", "skip"];
const ROUTINE_MISSED_POLICIES: &[&str] = &["skip", "run-once"];
const ROUTINE_RUN_PLACES: &[&str] = &["chat", "thread"];

fn utf16_length(text: &str) -> usize {
    text.encode_utf16().count()
}

/// An Effect schema, enough of it for the manifest.
enum Schema {
    /// `Schema.String` with a maximum and a minimum length.
    Text { max: usize, min: usize },
    String,
    Boolean,
    Number,
    Unknown,
    Literals(&'static [&'static str]),
    Guard(fn(&Value) -> bool),
    NullOr(Box<Schema>),
    Array(Box<Schema>, usize),
    /// Fields: name, schema, optional (`Schema.optionalKey`).
    Struct(Vec<(&'static str, Schema, bool)>),
    /// `Schema.Record(Schema.String, Schema.Unknown)`.
    Record,
}

use Schema::{Array, Boolean, Guard, Literals, NullOr, Number, Record, Struct, Unknown};

fn text(max: usize) -> Schema {
    Schema::Text { max, min: 0 }
}

fn name(max: usize) -> Schema {
    Schema::Text { max, min: 1 }
}

fn array(item: Schema, max: usize) -> Schema {
    Array(Box::new(item), max)
}

fn null_or(schema: Schema) -> Schema {
    NullOr(Box::new(schema))
}

fn decode(schema: &Schema, value: &Value) -> Option<Value> {
    match schema {
        Schema::Text { max, min } => {
            let text = value.as_str()?;
            let length = utf16_length(text);
            (length <= *max && length >= *min).then(|| value.clone())
        }
        Schema::String => value.is_string().then(|| value.clone()),
        Boolean => value.is_boolean().then(|| value.clone()),
        Number => value.is_number().then(|| value.clone()),
        Unknown => Some(value.clone()),
        Literals(options) => value.as_str().filter(|text| options.contains(text)).map(|_| value.clone()),
        Guard(is) => is(value).then(|| value.clone()),
        NullOr(inner) => if value.is_null() { Some(Value::Null) } else { decode(inner, value) },
        Array(item, max) => {
            let items = value.as_array()?;
            if items.len() > *max {
                return None;
            }
            items.iter().map(|item_value| decode(item, item_value)).collect::<Option<Vec<_>>>().map(Value::Array)
        }
        Struct(fields) => {
            let object = value.as_object()?;
            let mut out = Map::new();
            for (key, field, optional) in fields {
                match object.get(*key) {
                    Some(field_value) => {
                        out.insert((*key).to_owned(), decode(field, field_value)?);
                    }
                    None if *optional => {}
                    None => return None,
                }
            }
            Some(Value::Object(out))
        }
        Record => value.as_object().map(|_| value.clone()),
    }
}

fn key_guard(value: &Value) -> bool {
    is_import_key(Some(value))
}

fn provider_guard(value: &Value) -> bool {
    is_agent_provider(Some(value))
}

fn schedule_guard(value: &Value) -> bool {
    crate::schedule::is_routine_schedule(value)
}

fn hue_guard(value: &Value) -> bool {
    is_avatar_hue(Some(value))
}

fn effort_guard(value: &Value) -> bool {
    is_reasoning_effort(Some(value))
}

fn busy_guard(value: &Value) -> bool {
    is_busy_message_mode(Some(value))
}

fn task_limit_guard(value: &Value) -> bool {
    is_agent_task_limit(Some(value))
}

fn bounded(value: Option<&Value>, max: usize) -> bool {
    value.and_then(Value::as_str).is_some_and(|text| utf16_length(text) <= max)
}

fn bounded_list(value: Option<&Value>, count: usize, each: usize) -> bool {
    value
        .and_then(Value::as_array)
        .is_some_and(|items| items.len() <= count && items.iter().all(|item| bounded(Some(item), each)))
}

fn pair_list(value: Option<&Value>, count: usize, each: usize) -> bool {
    value.and_then(Value::as_array).is_some_and(|items| {
        items.len() <= count
            && items.iter().all(|item| {
                item.as_object().is_some_and(|pair| {
                    bounded(pair.get("key"), limits::MCP_ENV_NAME) && bounded(pair.get("value"), each)
                })
            })
    })
}

/// `isMcpServerConfig` of `@codebot/contracts/ipc`.
pub fn is_mcp_server_config(value: &Value) -> bool {
    let Some(config) = value.as_object() else { return false };
    bounded(config.get("id"), limits::IDENTIFIER)
        && bounded(config.get("name"), limits::MCP_SERVER_NAME)
        && matches!(config.get("transport").and_then(Value::as_str), Some("stdio" | "http"))
        && config.get("enabled").is_some_and(Value::is_boolean)
        && bounded(config.get("command"), limits::MCP_COMMAND)
        && bounded_list(config.get("args"), limits::MCP_ARGS, limits::MCP_ARG_VALUE)
        && pair_list(config.get("env"), limits::MCP_ENV_VARIABLES, limits::MCP_ENV_VALUE)
        && bounded_list(config.get("envPassthrough"), limits::MCP_ENV_VARIABLES, limits::MCP_ENV_NAME)
        && bounded(config.get("workingDirectory"), limits::PATH)
        && bounded(config.get("url"), limits::MCP_URL)
        && pair_list(config.get("headers"), limits::MCP_HEADERS, limits::MCP_HEADER_VALUE)
}

fn routine() -> Schema {
    Struct(vec![
        ("key", name(limits::IDENTIFIER), false),
        ("name", name(limits::ROUTINE_NAME), false),
        ("instruction", name(limits::ROUTINE_INSTRUCTION), false),
        ("active", Boolean, false),
        ("timezone", text(64), false),
        ("schedule", Guard(schedule_guard), false),
        ("limitPolicy", Literals(ROUTINE_LIMIT_POLICIES), true),
        ("missedPolicy", Literals(ROUTINE_MISSED_POLICIES), true),
        ("runIn", Literals(ROUTINE_RUN_PLACES), true),
        ("runs", array(Unknown, limits::ROUTINE_RUNS_PAGE), true),
    ])
}

fn agent() -> Schema {
    Struct(vec![
        ("key", Guard(key_guard), false),
        ("name", name(limits::AGENT_NAME), false),
        ("title", text(limits::AGENT_TITLE), false),
        ("description", text(limits::AGENT_DESCRIPTION), false),
        ("avatarSeed", text(128), false),
        ("avatarHue", null_or(Guard(hue_guard)), false),
        ("avatarColor", Schema::String, true),
        ("chatColor", Schema::String, true),
        ("avatar", null_or(text(512)), false),
        ("provider", Guard(provider_guard), false),
        ("model", name(256), false),
        ("reasoningEffort", Guard(effort_guard), false),
        ("notifications", Boolean, false),
        ("busyMessageMode", Guard(busy_guard), true),
        ("taskLimit", Guard(task_limit_guard), true),
        ("skills", array(text(512), limits::AGENT_SKILLS), false),
        ("files", null_or(text(512)), false),
        ("routines", array(routine(), limits::AGENT_ROUTINES), false),
        ("oneTimeRoutines", array(routine(), limits::AGENT_ROUTINES), true),
        (
            "memories",
            array(
                Struct(vec![
                    ("text", name(limits::AGENT_MEMORY_TEXT), false),
                    ("inclusion", Literals(&["essential", "searchable"]), true),
                ]),
                512,
            ),
            false,
        ),
        ("preferences", Unknown, true),
        ("history", text(512), true),
        ("webhookRoutines", array(Unknown, limits::AGENT_ROUTINES), true),
    ])
}

fn settings() -> Schema {
    let model = Struct(vec![
        ("id", name(256), false),
        ("name", text(256), false),
        ("contextWindow", Number, true),
        ("maxOutput", Number, true),
        ("reasoningEfforts", array(Schema::String, 16), true),
        ("inputs", array(Schema::String, 16), true),
    ]);
    Struct(vec![
        ("mcpServers", array(Guard(is_mcp_server_config), limits::MCP_SERVERS), false),
        (
            "customProviders",
            array(
                Struct(vec![
                    ("id", name(64), false),
                    ("name", name(128), false),
                    ("baseUrl", name(2048), false),
                    ("models", array(model, 256), false),
                    ("needsApiKey", Boolean, false),
                    ("harness", Schema::String, true),
                ]),
                32,
            ),
            false,
        ),
        (
            "customAgents",
            array(
                Struct(vec![
                    ("id", name(64), false),
                    ("name", name(128), false),
                    ("command", name(4096), false),
                    ("args", array(text(4096), 64), false),
                    ("envNames", array(text(256), 64), false),
                ]),
                32,
            ),
            false,
        ),
        (
            "sidebarSections",
            array(
                Struct(vec![("name", name(128), false), ("agentKeys", array(Guard(key_guard), limits::AGENTS), false)]),
                64,
            ),
            false,
        ),
        (
            "routineFlows",
            array(
                Struct(vec![
                    ("routineKey", name(limits::IDENTIFIER), false),
                    ("fromAgentKey", Guard(key_guard), false),
                    ("toAgentKey", Guard(key_guard), false),
                    ("instruction", text(limits::ROUTINE_INSTRUCTION), false),
                ]),
                512,
            ),
            false,
        ),
        ("cleared", array(name(128), 128), true),
        ("workflows", array(Unknown, TRANSFER_WORKFLOWS), true),
        (
            "routineFlowPositions",
            array(
                Struct(vec![
                    ("agentKey", Guard(key_guard), false),
                    ("nodeKey", name(limits::IDENTIFIER + 16), false),
                    ("x", Number, false),
                    ("y", Number, false),
                ]),
                5_000,
            ),
            true,
        ),
    ])
}

fn channel() -> Schema {
    Struct(vec![
        ("key", name(limits::IDENTIFIER), false),
        ("name", name(limits::AGENT_NAME), false),
        ("title", text(limits::AGENT_TITLE), false),
        ("instructions", text(limits::AGENT_DESCRIPTION), false),
        ("members", array(Guard(key_guard), limits::AGENTS), false),
        ("lead", null_or(Guard(key_guard)), false),
        ("isolated", Boolean, true),
        ("browser", Unknown, true),
        ("icon", Unknown, true),
        ("image", null_or(text(512)), false),
        ("archived", Boolean, false),
        ("memories", array(name(limits::AGENT_MEMORY_TEXT), limits::CHANNEL_MEMORIES), false),
        ("routines", array(routine(), limits::AGENT_ROUTINES), false),
        ("webhookRoutines", array(Unknown, limits::AGENT_ROUTINES), true),
        ("messages", array(text(512), 10_000), true),
        ("files", array(Unknown, INSTANCE_TRANSFER_CHANNEL_FILES), true),
    ])
}

fn manifest() -> Schema {
    Struct(vec![
        ("format", Literals(&[INSTANCE_TRANSFER_FORMAT]), false),
        ("version", Number, false),
        (
            "source",
            Struct(vec![("appVersion", text(64), false), ("exportedAt", null_or(text(64)), false)]),
            false,
        ),
        ("agents", array(Unknown, limits::AGENTS), false),
        ("settings", null_or(Unknown), false),
        ("shared", null_or(Literals(&[SHARED_FOLDER])), false),
        ("signedIn", array(Guard(provider_guard), 32), false),
        ("channels", array(Unknown, TRANSFER_CHANNELS), true),
        ("exporter", text(128), true),
        ("serverPreferences", Record, true),
        ("serverIdentity", Unknown, true),
        ("sharedSkills", array(Unknown, TRANSFER_SHARED_SKILLS), true),
        ("memberPreferences", array(Unknown, TRANSFER_MEMBERS), true),
    ])
}

pub fn agent_prefix(key: &str) -> String {
    format!("agents/{key}/")
}

pub fn channel_prefix(key: &str) -> String {
    format!("channels/{key}/")
}

fn str_of<'v>(value: &'v Value, key: &str) -> Option<&'v str> {
    value.get(key).and_then(Value::as_str)
}

/// `hasSafePaths`: the avatar, files, history and skills of an agent are under `agents/<key>/`.
fn has_safe_paths(agent: &Value) -> bool {
    let prefix = agent_prefix(str_of(agent, "key").unwrap_or(""));
    let mut paths: Vec<&str> =
        ["avatar", "files", "history"].iter().filter_map(|key| str_of(agent, key)).collect();
    paths.extend(agent["skills"].as_array().into_iter().flatten().filter_map(Value::as_str));
    paths.iter().all(|path| path.starts_with(&prefix) && !is_unsafe_archive_path(path))
}

fn failure(key: &str) -> String {
    source_text(key, &[])
}

fn numbered(key: &str, index: usize) -> String {
    source_text(key, &[("number", &(index + 1).to_string())])
}

/// `decodeChannels`.
fn decode_channels(values: &[Value], agent_keys: &HashSet<String>, warnings: &mut Vec<String>) -> Vec<Value> {
    let schema = channel();
    let mut keys = HashSet::new();
    let mut channels = Vec::new();
    for (index, item) in values.iter().enumerate() {
        let decoded = decode(&schema, item);
        let valid = decoded.as_ref().is_some_and(|channel| {
            let key = str_of(channel, "key").unwrap_or("");
            let prefix = channel_prefix(key);
            let safe = |path: &str| path.starts_with(&prefix) && !is_unsafe_archive_path(path);
            !keys.contains(key)
                && is_import_key(channel.get("key"))
                && str_of(channel, "image").is_none_or(safe)
                && channel["messages"].as_array().into_iter().flatten().filter_map(Value::as_str).all(safe)
        });
        let Some(mut channel) = decoded.filter(|_| valid) else {
            warnings.push(numbered("error.import.transferChannelInvalid", index));
            continue;
        };
        keys.insert(str_of(&channel, "key").unwrap_or("").to_owned());
        let mut members: Vec<String> = Vec::new();
        for member in channel["members"].as_array().into_iter().flatten().filter_map(Value::as_str) {
            if !members.iter().any(|known| known == member) && agent_keys.contains(member) {
                members.push(member.to_owned());
            }
        }
        if members.is_empty() {
            continue;
        }
        let lead = str_of(&channel, "lead").filter(|lead| members.iter().any(|member| member == lead)).map(str::to_owned);
        channel["members"] = json!(members);
        channel["lead"] = lead.map_or(Value::Null, Value::String);
        channels.push(channel);
    }
    channels
}

/// `decodeTransferManifest`: the manifest as the TS returns it (`TransferManifest`, JSON) and the warnings, or the
/// error text.
pub fn decode_transfer_manifest(bytes: &[u8]) -> Result<(Value, Vec<String>), String> {
    let not_file = || failure("error.import.transferNotFile");
    let text = std::str::from_utf8(bytes).map_err(|_| not_file())?;
    // `TextDecoder` drops one leading byte order mark; `JSON.parse` then reads the rest.
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let value: Value = serde_json::from_str(text).map_err(|_| not_file())?;
    let file = decode(&manifest(), &value).ok_or_else(not_file)?;
    if file["version"].as_f64() != Some(INSTANCE_TRANSFER_VERSION) {
        return Err(failure("error.import.transferNewer"));
    }
    let mut warnings = Vec::new();
    let mut keys = HashSet::new();
    let mut agents = Vec::new();
    let agent_schema = agent();
    for (index, item) in file["agents"].as_array().into_iter().flatten().enumerate() {
        match decode(&agent_schema, item) {
            Some(agent) if !keys.contains(str_of(&agent, "key").unwrap_or("")) && has_safe_paths(&agent) => {
                keys.insert(str_of(&agent, "key").unwrap_or("").to_owned());
                agents.push(agent);
            }
            _ => warnings.push(numbered("error.import.transferAgentInvalid", index)),
        }
    }
    let settings = match &file["settings"] {
        Value::Null => Value::Null,
        value => decode(&settings(), value).unwrap_or_else(|| {
            warnings.push(failure("error.import.transferSettingsInvalid"));
            Value::Null
        }),
    };
    let server_preferences = file.get("serverPreferences").cloned().unwrap_or(Value::Null);
    if agents.is_empty() && settings.is_null() && server_preferences.is_null() {
        return Err(failure("error.import.transferEmpty"));
    }
    let source = &file["source"];
    let app_version = str_of(source, "appVersion").filter(|text| !text.is_empty()).unwrap_or("unknown");
    let exported_at = str_of(source, "exportedAt")
        .filter(|text| !text.is_empty() && codebot_cloud_sync::dates::parse(text).is_some())
        .map_or(Value::Null, |text| Value::String(text.to_owned()));
    let channels = decode_channels(
        file.get("channels").and_then(Value::as_array).map_or(&[][..], Vec::as_slice),
        &keys,
        &mut warnings,
    );
    let manifest = json!({
        "appVersion": app_version,
        "exportedAt": exported_at,
        "agents": agents,
        "settings": settings,
        "shared": file["shared"],
        "signedIn": file["signedIn"],
        "channels": channels,
        "exporter": file.get("exporter").cloned().unwrap_or(Value::Null),
        "serverPreferences": server_preferences,
        "serverIdentity": file.get("serverIdentity").cloned().unwrap_or(Value::Null),
        "sharedSkills": file.get("sharedSkills").cloned().unwrap_or_else(|| json!([])),
        "memberPreferences": file.get("memberPreferences").cloned().unwrap_or_else(|| json!([])),
    });
    Ok((manifest, warnings))
}
