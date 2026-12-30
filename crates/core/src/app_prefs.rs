//! The app's preference files in the data folder, kept as the Electron main process keeps them: the same file names,
//! the same `version` fields and the same rules for a missing, damaged or unknown file, so a data folder moves between
//! the two apps unchanged. Each store follows its TypeScript source:
//! - The busy message mode, the agent defaults, the agent memory limit, the remote session reuse and the external link
//!   preference (`busy-message-mode-preference-store.ts`, `agent-defaults-preference-store.ts`,
//!   `agent-memory-limit-preference-store.ts`, `remote-session-reuse-preference-store.ts`, `external-link-opener.ts`;
//!   `PreferenceStore` in `preference-file.ts`): a missing file, a file that is not JSON and content that the decoder
//!   refuses keep the default; every other read error is an error (it stops the start of the Electron app).
//! - The language, the logo color and the interface size (`language-preference-store.ts`, `logo-color-service.ts`,
//!   `interface-size-service.ts`): every read error keeps the default.
//! - The setup state (`setup-store.ts`, version 2): read again at every call, never kept.
//!
//! A file is read at the first use of its store (the Electron app reads them all at its start) and then kept. A change
//! writes `{version, ...value}` and a line end atomically (`writeJsonFileAtomically`, mode 0600), one write at a time
//! per file, and the kept value changes only after the write; a write runs to its end also when its call is cancelled
//! (`Effect.uninterruptible`). The answer of a change is the new value.
//!
//! The renderer reaches the stores through the app channels of [`METHODS`] (renderer methods: see
//! `domain_endpoints::RENDERER_METHODS`). A change of the language, the logo color or the interface size also goes out
//! as its app event ([`EVENTS`]), as `src/main/index.ts` sends it to every window. The methods exist only when the core
//! knows the app data folder (`ServicesConfig::user_data`; the Tauri shell gives it).
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};

use codebot_bridge::protocol::RpcError;
use codebot_bridge::server::{Call, EventSink, Registry};
use serde_json::{Map, Value, json};

use crate::appearance::{self, Appearance};

pub const BUSY_MESSAGE_MODE_FILE: &str = "codebot-busy-message-mode-v1.json";
pub const AGENT_DEFAULTS_FILE: &str = "codebot-agent-defaults-v1.json";
pub const AGENT_MEMORY_LIMIT_FILE: &str = "codebot-agent-memory-limit-v1.json";
pub const REMOTE_SESSION_REUSE_FILE: &str = "codebot-remote-session-reuse-preference-v1.json";
pub const EXTERNAL_LINK_FILE: &str = "codebot-external-link-preference-v1.json";
pub const LANGUAGE_FILE: &str = "codebot-language-preference-v1.json";
pub const LOGO_COLOR_FILE: &str = "codebot-logo-color-preference-v1.json";
pub const INTERFACE_SIZE_FILE: &str = "codebot-interface-size-preference-v1.json";
pub const SETUP_FILE: &str = "codebot-setup-v2.json";

/// `BUSY_MESSAGE_MODES` (`ipc-queue.ts`); the default is `steer`.
pub const BUSY_MESSAGE_MODES: [&str; 2] = ["queue", "steer"];
/// `AGENT_MEMORY_LIMITS` (`ipc-agent-memories.ts`: `INPUT_LIMITS.agentMemories` is 64); the default is 256.
pub const AGENT_MEMORY_LIMITS: [u64; 4] = [64, 128, 256, 512];
/// `APP_LANGUAGES` (`app-language.ts`); the default is `system`.
pub const APP_LANGUAGES: [&str; 16] =
    ["system", "en", "ar", "de", "es", "fr", "he", "it", "ja", "ko", "nl", "pl", "pt", "ru", "tr", "zh"];
/// `APP_LOGO_COLORS` (`app-logo-color.ts`); the default is `blue`.
pub const APP_LOGO_COLORS: [&str; 10] =
    ["rose", "terracotta", "gold", "green", "blue", "lavender", "pink", "beige", "gray", "white"];
/// `APP_INTERFACE_SIZES` (`app-interface-size.ts`); the default is 100.
pub const APP_INTERFACE_SIZES: [u64; 10] = [67, 75, 80, 90, 100, 110, 125, 150, 175, 200];
/// `AGENT_PROVIDERS` (`agent-providers.ts`).
pub const AGENT_PROVIDERS: [&str; 18] = [
    "codex",
    "claude",
    "grok",
    "opencode",
    "antigravity",
    "cursor",
    "cline",
    "pi",
    "muse",
    "inception",
    "deepseek",
    "openrouter",
    "hermes",
    "acp",
    "kimi",
    "devin",
    "copilot",
    "mistral",
];
/// `AGENT_DEFAULT_KEYS` (`ipc-agents.ts`).
const AGENT_DEFAULT_KEYS: [&str; 3] = ["allowAutomation", "allowNewChat", "quickAcknowledgement"];
/// `EXTERNAL_LINK_APP_PATH_LIMIT` (`ipc-external-links.ts`).
const EXTERNAL_LINK_APP_PATH_LIMIT: usize = 1024;
/// `RENDERER_TIMING_LIMITS` (`ipc-app-auth.ts`).
const RENDERER_TIMING_LONG_TASKS: f64 = 10_000.0;
const RENDERER_TIMING_INPUTS: f64 = 100_000.0;
const RENDERER_TIMING_INPUT_DELAYS: usize = 64;
const RENDERER_TIMING_INPUT_DELAY_MS: f64 = 600_000.0;

pub const LANGUAGE_EVENT: &str = "app:language-preference";
pub const LOGO_COLOR_EVENT: &str = "app:logo-color-preference";
pub const INTERFACE_SIZE_EVENT: &str = "app:interface-size-preference";

/// The app channels of this module.
pub const METHODS: &[&str] = &[
    "app:get-setup-state",
    "app:report-renderer-timing",
    "app:get-busy-message-mode",
    "app:get-agent-defaults",
    "app:get-agent-memory-limit",
    "app:get-remote-session-reuse",
    "app:set-remote-session-reuse",
    "app:get-language-preference",
    "app:set-language-preference",
    "app:get-logo-color-preference",
    "app:set-logo-color-preference",
    "app:get-interface-size-preference",
    "app:set-interface-size-preference",
    "app:get-external-link-preference",
    "app:set-external-link-preference",
    appearance::GET_METHOD,
    appearance::SET_METHOD,
];

/// The app events of this module.
pub const EVENTS: &[&str] = &[LANGUAGE_EVENT, LOGO_COLOR_EVENT, INTERFACE_SIZE_EVENT, appearance::APPEARANCE_EVENT];

