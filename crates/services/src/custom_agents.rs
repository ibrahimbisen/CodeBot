//! Custom agents: input checks (`ipc/custom-agent-inputs.ts`, `acp-agent-command.ts`, contracts `ipc-custom-agents.ts`),
//! the `custom-agents.json` store (`custom-agent-store.ts`) and the save-if-unchanged rules (`custom-agent-changes.ts`).
//! Not ported: resolving a command on the real PATH by the app login shell, and the ACP check (`acp-agent-check.ts`).
use crate::{Cipher, NOT_RUN, ServiceError, fsutil::write_atomically, js_len};
use base64::Engine;
use codebot_os::safe_storage::crypto::node_base64_decode;
use codebot_catalog::skills::js_trim;
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

pub const CUSTOM_AGENTS_FILE: &str = "custom-agents.json";
pub const LIMIT_AGENTS: usize = 16;
pub const LIMIT_COMMAND: usize = 1_024;
pub const LIMIT_ARGS: usize = 32;
pub const LIMIT_ARG: usize = 1_024;
pub const LIMIT_ENV: usize = 16;
pub const LIMIT_ENV_VALUE: usize = 4_096;
pub const LIMIT_USAGE_PROMPT: usize = 256;
pub const AGENT_NAME_LIMIT: usize = 80;
const IDENTIFIER_LIMIT: usize = 128;

/// Provider ids built into the app (`AGENT_PROVIDERS`); a new custom agent cannot use them.
pub const AGENT_PROVIDERS: [&str; 18] = [
    "codex", "claude", "grok", "opencode", "antigravity", "cursor", "cline", "pi", "muse", "inception", "deepseek", "openrouter",
    "hermes", "acp", "kimi", "devin", "copilot", "mistral",
];
const RESERVED_AT_RELEASE: [&str; 7] = ["codex", "claude", "grok", "opencode", "antigravity", "acp", "custom"];

static ID_PATTERN: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^[a-z0-9][a-z0-9-]{0,39}$").expect("regex"));
static ENV_NAME_PATTERN: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^[A-Za-z_][A-Za-z0-9_]*$").expect("regex"));
static COMMAND_NAME_PATTERN: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^[A-Za-z0-9][A-Za-z0-9._+-]{0,127}$").expect("regex"));
static WINDOWS_SCRIPT_ARG: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^[A-Za-z0-9_.,:=@+/\\-]+$").expect("regex"));
static WINDOWS_DRIVE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^[A-Za-z]:[\\/]").expect("regex"));

pub mod text {
    pub const ID_INVALID: &str = "An agent ID must be lowercase letters, digits or `-`, and cannot be the ID of a built-in provider.";
    pub const ENV_INVALID: &str =
        "A variable name must be letters, digits or `_`, and not start with a digit. Use each name once, at most 16 names.";
    pub const USAGE_PROMPT_INVALID: &str = "A usage command must be one line of at most 256 characters.";
    pub const COMMAND_INVALID: &str = "The command must be a full path, a path that starts with ~/, or a command name with no spaces.";
    pub const ARGS_INVALID: &str = "An argument cannot contain a line break. Use at most 32 arguments.";
    pub const WINDOWS_SCRIPT: &str = "A .cmd or .bat command can take only letters, numbers and - _ . , : = @ + / \\ in its arguments.";
    pub const READ_ONLY: &str =
        "The saved custom agents were written by a newer version of CodeBot, or the file cannot be read. Update CodeBot to change them.";
    pub const NO_SECURE_STORAGE: &str = "This computer has no secure storage, so environment values cannot be saved. Remove them and try again.";
    pub const NOT_SAVED: &str = "This custom agent is not saved. Refresh the list and try again.";
    pub const BINDING_CHANGED: &str = "The custom agent changed during installation. Try again.";
}

fn err(text: &str) -> ServiceError {
    ServiceError::failed(text)
}

fn bounded(value: &str, max: usize) -> bool {
    js_len(value) <= max
}

fn has_control(value: &str) -> bool {
    value.contains(['\0', '\r', '\n'])
}

pub fn is_custom_agent_id(value: &str) -> bool {
    ID_PATTERN.is_match(value) && !RESERVED_AT_RELEASE.contains(&value)
}

pub fn is_new_custom_agent_id(value: &str) -> bool {
    is_custom_agent_id(value) && !AGENT_PROVIDERS.contains(&value)
}

pub fn is_custom_agent_env_name(value: &str) -> bool {
    bounded(value, IDENTIFIER_LIMIT) && ENV_NAME_PATTERN.is_match(value)
}

pub fn is_custom_agent_usage_prompt(value: &str) -> bool {
    bounded(value, LIMIT_USAGE_PROMPT) && !js_trim(value).is_empty() && !has_control(value)
}

/// `agentCommandForm(command, platform)`: "path", "home", "name" or None. `platform` is `process.platform`.
pub fn agent_command_form(command: &str, platform: &str) -> Option<&'static str> {
    if command.is_empty() || js_len(command) > LIMIT_COMMAND {
        return None;
    }
    if has_control(command) || command != js_trim(command) {
        return None;
    }
    if command.starts_with("~/") {
        return Some("home");
    }
    let absolute = if cfg!(windows) {
        command.starts_with(['/', '\\']) || WINDOWS_DRIVE.is_match(command)
    } else {
        command.starts_with('/')
    };
    if absolute || (platform == "win32" && WINDOWS_DRIVE.is_match(command)) {
        return Some("path");
    }
    COMMAND_NAME_PATTERN.is_match(command).then_some("name")
}

/// `assertAgentArgs`.
pub fn assert_agent_args(args: &[String]) -> Result<(), ServiceError> {
    if args.len() > LIMIT_ARGS {
        return Err(err(text::ARGS_INVALID));
    }
    for arg in args {
        if js_len(arg) > LIMIT_ARG || has_control(arg) {
            return Err(err(text::ARGS_INVALID));
        }
    }
    Ok(())
}

/// `assertWindowsScriptArgs`.
pub fn assert_windows_script_args(executable: &str, args: &[String], platform: &str) -> Result<(), ServiceError> {
    let ext = Path::new(executable).extension().map(|e| format!(".{}", e.to_string_lossy().to_lowercase()));
    if platform != "win32" || !matches!(ext.as_deref(), Some(".cmd" | ".bat")) {
        return Ok(());
    }
    if executable.contains('"') || args.iter().any(|a| !WINDOWS_SCRIPT_ARG.is_match(a)) {
        return Err(err(text::WINDOWS_SCRIPT));
    }
    Ok(())
}