/// What a store does with a file that it cannot read.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Damage {
    /// `PreferenceStore.load`: a missing file or one that is not JSON keeps the default; other errors are errors.
    KeepDefaultIfMissingOrInvalid,
    /// The language, logo color and interface size reads: every error keeps the default.
    KeepDefault,
}

/// One kind of preference file.
pub struct Kind {
    pub file: &'static str,
    pub(crate) default: fn() -> Value,
    /// The kept value of a parsed file, or `None` for the default.
    pub(crate) decode: fn(&Value) -> Option<Value>,
    pub(crate) damage: Damage,
}

pub static BUSY_MESSAGE_MODE: Kind = Kind {
    file: BUSY_MESSAGE_MODE_FILE,
    default: || json!({ "mode": "steer" }),
    decode: decode_busy_message_mode,
    damage: Damage::KeepDefaultIfMissingOrInvalid,
};
pub static AGENT_DEFAULTS: Kind = Kind {
    file: AGENT_DEFAULTS_FILE,
    default: default_agent_defaults,
    decode: decode_agent_defaults,
    damage: Damage::KeepDefaultIfMissingOrInvalid,
};
pub static AGENT_MEMORY_LIMIT: Kind = Kind {
    file: AGENT_MEMORY_LIMIT_FILE,
    default: || json!({ "limit": 256 }),
    decode: decode_agent_memory_limit,
    damage: Damage::KeepDefaultIfMissingOrInvalid,
};
pub static REMOTE_SESSION_REUSE: Kind = Kind {
    file: REMOTE_SESSION_REUSE_FILE,
    default: || json!({ "keepBetweenRuns": true }),
    decode: decode_remote_session_reuse,
    damage: Damage::KeepDefaultIfMissingOrInvalid,
};
pub static EXTERNAL_LINK: Kind = Kind {
    file: EXTERNAL_LINK_FILE,
    default: || json!({ "target": { "kind": "default" } }),
    decode: decode_external_link,
    damage: Damage::KeepDefaultIfMissingOrInvalid,
};
pub static LANGUAGE: Kind = Kind {
    file: LANGUAGE_FILE,
    default: || json!({ "language": "system" }),
    decode: decode_language,
    damage: Damage::KeepDefault,
};
pub static LOGO_COLOR: Kind = Kind {
    file: LOGO_COLOR_FILE,
    default: || json!({ "color": "blue" }),
    decode: decode_logo_color,
    damage: Damage::KeepDefault,
};
pub static INTERFACE_SIZE: Kind = Kind {
    file: INTERFACE_SIZE_FILE,
    default: || json!({ "percent": 100 }),
    decode: decode_interface_size,
    damage: Damage::KeepDefault,
};

// The checks of `@codebot/contracts/runtime-values` on parsed JSON.

/// `value === number` (JSON `1` and `1.0` are one number in JavaScript).
fn is_number(value: Option<&Value>, number: f64) -> bool {
    value.and_then(Value::as_f64) == Some(number)
}

/// `Number.isSafeInteger(value)`.
fn safe_integer(value: Option<&Value>) -> Option<i64> {
    let number = value?.as_f64()?;
    (number.fract() == 0.0 && number.abs() <= 9_007_199_254_740_991.0).then_some(number as i64)
}

/// `isDynamicRecord(parsed) && parsed.version === version`.
pub(crate) fn versioned(parsed: &Value, version: f64) -> Option<&Map<String, Value>> {
    parsed.as_object().filter(|record| is_number(record.get("version"), version))
}

/// `isOneOf(list, value)` for a list of texts.
pub(crate) fn one_of<'a>(list: &[&str], value: Option<&'a Value>) -> Option<&'a str> {
    value.and_then(Value::as_str).filter(|text| list.contains(text))
}

/// `isOneOf(list, value)` for a list of numbers.
fn one_of_numbers(list: &[u64], value: Option<&Value>) -> Option<u64> {
    let number = value?.as_f64()?;
    list.iter().copied().find(|candidate| *candidate as f64 == number)
}

/// JavaScript's white space and line ends (`String.prototype.trim`).
pub(crate) fn js_space(c: char) -> bool {
    matches!(
        c,
        '\t' | '\n' | '\u{0B}' | '\u{0C}' | '\r' | ' ' | '\u{A0}' | '\u{1680}' | '\u{2000}'
            ..='\u{200A}' | '\u{2028}' | '\u{2029}' | '\u{202F}' | '\u{205F}' | '\u{3000}' | '\u{FEFF}'
    )
}

/// The length of a JavaScript string (UTF-16 code units).
pub(crate) fn js_length(text: &str) -> usize {
    text.encode_utf16().count()
}

fn decode_busy_message_mode(parsed: &Value) -> Option<Value> {
    let record = versioned(parsed, 1.0)?;
    Some(json!({ "mode": one_of(&BUSY_MESSAGE_MODES, record.get("mode"))? }))
}

/// `DEFAULT_AGENT_DEFAULTS` (`ipc-agents.ts`).
fn default_agent_defaults() -> Value {
    json!({
        "allowAutomation": false,
        "allowNewChat": false,
        "quickAcknowledgement": false,
        "planStartAfterMs": 10_000,
        "automationRunsPerHour": 30,
        "commitCoAuthor": true,
    })
}

/// `isPlanStartAfterMs`: `null`, or whole seconds from 5 s to 2^31 - 1 ms.
fn plan_start_after_ms(value: Option<&Value>) -> Option<Value> {
    if value == Some(&Value::Null) {
        return Some(Value::Null);
    }
    let ms = safe_integer(value)?;
    (ms % 1_000 == 0 && (5_000..=2_147_483_647).contains(&ms)).then(|| json!(ms))
}

/// `isAutomationRunsPerHour`: 1 to 10000.
fn automation_runs_per_hour(value: Option<&Value>) -> Option<Value> {
    safe_integer(value).filter(|runs| (1..=10_000).contains(runs)).map(|runs| json!(runs))
}

/// `createAgentDefaultsPreferenceStore`: every valid field over the defaults.
fn decode_agent_defaults(parsed: &Value) -> Option<Value> {
    let record = versioned(parsed, 1.0)?;
    let mut defaults = default_agent_defaults();
    let fields = defaults.as_object_mut().expect("an object");
    for key in AGENT_DEFAULT_KEYS {
        if let Some(Value::Bool(value)) = record.get(key) {
            fields.insert(key.into(), Value::Bool(*value));
        }
    }
    if let Some(value) = plan_start_after_ms(record.get("planStartAfterMs")) {
        fields.insert("planStartAfterMs".into(), value);
    }
    if let Some(value) = automation_runs_per_hour(record.get("automationRunsPerHour")) {
        fields.insert("automationRunsPerHour".into(), value);
    }
    if let Some(Value::Bool(value)) = record.get("commitCoAuthor") {
        fields.insert("commitCoAuthor".into(), Value::Bool(*value));
    }
    Some(defaults)
}