// ---- input parsing ----------------------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EnvInput {
    pub name: String,
    pub value: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SaveInput {
    pub id: String,
    pub name: String,
    pub command: String,
    pub args: Vec<String>,
    pub env: Vec<EnvInput>,
    pub usage_prompt: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CheckInput {
    pub command: String,
    pub args: Vec<String>,
    pub env: Vec<EnvInput>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub saved_agent_id: Option<String>,
}

fn parse_agent_id(value: Option<&Value>) -> Result<String, ServiceError> {
    match value.and_then(Value::as_str) {
        Some(id) if is_custom_agent_id(id) => Ok(id.to_owned()),
        _ => Err(err(text::ID_INVALID)),
    }
}

fn parse_command(value: Option<&Value>, platform: &str) -> Result<String, ServiceError> {
    match value.and_then(Value::as_str) {
        Some(command) if agent_command_form(command, platform).is_some() => Ok(command.to_owned()),
        _ => Err(err(text::COMMAND_INVALID)),
    }
}

fn parse_args(value: Option<&Value>) -> Result<Vec<String>, ServiceError> {
    let Some(value) = value else { return Ok(Vec::new()) };
    let Some(list) = value.as_array().filter(|l| l.len() <= LIMIT_ARGS) else { return Err(err(text::ARGS_INVALID)) };
    let mut out = Vec::new();
    for arg in list {
        match arg.as_str() {
            Some(s) if js_len(s) <= LIMIT_ARG && !has_control(s) => out.push(s.to_owned()),
            _ => return Err(err(text::ARGS_INVALID)),
        }
    }
    Ok(out)
}

fn parse_env(value: Option<&Value>) -> Result<Vec<EnvInput>, ServiceError> {
    let Some(value) = value else { return Ok(Vec::new()) };
    let Some(list) = value.as_array().filter(|l| l.len() <= LIMIT_ENV) else { return Err(err(text::ENV_INVALID)) };
    let mut env: Vec<EnvInput> = Vec::new();
    for entry in list {
        let Some(object) = entry.as_object() else { return Err(err(text::ENV_INVALID)) };
        let Some(name) = object.get("name").and_then(Value::as_str).filter(|n| is_custom_agent_env_name(n)) else {
            return Err(err(text::ENV_INVALID));
        };
        if env.iter().any(|e| e.name == name) {
            return Err(err(text::ENV_INVALID));
        }
        let value = match object.get("value") {
            Some(Value::Null) => None,
            Some(Value::String(s)) if js_len(s) <= LIMIT_ENV_VALUE => Some(s.clone()),
            _ => return Err(err(text::ENV_INVALID)),
        };
        env.push(EnvInput { name: name.to_owned(), value });
    }
    Ok(env)
}

fn parse_usage_prompt(value: Option<&Value>) -> Result<Option<String>, ServiceError> {
    match value {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) if s.is_empty() => Ok(None),
        Some(Value::String(s)) if is_custom_agent_usage_prompt(s) => Ok(Some(js_trim(s).to_owned())),
        _ => Err(err(text::USAGE_PROMPT_INVALID)),
    }
}

/// `parseSaveCustomAgent`.
pub fn parse_save(input: &Value, platform: &str) -> Result<SaveInput, ServiceError> {
    let Some(object) = input.as_object() else { return Err(err(text::COMMAND_INVALID)) };
    let id = parse_agent_id(object.get("id"))?;
    let name = match object.get("name").and_then(Value::as_str) {
        Some(n) if !js_trim(n).is_empty() => {
            if js_len(n) > AGENT_NAME_LIMIT {
                return Err(err("Display name is too long."));
            }
            js_trim(n).to_owned()
        }
        _ => return Err(err("Display name is required.")),
    };
    Ok(SaveInput {
        id,
        name,
        command: parse_command(object.get("command"), platform)?,
        args: parse_args(object.get("args"))?,
        env: parse_env(object.get("env"))?,
        usage_prompt: parse_usage_prompt(object.get("usagePrompt"))?,
    })
}

/// `parseDeleteCustomAgent`.
pub fn parse_delete(input: &Value) -> Result<String, ServiceError> {
    let Some(object) = input.as_object() else { return Err(err(text::ID_INVALID)) };
    parse_agent_id(object.get("id"))
}

/// `parseCheckCustomAgent`.
pub fn parse_check(input: &Value, platform: &str) -> Result<CheckInput, ServiceError> {
    let Some(object) = input.as_object() else { return Err(err(text::COMMAND_INVALID)) };
    Ok(CheckInput {
        command: parse_command(object.get("command"), platform)?,
        args: parse_args(object.get("args"))?,
        env: parse_env(object.get("env"))?,
        saved_agent_id: match object.get("savedAgentId") {
            None => None,
            some => Some(parse_agent_id(some)?),
        },
    })
}

// ---- the store ------------------------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
struct Stored {
    id: String,
    name: String,
    command: String,
    args: Vec<String>,
    env_names: Vec<String>,
    usage_prompt: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    secret: Option<Value>,
}

struct Entry {
    stored: Stored,
    values: Option<Values>,
}

fn parse_stored(value: &Value) -> Option<Stored> {
    let o = value.as_object()?;
    let strings = |key: &str| -> Option<Vec<String>> { o.get(key)?.as_array()?.iter().map(|v| v.as_str().map(str::to_owned)).collect() };
    let usage = match o.get("usagePrompt") {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) => {
            let trimmed = js_trim(s);
            (!s.is_empty() && is_custom_agent_usage_prompt(trimmed)).then(|| trimmed.to_owned())
        }
        Some(_) => return None,
    };
    let secret = match o.get("secret") {
        None => None,
        Some(v @ (Value::Null | Value::String(_))) => Some(v.clone()),
        Some(_) => return None,
    };
    Some(Stored {
        id: o.get("id")?.as_str()?.to_owned(),
        name: o.get("name")?.as_str()?.to_owned(),
        command: o.get("command")?.as_str()?.to_owned(),
        args: strings("args")?,
        env_names: strings("envNames")?,
        usage_prompt: usage,
        secret,
    })
}

/// A stored entry as the app keeps it in memory (`snapshot`): taken as it is (no `usagePrompt` trim), strict types.
fn stored_from_state(value: &Value) -> Option<Stored> {
    let o = value.as_object()?;
    let text = |key: &str| o.get(key)?.as_str().map(str::to_owned);
    let strings = |key: &str| -> Option<Vec<String>> { o.get(key)?.as_array()?.iter().map(|v| v.as_str().map(str::to_owned)).collect() };
    let usage_prompt = match o.get("usagePrompt") {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) => Some(s.clone()),
        Some(_) => return None,
    };
    let secret = match o.get("secret") {
        None => None,
        Some(v @ (Value::Null | Value::String(_))) => Some(v.clone()),
        Some(_) => return None,
    };
    Some(Stored { id: text("id")?, name: text("name")?, command: text("command")?, args: strings("args")?, env_names: strings("envNames")?, usage_prompt, secret })
}

fn parse_agent_file(contents: &str) -> Option<Vec<Stored>> {
    let value: Value = serde_json::from_str(contents).ok()?;
    let o = value.as_object()?;
    // `z.literal(1)` after `JSON.parse`: `1.0` is 1 too.
    if o.get("version")?.as_f64()? != 1.0 {
        return None;
    }
    o.get("agents")?.as_array()?.iter().map(parse_stored).collect()
}

/// Environment values in the order they were saved (JavaScript objects keep insertion order).
pub type Values = Vec<(String, String)>;

struct OrderedValues(Values);

impl<'de> Deserialize<'de> for OrderedValues {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct Visitor;
        impl<'de> serde::de::Visitor<'de> for Visitor {
            type Value = OrderedValues;
            fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
                f.write_str("an object of strings")
            }
            fn visit_map<A: serde::de::MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
                let mut out: Values = Vec::new();
                while let Some((key, value)) = map.next_entry::<String, String>()? {
                    match out.iter_mut().find(|(k, _)| *k == key) {
                        Some(slot) => slot.1 = value,
                        None => out.push((key, value)),
                    }
                }
                Ok(OrderedValues(out))
            }
        }
        deserializer.deserialize_map(Visitor)
    }
}

#[derive(Deserialize)]
struct SecretBlob {
    values: OrderedValues,
}

fn values_json(values: &Values) -> String {
    let body: Vec<String> = values.iter().map(|(k, v)| format!("{}:{}", Value::String(k.clone()), Value::String(v.clone()))).collect();
    format!("{{\"values\":{{{}}}}}", body.join(","))
}

fn get_value<'a>(values: Option<&'a Values>, name: &str) -> Option<&'a String> {
    values?.iter().find(|(k, _)| k == name).map(|(_, v)| v)
}