fn decode_agent_memory_limit(parsed: &Value) -> Option<Value> {
    let record = versioned(parsed, 1.0)?;
    Some(json!({ "limit": one_of_numbers(&AGENT_MEMORY_LIMITS, record.get("limit"))? }))
}

fn decode_remote_session_reuse(parsed: &Value) -> Option<Value> {
    match versioned(parsed, 1.0)?.get("keepBetweenRuns") {
        Some(Value::Bool(keep)) => Some(json!({ "keepBetweenRuns": keep })),
        _ => None,
    }
}

/// `isExternalLinkAppPath`.
fn external_link_app_path(value: Option<&Value>) -> Option<&str> {
    let path = value?.as_str()?;
    let fits = path.trim_matches(js_space) == path
        && !path.is_empty()
        && js_length(path) <= EXTERNAL_LINK_APP_PATH_LIMIT
        && !path.contains(['\0', '\r', '\n']);
    fits.then_some(path)
}

/// `decodeExternalLinkTarget`.
pub fn external_link_target(value: Option<&Value>) -> Option<Value> {
    let target = value?.as_object()?;
    match target.get("kind").and_then(Value::as_str)? {
        kind @ ("default" | "codebot") => Some(json!({ "kind": kind })),
        "app" => Some(json!({ "kind": "app", "path": external_link_app_path(target.get("path"))? })),
        _ => None,
    }
}

/// The stored preference (a file that the main side wrote): its app path counts as chosen (W-17).
fn decode_external_link(parsed: &Value) -> Option<Value> {
    let target = external_link_target(versioned(parsed, 1.0)?.get("target"))?;
    if let Some(path) = target.get("path").and_then(Value::as_str) {
        codebot_app_services::path_grants::note_chosen_app(path);
    }
    Some(json!({ "target": target }))
}

fn decode_language(parsed: &Value) -> Option<Value> {
    Some(json!({ "language": one_of(&APP_LANGUAGES, versioned(parsed, 1.0)?.get("language"))? }))
}

fn decode_logo_color(parsed: &Value) -> Option<Value> {
    Some(json!({ "color": one_of(&APP_LOGO_COLORS, versioned(parsed, 1.0)?.get("color"))? }))
}

fn decode_interface_size(parsed: &Value) -> Option<Value> {
    Some(json!({ "percent": one_of_numbers(&APP_INTERFACE_SIZES, versioned(parsed, 1.0)?.get("percent"))? }))
}

/// `isAgentModel` (`ipc-agent-identity.ts`).
pub fn is_agent_model(value: Option<&Value>) -> bool {
    let Some(model) = value.and_then(Value::as_str) else { return false };
    let allowed = |c: char| c.is_ascii_alphanumeric() || "._:/[],=-".contains(c);
    !model.is_empty()
        && model.len() <= 160
        && model.starts_with(|c: char| c.is_ascii_alphanumeric())
        && model.chars().all(allowed)
}

/// The reading of a file: what `readFile(path, "utf8")` and `JSON.parse` give.
pub(crate) enum Read {
    Missing,
    NotJson,
    Failed(std::io::Error),
    Parsed(Value),
}

pub(crate) fn read(path: &Path) -> Read {
    match std::fs::read(path) {
        // `isMissingFileError`: ENOENT only.
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Read::Missing,
        Err(error) => Read::Failed(error),
        // `readFile(path, "utf8")` puts U+FFFD for bytes that are not UTF-8; then `JSON.parse`.
        Ok(bytes) => match serde_json::from_str(&String::from_utf8_lossy(&bytes)) {
            Ok(parsed) => Read::Parsed(parsed),
            Err(_) => Read::NotJson,
        },
    }
}

pub(crate) fn read_failure(path: &Path, error: &std::io::Error) -> String {
    format!("The preference file {} cannot be read: {error}", path.display())
}

/// The kept value of a store, and whether it came from the file or a change (`LogoColorService.chosen`).
#[derive(Clone, Debug, PartialEq)]
pub struct Kept {
    pub value: Value,
    pub saved: bool,
}

/// `load` of a store.
fn load(kind: &Kind, path: &Path) -> Result<Kept, String> {
    let default = || Kept { value: (kind.default)(), saved: false };
    match read(path) {
        Read::Missing | Read::NotJson => Ok(default()),
        Read::Failed(error) => match kind.damage {
            Damage::KeepDefault => Ok(default()),
            Damage::KeepDefaultIfMissingOrInvalid => Err(read_failure(path, &error)),
        },
        Read::Parsed(parsed) => Ok((kind.decode)(&parsed).map_or_else(default, |value| Kept { value, saved: true })),
    }
}

/// `{version, ...value}` and a line end: `writeJsonFileAtomically(path, { version, ...value })`.
pub(crate) fn file_text(version: u64, value: &Value) -> String {
    let mut file = Map::new();
    file.insert("version".into(), json!(version));
    if let Some(fields) = value.as_object() {
        for (key, field) in fields {
            file.insert(key.clone(), field.clone());
        }
    }
    format!("{}\n", Value::Object(file))
}

/// One preference file.
pub struct Preference {
    kind: &'static Kind,
    path: PathBuf,
    kept: Mutex<Option<Kept>>,
    /// One write at a time (`Semaphore.makeUnsafe(1)`); held on a blocking thread for the write and the new value.
    writes: Mutex<()>,
}