fn merge_env(env: &[EnvInput], saved: Option<&Values>) -> Result<Vec<(String, String)>, ServiceError> {
    env.iter()
        .map(|entry| {
            let value = entry.value.clone().or_else(|| get_value(saved, &entry.name).cloned());
            value.map(|v| (entry.name.clone(), v)).ok_or_else(|| err(&format!("Enter a value for {}.", entry.name)))
        })
        .collect()
}

pub type Resolver = Box<dyn Fn(&str) -> Option<String> + Send + Sync>;

pub struct CustomAgentStore {
    path: PathBuf,
    cipher: Box<dyn Cipher>,
    resolve: Resolver,
    entries: Vec<Entry>,
    read_only: bool,
}

impl CustomAgentStore {
    pub fn new(path: impl Into<PathBuf>, cipher: Box<dyn Cipher>, resolve: Resolver) -> Self {
        Self { path: path.into(), cipher, resolve, entries: Vec::new(), read_only: false }
    }

    /// The store with the state the app keeps in memory (`snapshot` of an earlier call): `save` and `remove` then work
    /// on that state like the TypeScript store, which does not read the file again after `load`.
    pub fn from_state(path: impl Into<PathBuf>, cipher: Box<dyn Cipher>, resolve: Resolver, state: &Value) -> Result<Self, ServiceError> {
        let bad = || ServiceError::invalid("Parameter state is not a custom agent store state.");
        let read_only = state.get("readOnly").and_then(Value::as_bool).ok_or_else(bad)?;
        let entries = state
            .get("entries")
            .and_then(Value::as_array)
            .ok_or_else(bad)?
            .iter()
            .map(|entry| {
                let stored = stored_from_state(entry.get("stored").ok_or_else(bad)?).ok_or_else(bad)?;
                let values = match entry.get("values") {
                    None | Some(Value::Null) => None,
                    Some(values) => Some(serde_json::from_value::<OrderedValues>(values.clone()).map_err(|_| bad())?.0),
                };
                Ok(Entry { stored, values })
            })
            .collect::<Result<Vec<_>, ServiceError>>()?;
        let mut store = Self::new(path, cipher, resolve);
        store.entries = entries;
        store.read_only = read_only;
        Ok(store)
    }

    /// `#openSecret`: values that cannot be read are null, except that a cipher which did not run (`NOT_RUN`: the
    /// Rust cipher has no key) stops the whole call, so that the app reads the file itself.
    fn open_secret(&self, sealed: Option<&Value>) -> Result<Option<Values>, ServiceError> {
        let Some(sealed) = sealed.and_then(Value::as_str).filter(|s| !s.is_empty()) else { return Ok(None) };
        // `Buffer.from(sealed, "base64")` is lenient.
        match self.cipher.decrypt(&node_base64_decode(sealed)) {
            // Through a `Value` first: a repeated key keeps its first place and last value, like `JSON.parse`.
            Ok(plain) => Ok(serde_json::from_str::<Value>(&plain).and_then(serde_json::from_value::<SecretBlob>).ok().map(|blob| blob.values.0)),
            Err(error) if error.code == NOT_RUN => Err(error),
            Err(_) => Ok(None),
        }
    }

    /// `load()`: a missing file is empty; an unreadable or newer file makes the store read-only.
    pub fn load(&mut self) -> Result<(), ServiceError> {
        // `readFile(path, "utf8")`: bad UTF-8 becomes U+FFFD.
        let contents = match std::fs::read(&self.path) {
            Ok(bytes) => String::from_utf8_lossy(&bytes).into_owned(),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(e) => return Err(e.into()),
        };
        match parse_agent_file(&contents) {
            None => {
                self.read_only = true;
                self.entries = Vec::new();
            }
            Some(stored) => {
                let entries = stored
                    .into_iter()
                    .map(|stored| self.open_secret(stored.secret.as_ref()).map(|values| Entry { stored, values }))
                    .collect::<Result<Vec<_>, _>>()?;
                self.read_only = false;
                self.entries = entries;
            }
        }
        Ok(())
    }

    pub fn list(&self) -> Vec<Value> {
        self.entries
            .iter()
            .map(|Entry { stored, .. }| {
                json!({
                    "id": stored.id, "name": stored.name, "command": stored.command, "args": stored.args,
                    "envNames": stored.env_names, "usagePrompt": stored.usage_prompt,
                    "resolvedCommand": (self.resolve)(&stored.command),
                })
            })
            .collect()
    }

    /// `configs()`: what the ACP client launches (this holds secret values; never log it).
    pub fn configs(&self) -> Vec<Value> {
        self.entries
            .iter()
            .map(|Entry { stored, values }| {
                let env: Vec<Value> = stored
                    .env_names
                    .iter()
                    .filter_map(|n| get_value(values.as_ref(), n).map(|v| json!({ "name": n, "value": v })))
                    .collect();
                json!({ "id": stored.id, "name": stored.name, "command": stored.command, "args": stored.args, "usagePrompt": stored.usage_prompt, "env": env })
            })
            .collect()
    }

    pub fn check_env(&self, env: &[EnvInput], saved_agent_id: Option<&str>) -> Result<Values, ServiceError> {
        let saved = saved_agent_id.and_then(|id| self.entries.iter().find(|e| e.stored.id == id));
        merge_env(env, saved.and_then(|e| e.values.as_ref()))
    }

    pub fn read_only(&self) -> bool {
        self.read_only
    }

    /// What the TypeScript store keeps in memory after a load or a change: each stored entry (as written to the file)
    /// with its secret values (null when they could not be read). Holds secret values; never log it.
    pub fn snapshot(&self) -> Value {
        let entries: Vec<Value> = self
            .entries
            .iter()
            .map(|Entry { stored, values }| {
                let values = values.as_ref().map_or(Value::Null, |v| Value::Object(v.iter().map(|(k, v)| (k.clone(), Value::String(v.clone()))).collect()));
                json!({ "stored": stored, "values": values })
            })
            .collect();
        json!({ "readOnly": self.read_only, "entries": entries })
    }

    pub fn assert_writable(&self) -> Result<(), ServiceError> {
        if self.read_only { Err(err(text::READ_ONLY)) } else { Ok(()) }
    }

    fn persist(&mut self, entries: Vec<Entry>) -> Result<(), ServiceError> {
        let stored: Vec<&Stored> = entries.iter().map(|e| &e.stored).collect();
        let content = format!("{{\"version\":1,\"agents\":{}}}\n", serde_json::to_string(&stored).map_err(|e| err(&e.to_string()))?);
        write_atomically(&self.path, &content, true)?;
        self.entries = entries;
        Ok(())
    }

    pub fn save(&mut self, input: &SaveInput) -> Result<(), ServiceError> {
        self.assert_writable()?;
        let index = self.entries.iter().position(|e| e.stored.id == input.id);
        if index.is_none() && self.entries.len() >= LIMIT_AGENTS {
            return Err(err(&format!("You can save at most {LIMIT_AGENTS} custom agents.")));
        }
        let current = index.map(|i| &self.entries[i]);
        let env_names: Vec<String> = input.env.iter().map(|e| e.name.clone()).collect();
        let keeps_secret = current.is_some_and(|c| input.env.iter().all(|e| e.value.is_none()) && env_names == c.stored.env_names);
        let (sealed, values): (Option<Value>, Option<Values>) = if keeps_secret {
            let c = current.expect("keeps_secret implies current");
            (Some(c.stored.secret.clone().unwrap_or(Value::Null)), c.values.clone())
        } else {
            let merged = merge_env(&input.env, current.and_then(|c| c.values.as_ref()))?;
            let values: Option<Values> = (!merged.is_empty()).then_some(merged);
            if values.is_some() && !self.cipher.can_persist() {
                return Err(err(text::NO_SECURE_STORAGE));
            }
            let sealed = match &values {
                Some(v) => {
                    let plain = values_json(v);
                    Value::String(base64::engine::general_purpose::STANDARD.encode(self.cipher.encrypt(&plain)?))
                }
                None => Value::Null,
            };
            (Some(sealed), values)
        };
        let next = Entry {
            stored: Stored {
                id: input.id.clone(),
                name: input.name.clone(),
                command: input.command.clone(),
                args: input.args.clone(),
                env_names,
                usage_prompt: input.usage_prompt.clone(),
                secret: sealed,
            },
            values,
        };
        let mut entries: Vec<Entry> = self.entries.iter().map(|e| Entry { stored: e.stored.clone(), values: e.values.clone() }).collect();
        match index {
            Some(i) => entries[i] = next,
            None => entries.push(next),
        }
        self.persist(entries)
    }