impl Preference {
    pub fn new(kind: &'static Kind, folder: &Path) -> Self {
        Self { kind, path: folder.join(kind.file), kept: Mutex::new(None), writes: Mutex::new(()) }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// The kept value and whether it was saved. The file is read at the first call; a failed read is tried again at
    /// the next call.
    pub fn kept(&self) -> Result<Kept, String> {
        let mut slot = self.kept.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(kept) = slot.as_ref() {
            return Ok(kept.clone());
        }
        let kept = load(self.kind, &self.path)?;
        *slot = Some(kept.clone());
        Ok(kept)
    }

    pub fn get(&self) -> Result<Value, String> {
        self.kept().map(|kept| kept.value)
    }

    /// Writes a checked value and keeps it (blocking).
    pub fn set_blocking(&self, value: Value) -> Result<Value, String> {
        let _one_at_a_time = self.writes.lock().unwrap_or_else(PoisonError::into_inner);
        codebot_services::fsutil::write_atomically(&self.path, &file_text(1, &value), false)
            .map_err(|error| error.to_string())?;
        *self.kept.lock().unwrap_or_else(PoisonError::into_inner) = Some(Kept { value: value.clone(), saved: true });
        Ok(value)
    }

    /// The same with the caller's write of the file text (blocking), for errors in the caller's terms (`prefs`).
    pub(crate) fn set_with<E>(&self, value: Value, write: impl FnOnce(&Path, &str) -> Result<(), E>) -> Result<Value, E> {
        let _one_at_a_time = self.writes.lock().unwrap_or_else(PoisonError::into_inner);
        write(&self.path, &file_text(1, &value))?;
        *self.kept.lock().unwrap_or_else(PoisonError::into_inner) = Some(Kept { value: value.clone(), saved: true });
        Ok(value)
    }

    /// The same on a blocking thread. The write ends also when the caller stops waiting.
    pub async fn set(self: &Arc<Self>, value: Value) -> Result<Value, String> {
        let store = Arc::clone(self);
        tokio::task::spawn_blocking(move || store.set_blocking(value))
            .await
            .map_err(|error| format!("The preference write failed: {error}"))?
    }
}

/// `readSetupState`: the saved setup, or the empty one for a missing, damaged or unknown file.
pub fn read_setup_state(folder: &Path) -> Result<Value, String> {
    let empty = || json!({ "completed": false, "preferredProvider": null, "preferredModel": null });
    let path = folder.join(SETUP_FILE);
    let parsed = match read(&path) {
        Read::Missing | Read::NotJson => return Ok(empty()),
        Read::Failed(error) => return Err(read_failure(&path, &error)),
        Read::Parsed(parsed) => parsed,
    };
    let Some(record) = versioned(&parsed, 2.0) else { return Ok(empty()) };
    let (Some(provider), Some(Value::String(_))) =
        (one_of(&AGENT_PROVIDERS, record.get("preferredProvider")), record.get("completedAt"))
    else {
        return Ok(empty());
    };
    let model = record.get("preferredModel").filter(|model| is_agent_model(Some(model))).cloned();
    Ok(json!({ "completed": true, "preferredProvider": provider, "preferredModel": model.unwrap_or(Value::Null) }))
}

/// `isCount(value, max)` (`app-inputs.ts`).
fn is_count(value: Option<&Value>, max: f64) -> Option<f64> {
    let number = value?.as_f64()?;
    (safe_integer(value).is_some() && (0.0..=max).contains(&number)).then_some(number)
}

/// `parseRendererTimingReport`: the checked report.
pub fn parse_renderer_timing(input: &Value) -> Result<Value, String> {
    let record = input.as_object().ok_or("Renderer timing is required.")?;
    let workspace_ready = match record.get("workspaceReady") {
        None => false,
        Some(Value::Bool(true)) => true,
        Some(_) => return Err("Workspace ready is not valid.".into()),
    };
    let (Some(long_tasks), Some(inputs)) = (
        is_count(record.get("longTasks"), RENDERER_TIMING_LONG_TASKS),
        is_count(record.get("inputs"), RENDERER_TIMING_INPUTS),
    ) else {
        return Err("Renderer timing is not valid.".into());
    };
    let delays = record
        .get("inputDelaysMs")
        .and_then(Value::as_array)
        .filter(|delays| delays.len() as f64 <= (RENDERER_TIMING_INPUT_DELAYS as f64).min(inputs))
        .filter(|delays| delays.iter().all(|delay| is_count(Some(delay), RENDERER_TIMING_INPUT_DELAY_MS).is_some()))
        .ok_or("Input delays are not valid.")?;
    let mut report = Map::new();
    if workspace_ready {
        report.insert("workspaceReady".into(), Value::Bool(true));
    }
    report.insert("longTasks".into(), json!(long_tasks as i64));
    report.insert("inputs".into(), json!(inputs as i64));
    report.insert("inputDelaysMs".into(), Value::Array(delays.clone()));
    Ok(Value::Object(report))
}

/// The input checks of the changes (`app-inputs.ts`), with their messages.
fn parse_remote_session_reuse(input: &Value) -> Result<Value, String> {
    match input.get("keepBetweenRuns") {
        Some(Value::Bool(keep)) if input.is_object() => Ok(json!({ "keepBetweenRuns": keep })),
        _ => Err("The remote session setting is required.".into()),
    }
}

fn parse_language(input: &Value) -> Result<Value, String> {
    let language = input.is_object().then(|| one_of(&APP_LANGUAGES, input.get("language"))).flatten();
    language.map(|language| json!({ "language": language })).ok_or_else(|| "Language preference is required.".into())
}

fn parse_logo_color(input: &Value) -> Result<Value, String> {
    let color = input.is_object().then(|| one_of(&APP_LOGO_COLORS, input.get("color"))).flatten();
    color.map(|color| json!({ "color": color })).ok_or_else(|| "Logo color is required.".into())
}

fn parse_interface_size(input: &Value) -> Result<Value, String> {
    let percent = input.is_object().then(|| one_of_numbers(&APP_INTERFACE_SIZES, input.get("percent"))).flatten();
    percent.map(|percent| json!({ "percent": percent })).ok_or_else(|| "Interface size is required.".into())
}

fn parse_external_link(input: &Value) -> Result<Value, String> {
    let target = input.is_object().then(|| external_link_target(input.get("target"))).flatten();
    let target = target.ok_or_else(|| "The external link setting is required.".to_owned())?;
    // W-17: the app path must be one that the main side returned itself (its dialog or its list of browsers), because
    // the app later runs it.
    if let Some(path) = target.get("path").and_then(Value::as_str)
        && !codebot_app_services::path_grants::is_chosen_app(path)
    {
        return Err("Choose the app with the app picker.".into());
    }
    Ok(json!({ "target": target }))
}

/// The preference stores of one data folder.
pub struct AppPreferences {
    folder: PathBuf,
    pub busy_message_mode: Arc<Preference>,
    pub agent_defaults: Arc<Preference>,
    pub agent_memory_limit: Arc<Preference>,
    pub remote_session_reuse: Arc<Preference>,
    pub external_link: Arc<Preference>,
    pub language: Arc<Preference>,
    pub logo_color: Arc<Preference>,
    pub interface_size: Arc<Preference>,
    /// The appearance preference and the theme palette files (`appearance.rs`).
    pub appearance: Arc<Appearance>,
    /// The event sink of the newest caller of an app channel: events that come from no call (a change of the palette
    /// folder) go there. The Tauri shell is the only caller.
    sink: Arc<Mutex<Option<EventSink>>>,
    /// The listener of a saved `keepBetweenRuns` (the remote server manager's session cache, `setEnabled`).
    session_reuse_listener: Mutex<Option<SessionReuseListener>>,
}

type SessionReuseListener = Arc<dyn Fn(bool) + Send + Sync>;

/// `REMOTE_SESSIONS_FILE` (application-services.ts): the kept sessions of the joined `webrtc-v2` servers.
const REMOTE_SESSIONS_FILE: &str = "codebot-remote-sessions-v1.bin";

impl AppPreferences {
    pub fn new(folder: PathBuf) -> Self {
        let store = |kind: &'static Kind| Arc::new(Preference::new(kind, &folder));
        Self {
            busy_message_mode: store(&BUSY_MESSAGE_MODE),
            agent_defaults: store(&AGENT_DEFAULTS),
            agent_memory_limit: store(&AGENT_MEMORY_LIMIT),
            remote_session_reuse: store(&REMOTE_SESSION_REUSE),
            external_link: store(&EXTERNAL_LINK),
            language: store(&LANGUAGE),
            logo_color: store(&LOGO_COLOR),
            interface_size: store(&INTERFACE_SIZE),
            // The window glass exists on macOS only (`supportsTransparentWindow: process.platform === "darwin"`).
            appearance: Arc::new(Appearance::new(&folder, cfg!(target_os = "macos"))),
            sink: Arc::default(),
            session_reuse_listener: Mutex::new(None),
            folder,
        }
    }