    pub fn remove(&mut self, id: &str) -> Result<(), ServiceError> {
        self.assert_writable()?;
        let remaining: Vec<Entry> = self
            .entries
            .iter()
            .filter(|e| e.stored.id != id)
            .map(|e| Entry { stored: e.stored.clone(), values: e.values.clone() })
            .collect();
        if remaining.len() == self.entries.len() {
            return Ok(());
        }
        self.persist(remaining)
    }
}

// ---- changes (the rules around save/remove) ---------------------------------------------------------------------

fn summary_of<'a>(list: &'a [Value], id: &str) -> Option<&'a Value> {
    list.iter().find(|a| a["id"] == id)
}

/// `CustomAgentChanges.save`: id rule, argument rule, then the store save. Returns the new list.
pub fn changes_save(store: &mut CustomAgentStore, input: &SaveInput) -> Result<Vec<Value>, ServiceError> {
    if !is_new_custom_agent_id(&input.id) && summary_of(&store.list(), &input.id).is_none() {
        return Err(err(text::ID_INVALID));
    }
    assert_agent_args(&input.args)?;
    store.save(input)?;
    Ok(store.list())
}

/// `CustomAgentChanges.saveIfUnchanged(input, expected)`: `expected` is the summary the caller saw (or None).
pub fn changes_save_if_unchanged(store: &mut CustomAgentStore, input: &SaveInput, expected: Option<&Value>) -> Result<Vec<Value>, ServiceError> {
    let list = store.list();
    let current = summary_of(&list, &input.id);
    let changed = current.is_none() != expected.is_none()
        || matches!((current, expected), (Some(c), Some(e)) if c["command"] != e["command"] || c["args"] != e["args"]);
    if changed {
        return Err(err(text::BINDING_CHANGED));
    }
    let mut next = input.clone();
    if let Some(c) = current {
        let names: Vec<String> = c["envNames"].as_array().map(|l| l.iter().filter_map(|n| n.as_str().map(str::to_owned)).collect()).unwrap_or_default();
        let mut env: Vec<EnvInput> = input.env.iter().filter(|e| !names.contains(&e.name)).cloned().collect();
        env.extend(names.iter().map(|n| EnvInput { name: n.clone(), value: None }));
        next.env = env;
        next.name = c["name"].as_str().unwrap_or_default().to_owned();
        next.usage_prompt = c["usagePrompt"].as_str().map(str::to_owned);
    }
    changes_save(store, &next)
}

/// `CustomAgentChanges.remove`.
pub fn changes_remove(store: &mut CustomAgentStore, id: &str) -> Result<Vec<Value>, ServiceError> {
    store.assert_writable()?;
    if summary_of(&store.list(), id).is_none() {
        return Err(err(text::NOT_SAVED));
    }
    store.remove(id)?;
    Ok(store.list())
}

/// A resolver for tests and the probe: a command resolves when its name is in `known` (name -> path).
pub fn map_resolver(known: Map<String, Value>) -> Resolver {
    Box::new(move |command| known.get(command).and_then(Value::as_str).map(str::to_owned))
}