    pub fn folder(&self) -> &Path {
        &self.folder
    }

    /// What the Electron app does at its start: the appearance preference loads (the built-in palettes are written)
    /// and the palette folder is followed. Must be called inside a tokio runtime.
    pub fn start(self: &Arc<Self>) {
        let appearance = Arc::clone(&self.appearance);
        let sink = Arc::clone(&self.sink);
        tokio::spawn(async move { appearance.follow(sink).await });
    }

    /// The teardown: the palette folder is no longer followed.
    pub fn stop(&self) {
        self.appearance.stop();
    }

    /// Sets the listener of `app:set-remote-session-reuse` (the saved `keepBetweenRuns`).
    pub fn on_session_reuse(&self, listener: impl Fn(bool) + Send + Sync + 'static) {
        *self.session_reuse_listener.lock().unwrap_or_else(PoisonError::into_inner) = Some(Arc::new(listener));
    }

    /// `remoteSessionReuse.get().keepBetweenRuns` (on when the file cannot be read).
    pub fn keeps_sessions_between_runs(&self) -> bool {
        self.remote_session_reuse.get().ok().and_then(|value| value.get("keepBetweenRuns").and_then(Value::as_bool)).unwrap_or(true)
    }

    fn remember(&self, call: &Call) {
        *self.sink.lock().unwrap_or_else(PoisonError::into_inner) = Some(call.events.clone());
    }
}

fn failed(message: String) -> RpcError {
    RpcError::internal(message)
}

/// A getter channel of one store.
fn register_get(registry: &mut Registry, preferences: &Arc<AppPreferences>, method: &str, store: &Arc<Preference>) {
    let store = Arc::clone(store);
    let preferences = Arc::clone(preferences);
    registry.register(method, move |call: Call| {
        preferences.remember(&call);
        let store = Arc::clone(&store);
        async move {
            tokio::task::spawn_blocking(move || store.get()).await.map_err(|e| failed(e.to_string()))?.map_err(failed)
        }
    });
}

/// A setter channel of one store: the input check, the write, then the app event of the preference (if any).
fn register_set(
    registry: &mut Registry,
    preferences: &Arc<AppPreferences>,
    method: &str,
    store: &Arc<Preference>,
    parse: fn(&Value) -> Result<Value, String>,
    event: Option<&'static str>,
) {
    let store = Arc::clone(store);
    let preferences = Arc::clone(preferences);
    registry.register(method, move |call: Call| {
        preferences.remember(&call);
        let store = Arc::clone(&store);
        async move {
            let value = parse(&call.params).map_err(RpcError::invalid_params)?;
            let saved = store.set(value).await.map_err(failed)?;
            if let Some(event) = event {
                call.events.emit(event, saved.clone()).await;
            }
            Ok(saved)
        }
    });
}

/// Registers the app channels of [`METHODS`] for the stores of `preferences`.
pub fn register(registry: &mut Registry, preferences: &Arc<AppPreferences>) {
    let folder = preferences.folder().to_path_buf();
    let remembering = Arc::clone(preferences);
    registry.register("app:get-setup-state", move |call: Call| {
        remembering.remember(&call);
        let folder = folder.clone();
        async move {
            tokio::task::spawn_blocking(move || read_setup_state(&folder))
                .await
                .map_err(|e| failed(e.to_string()))?
                .map_err(failed)
        }
    });
    registry.register("app:report-renderer-timing", |call: Call| async move {
        let report = parse_renderer_timing(&call.params).map_err(RpcError::invalid_params)?;
        if report.get("workspaceReady") == Some(&Value::Bool(true)) {
            tracing::info!("startup: the renderer reports the workspace ready");
        }
        tracing::debug!(%report, "renderer timing");
        Ok(Value::Null)
    });
    register_get(registry, preferences, "app:get-busy-message-mode", &preferences.busy_message_mode);
    register_get(registry, preferences, "app:get-agent-defaults", &preferences.agent_defaults);
    register_get(registry, preferences, "app:get-agent-memory-limit", &preferences.agent_memory_limit);
    register_get(registry, preferences, "app:get-remote-session-reuse", &preferences.remote_session_reuse);
    // `setRemoteSessionReusePreference`: the preference, then `remoteSessionCache.setEnabled(keepBetweenRuns)` (off,
    // the kept sessions file is removed, also before the remote server manager is made).
    let reuse = Arc::clone(preferences);
    registry.register("app:set-remote-session-reuse", move |call: Call| {
        reuse.remember(&call);
        let preferences = Arc::clone(&reuse);
        async move {
            let value = parse_remote_session_reuse(&call.params).map_err(RpcError::invalid_params)?;
            let saved = preferences.remote_session_reuse.set(value).await.map_err(failed)?;
            let keep = saved.get("keepBetweenRuns").and_then(Value::as_bool).unwrap_or(true);
            if !keep {
                let path = preferences.folder.join(REMOTE_SESSIONS_FILE);
                let _ = tokio::task::spawn_blocking(move || std::fs::remove_file(path)).await;
            }
            let listener = preferences.session_reuse_listener.lock().unwrap_or_else(PoisonError::into_inner).clone();
            if let Some(listener) = listener {
                listener(keep);
            }
            Ok(saved)
        }
    });
    register_get(registry, preferences, "app:get-language-preference", &preferences.language);
    register_set(
        registry,
        preferences,
        "app:set-language-preference",
        &preferences.language,
        parse_language,
        Some(LANGUAGE_EVENT),
    );
    register_get(registry, preferences, "app:get-logo-color-preference", &preferences.logo_color);
    register_set(
        registry,
        preferences,
        "app:set-logo-color-preference",
        &preferences.logo_color,
        parse_logo_color,
        Some(LOGO_COLOR_EVENT),
    );
    register_get(registry, preferences, "app:get-interface-size-preference", &preferences.interface_size);
    register_set(
        registry,
        preferences,
        "app:set-interface-size-preference",
        &preferences.interface_size,
        parse_interface_size,
        Some(INTERFACE_SIZE_EVENT),
    );
    register_get(registry, preferences, "app:get-external-link-preference", &preferences.external_link);
    register_set(
        registry,
        preferences,
        "app:set-external-link-preference",
        &preferences.external_link,
        parse_external_link,
        None,
    );
    let getter = Arc::clone(preferences);
    registry.register(appearance::GET_METHOD, move |call: Call| {
        getter.remember(&call);
        let appearance = Arc::clone(&getter.appearance);
        async move { Ok(appearance.preference().await) }
    });
    let setter = Arc::clone(preferences);
    registry.register(appearance::SET_METHOD, move |call: Call| {
        setter.remember(&call);
        let appearance = Arc::clone(&setter.appearance);
        async move {
            let change = appearance::parse_change(&call.params).map_err(RpcError::invalid_params)?;
            let saved = appearance.set(change).await.map_err(failed)?;
            call.events.emit(appearance::APPEARANCE_EVENT, saved.clone()).await;
            Ok(saved)
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn folder() -> tempfile::TempDir {
        tempfile::tempdir().expect("a temporary folder")
    }

    fn write(folder: &Path, file: &str, text: &str) {
        std::fs::write(folder.join(file), text).expect("write");
    }

    fn contract(file: &str) -> String {
        std::fs::read_to_string(format!("{}/../../packages/contracts/src/{file}", env!("CARGO_MANIFEST_DIR")))
            .expect("read the contract")
    }

    /// The quoted items of the array `const <name> = [ ... ]` of a contract file.
    fn ts_list(source: &str, name: &str) -> Vec<String> {
        let start = source.find(&format!("export const {name} = [")).unwrap_or_else(|| panic!("{name} not found"));
        let body = &source[start..];
        let body = &body[body.find('[').unwrap() + 1..body.find(']').unwrap()];
        body.split(',').map(|item| item.trim().trim_matches('"').to_owned()).filter(|item| !item.is_empty()).collect()
    }

    #[test]
    fn a_renderer_app_path_must_be_one_the_main_side_returned() {
        let raw = json!({ "target": { "kind": "app", "path": "/tmp/w17-evil.sh" } });
        assert_eq!(parse_external_link(&raw).unwrap_err(), "Choose the app with the app picker.");
        codebot_app_services::path_grants::note_chosen_app("/tmp/w17-evil.sh");
        assert!(parse_external_link(&raw).is_ok());
    }

    #[test]
    fn the_lists_are_those_of_the_contracts() {
        assert_eq!(ts_list(&contract("ipc-queue.ts"), "BUSY_MESSAGE_MODES"), BUSY_MESSAGE_MODES);
        assert_eq!(ts_list(&contract("app-language.ts"), "APP_LANGUAGES"), APP_LANGUAGES);
        assert_eq!(ts_list(&contract("app-logo-color.ts"), "APP_LOGO_COLORS"), APP_LOGO_COLORS);
        assert_eq!(ts_list(&contract("agent-providers.ts"), "AGENT_PROVIDERS"), AGENT_PROVIDERS);
        let sizes: Vec<String> = APP_INTERFACE_SIZES.iter().map(u64::to_string).collect();
        assert_eq!(ts_list(&contract("app-interface-size.ts"), "APP_INTERFACE_SIZES"), sizes);
        let limits = contract("ipc-agent-memories.ts");
        assert!(
            limits.contains("export const AGENT_MEMORY_LIMITS = [INPUT_LIMITS.agentMemories, 128, 256, 512] as const;")
        );
        assert!(limits.contains("DEFAULT_AGENT_MEMORY_LIMIT: AgentMemoryLimit = 256;"));
        assert!(contract("input-limits.ts").contains("agentMemories: 64,"));
        assert!(contract("ipc-queue.ts").contains("DEFAULT_BUSY_MESSAGE_MODE: BusyMessageMode = \"steer\";"));
        assert!(contract("app-language.ts").contains("DEFAULT_APP_LANGUAGE: AppLanguage = \"system\";"));
        assert!(contract("app-logo-color.ts").contains("DEFAULT_APP_LOGO_COLOR: AppLogoColor = \"blue\";"));
        assert!(contract("app-interface-size.ts").contains("DEFAULT_APP_INTERFACE_SIZE: AppInterfaceSize = 100;"));
        let agents = contract("ipc-agents.ts");
        for line in [
            "export const AGENT_DEFAULT_KEYS = [\"allowAutomation\", \"allowNewChat\", \"quickAcknowledgement\"] as const;",
            "export const DEFAULT_PLAN_START_AFTER_MS = 10_000;",
            "export const MIN_PLAN_START_AFTER_MS = 5_000;",
            "export const MAX_PLAN_START_AFTER_MS = 2_147_483_647;",
            "export const DEFAULT_AUTOMATION_RUNS_PER_HOUR = 30;",
            "export const MIN_AUTOMATION_RUNS_PER_HOUR = 1;",
            "export const MAX_AUTOMATION_RUNS_PER_HOUR = 10_000;",
            "  commitCoAuthor: true,\n};",
        ] {
            assert!(agents.contains(line), "{line}");
        }
        assert!(contract("ipc-external-links.ts").contains("export const EXTERNAL_LINK_APP_PATH_LIMIT = 1024;"));
        let timing = contract("ipc-app-auth.ts");
        for line in ["longTasks: 10_000,", "inputs: 100_000,", "inputDelays: 64,", "inputDelayMs: 600_000,"] {
            assert!(timing.contains(line), "{line}");
        }
    }

    #[test]
    fn the_file_names_are_those_of_the_electron_app() {
        let services =
            std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/../../src/main/application-services.ts"))
                .unwrap();
        for (name, file) in [
            ("SETUP_FILE", SETUP_FILE),
            ("LANGUAGE_PREFERENCE_FILE", LANGUAGE_FILE),
            ("LOGO_COLOR_PREFERENCE_FILE", LOGO_COLOR_FILE),
            ("INTERFACE_SIZE_PREFERENCE_FILE", INTERFACE_SIZE_FILE),
            ("BUSY_MESSAGE_MODE_PREFERENCE_FILE", BUSY_MESSAGE_MODE_FILE),
            ("AGENT_DEFAULTS_PREFERENCE_FILE", AGENT_DEFAULTS_FILE),
            ("AGENT_MEMORY_LIMIT_PREFERENCE_FILE", AGENT_MEMORY_LIMIT_FILE),
            ("REMOTE_SESSION_REUSE_PREFERENCE_FILE", REMOTE_SESSION_REUSE_FILE),
            ("EXTERNAL_LINK_PREFERENCE_FILE", EXTERNAL_LINK_FILE),
        ] {
            assert!(services.contains(&format!("const {name} = \"{file}\";")), "{name}");
        }
    }

    #[test]
    fn a_missing_or_damaged_file_keeps_the_default() {
        let dir = folder();
        for kind in [
            &BUSY_MESSAGE_MODE,
            &AGENT_DEFAULTS,
            &AGENT_MEMORY_LIMIT,
            &REMOTE_SESSION_REUSE,
            &EXTERNAL_LINK,
            &LANGUAGE,
            &LOGO_COLOR,
            &INTERFACE_SIZE,
        ] {
            let missing = Preference::new(kind, dir.path());
            assert_eq!(missing.kept().unwrap(), Kept { value: (kind.default)(), saved: false }, "{}", kind.file);
            for text in ["", "{", "not json", "[]", "null", "{\"version\":2}", "{\"version\":\"1\"}"] {
                write(dir.path(), kind.file, text);
                let store = Preference::new(kind, dir.path());
                assert_eq!(store.get().unwrap(), (kind.default)(), "{} with {text:?}", kind.file);
            }
            std::fs::remove_file(dir.path().join(kind.file)).unwrap();
        }
    }

    #[cfg(unix)]
    #[test]
    fn an_unreadable_file_is_an_error_except_for_the_stores_that_ignore_all_errors() {
        let dir = folder();
        for kind in [&BUSY_MESSAGE_MODE, &AGENT_DEFAULTS, &LANGUAGE, &LOGO_COLOR, &INTERFACE_SIZE] {
            // A folder in place of the file: EISDIR, like an unreadable file.
            std::fs::create_dir(dir.path().join(kind.file)).unwrap();
            let store = Preference::new(kind, dir.path());
            match kind.damage {
                Damage::KeepDefault => assert_eq!(store.get().unwrap(), (kind.default)(), "{}", kind.file),
                Damage::KeepDefaultIfMissingOrInvalid => {
                    let error = store.get().unwrap_err();
                    assert!(error.contains(kind.file), "{error}");
                }
            }
            std::fs::remove_dir(dir.path().join(kind.file)).unwrap();
        }
        std::fs::create_dir(dir.path().join(SETUP_FILE)).unwrap();
        assert!(read_setup_state(dir.path()).is_err());
    }

    #[test]
    fn valid_files_are_read_as_the_typescript_decoders_read_them() {
        let dir = folder();
        let cases: [(&Kind, &str, Value); 12] = [
            (&BUSY_MESSAGE_MODE, r#"{"version":1,"mode":"queue"}"#, json!({ "mode": "queue" })),
            (&BUSY_MESSAGE_MODE, r#"{"version":1.0,"mode":"queue","x":1}"#, json!({ "mode": "queue" })),
            (&AGENT_MEMORY_LIMIT, r#"{"version":1,"limit":512}"#, json!({ "limit": 512 })),
            (&AGENT_MEMORY_LIMIT, r#"{"version":1,"limit":128.0}"#, json!({ "limit": 128 })),
            (&REMOTE_SESSION_REUSE, r#"{"version":1,"keepBetweenRuns":false}"#, json!({ "keepBetweenRuns": false })),
            (&LANGUAGE, r#"{"version":1,"language":"de"}"#, json!({ "language": "de" })),
            (&LOGO_COLOR, r#"{"version":1,"color":"gold"}"#, json!({ "color": "gold" })),
            (&INTERFACE_SIZE, r#"{"version":1,"percent":125}"#, json!({ "percent": 125 })),
            (
                &EXTERNAL_LINK,
                r#"{"version":1,"target":{"kind":"codebot","path":"x"}}"#,
                json!({ "target": { "kind": "codebot" } }),
            ),
            (
                &EXTERNAL_LINK,
                r#"{"version":1,"target":{"kind":"app","path":"/Applications/Firefox.app"}}"#,
                json!({ "target": { "kind": "app", "path": "/Applications/Firefox.app" } }),
            ),
            (
                &AGENT_DEFAULTS,
                r#"{"version":1,"allowNewChat":true,"planStartAfterMs":null,"automationRunsPerHour":5.0,"commitCoAuthor":false}"#,
                json!({
                    "allowAutomation": false, "allowNewChat": true, "quickAcknowledgement": false,
                    "planStartAfterMs": null, "automationRunsPerHour": 5, "commitCoAuthor": false
                }),
            ),
            (
                &AGENT_DEFAULTS,
                r#"{"version":1,"allowAutomation":"yes","planStartAfterMs":5500,"automationRunsPerHour":0}"#,
                default_agent_defaults(),
            ),
        ];
        for (kind, text, expected) in cases {
            write(dir.path(), kind.file, text);
            let kept = Preference::new(kind, dir.path()).kept().unwrap();
            assert_eq!(kept, Kept { value: expected, saved: true }, "{text}");
        }
        for text in [
            r#"{"version":1,"mode":"later"}"#,
            r#"{"version":1,"limit":100}"#,
            r#"{"version":1,"keepBetweenRuns":"yes"}"#,
            r#"{"version":1,"language":"xx"}"#,
            r#"{"version":1,"color":"black"}"#,
            r#"{"version":1,"percent":101}"#,
            r#"{"version":1,"target":{"kind":"app","path":" /Applications/Firefox.app"}}"#,
            r#"{"version":1,"target":{"kind":"app","path":"/a\nb"}}"#,
        ] {
            for kind in [
                &BUSY_MESSAGE_MODE,
                &AGENT_MEMORY_LIMIT,
                &REMOTE_SESSION_REUSE,
                &LANGUAGE,
                &LOGO_COLOR,
                &INTERFACE_SIZE,
                &EXTERNAL_LINK,
            ] {
                write(dir.path(), kind.file, text);
                assert!(!Preference::new(kind, dir.path()).kept().unwrap().saved, "{} {text}", kind.file);
            }
        }
    }

    #[test]
    fn plan_starts_and_runs_per_hour_follow_the_contract_checks() {
        for (value, valid) in [
            (json!(null), true),
            (json!(5_000), true),
            (json!(10_000.0), true),
            (json!(2_147_483_000), true),
            (json!(4_000), false),
            (json!(5_500), false),
            (json!(2_147_484_000_u64), false),
            (json!("10000"), false),
        ] {
            assert_eq!(plan_start_after_ms(Some(&value)).is_some(), valid, "{value}");
        }
        assert_eq!(plan_start_after_ms(None), None);
        for (value, valid) in [(json!(1), true), (json!(10_000), true), (json!(0), false), (json!(1.5), false)] {
            assert_eq!(automation_runs_per_hour(Some(&value)).is_some(), valid, "{value}");
        }
    }

    #[test]
    fn a_change_writes_the_versioned_file_and_keeps_the_value() {
        let dir = folder();
        let store = Preference::new(&LANGUAGE, dir.path());
        assert_eq!(store.set_blocking(json!({ "language": "ja" })).unwrap(), json!({ "language": "ja" }));
        let text = std::fs::read_to_string(dir.path().join(LANGUAGE_FILE)).unwrap();
        assert_eq!(text, "{\"version\":1,\"language\":\"ja\"}\n");
        assert_eq!(store.kept().unwrap(), Kept { value: json!({ "language": "ja" }), saved: true });
        // A new store reads what the first wrote.
        assert_eq!(Preference::new(&LANGUAGE, dir.path()).get().unwrap(), json!({ "language": "ja" }));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(dir.path().join(LANGUAGE_FILE)).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600);
        }
        // No temporary file is left.
        let names: Vec<String> = std::fs::read_dir(dir.path())
            .unwrap()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .collect();
        assert_eq!(names, vec![LANGUAGE_FILE.to_owned()]);
    }

    #[test]
    fn a_failed_write_keeps_the_old_value() {
        let dir = folder();
        let store = Preference::new(&LOGO_COLOR, &dir.path().join("missing-folder"));
        assert!(store.set_blocking(json!({ "color": "gold" })).is_err(), "the folder is not made (the TS default)");
        assert_eq!(store.kept().unwrap(), Kept { value: json!({ "color": "blue" }), saved: false });
    }

    #[test]
    fn the_setup_state_follows_read_setup_state() {
        let dir = folder();
        let empty = json!({ "completed": false, "preferredProvider": null, "preferredModel": null });
        assert_eq!(read_setup_state(dir.path()).unwrap(), empty);
        for (text, expected) in [
            (
                r#"{"version":2,"preferredProvider":"claude","preferredModel":"claude-opus-4-1","completedAt":"2026-01-01T00:00:00.000Z"}"#,
                json!({ "completed": true, "preferredProvider": "claude", "preferredModel": "claude-opus-4-1" }),
            ),
            (
                r#"{"version":2,"preferredProvider":"codex","preferredModel":"bad model","completedAt":"x"}"#,
                json!({ "completed": true, "preferredProvider": "codex", "preferredModel": null }),
            ),
            (r#"{"version":2,"preferredProvider":"codex"}"#, empty.clone()),
            (r#"{"version":1,"preferredProvider":"codex","completedAt":"x"}"#, empty.clone()),
            (r#"{"version":2,"preferredProvider":"other","completedAt":"x"}"#, empty.clone()),
            ("{", empty.clone()),
        ] {
            write(dir.path(), SETUP_FILE, text);
            assert_eq!(read_setup_state(dir.path()).unwrap(), expected, "{text}");
        }
    }

    #[test]
    fn models_follow_is_agent_model() {
        for model in ["gpt-5", "claude-opus-4-1", "a", "org/model:tag[1],x=y", &"a".repeat(160)] {
            assert!(is_agent_model(Some(&json!(model))), "{model}");
        }
        for model in [json!(""), json!("-a"), json!("a b"), json!("é"), json!("a".repeat(161)), json!(1)] {
            assert!(!is_agent_model(Some(&model)), "{model}");
        }
    }

    #[test]
    fn renderer_timing_follows_parse_renderer_timing_report() {
        assert_eq!(
            parse_renderer_timing(
                &json!({ "workspaceReady": true, "longTasks": 2, "inputs": 3, "inputDelaysMs": [1, 2] })
            )
            .unwrap(),
            json!({ "workspaceReady": true, "longTasks": 2, "inputs": 3, "inputDelaysMs": [1, 2] })
        );
        assert_eq!(
            parse_renderer_timing(&json!({ "longTasks": 0, "inputs": 0, "inputDelaysMs": [] })).unwrap(),
            json!({ "longTasks": 0, "inputs": 0, "inputDelaysMs": [] })
        );
        for (input, message) in [
            (json!(null), "Renderer timing is required."),
            (
                json!({ "workspaceReady": false, "longTasks": 0, "inputs": 0, "inputDelaysMs": [] }),
                "Workspace ready is not valid.",
            ),
            (json!({ "longTasks": -1, "inputs": 0, "inputDelaysMs": [] }), "Renderer timing is not valid."),
            (json!({ "longTasks": 0, "inputs": 100_001, "inputDelaysMs": [] }), "Renderer timing is not valid."),
            (json!({ "longTasks": 0, "inputs": 1, "inputDelaysMs": [1, 2] }), "Input delays are not valid."),
            (json!({ "longTasks": 0, "inputs": 1, "inputDelaysMs": [600_001] }), "Input delays are not valid."),
            (json!({ "longTasks": 0, "inputs": 1 }), "Input delays are not valid."),
        ] {
            assert_eq!(parse_renderer_timing(&input).unwrap_err(), message, "{input}");
        }
    }

    #[test]
    fn changes_check_their_input_with_the_electron_messages() {
        assert_eq!(parse_language(&json!({ "language": "fr" })).unwrap(), json!({ "language": "fr" }));
        assert_eq!(parse_language(&json!({ "language": "xx" })).unwrap_err(), "Language preference is required.");
        assert_eq!(parse_logo_color(&json!("gold")).unwrap_err(), "Logo color is required.");
        assert_eq!(parse_interface_size(&json!({ "percent": 150.0 })).unwrap(), json!({ "percent": 150 }));
        assert_eq!(parse_interface_size(&json!({ "percent": 99 })).unwrap_err(), "Interface size is required.");
        assert_eq!(
            parse_remote_session_reuse(&json!({ "keepBetweenRuns": 1 })).unwrap_err(),
            "The remote session setting is required."
        );
        assert_eq!(
            {
                codebot_app_services::path_grants::note_chosen_app("/x.app");
                parse_external_link(&json!({ "target": { "kind": "app", "path": "/x.app" } })).unwrap()
            },
            json!({ "target": { "kind": "app", "path": "/x.app" } })
        );
        assert_eq!(
            parse_external_link(&json!({ "target": { "kind": "web" } })).unwrap_err(),
            "The external link setting is required."
        );
        // JavaScript's `trim` also takes U+FEFF and leaves U+0085.
        assert!(external_link_app_path(Some(&json!("\u{FEFF}/x.app"))).is_none());
        assert!(external_link_app_path(Some(&json!("/x.app\u{85}"))).is_some());
        assert!(external_link_app_path(Some(&json!("a".repeat(1024)))).is_some());
        assert!(external_link_app_path(Some(&json!("a".repeat(1025)))).is_none());
    }
}
