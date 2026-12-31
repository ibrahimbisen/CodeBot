//! Port of `src/backend/opencode-usage.ts`: the OpenCode Go usage read (`account/rateLimits/read` of the built-in
//! OpenCode provider), the saved key lookups in OpenCode's `auth.json` and `opencode.db`, the provider key check and
//! the refusal status of a session. The reads of OpenCode's files are blocking (run them on a blocking thread).
//!
//! Checked against `tests/fixtures/opencode-usage.cases.json` (recorder `tests/ts/record-opencode-usage.ts`).
//! Difference that stays: `path.join`/`path.resolve` fold `..` in the data folder; here the parts are only joined.
use crate::kimi::{Env, FETCH_FAILED, FETCH_TERMINATED, FETCH_TIMED_OUT, HttpReply, response_json};
use rusqlite::{Connection, OpenFlags, OptionalExtension, types::Value as SqlValue};
use serde_json::{Map, Value, json};
use std::path::{Path, PathBuf};
use std::time::Duration;

pub const OPENCODE_GO_USAGE_URL: &str = "https://opencode.ai/zen/go/v1/usage";
const USAGE_TIMEOUT: Duration = Duration::from_millis(10_000);
const ROLLING_WINDOW_MINS: f64 = 300.0;
const WEEKLY_WINDOW_MINS: f64 = 10_080.0;
const MONTHLY_WINDOW_MINS: f64 = 43_200.0;
const OPENCODE_CONSOLE_URL: &str = "https://opencode.ai/console";
const DB_BUSY_TIMEOUT: Duration = Duration::from_millis(100);

/// `fetch(OPENCODE_GO_USAGE_URL, { headers: { Authorization: "Bearer …" } })` with a 10 s limit. The body is read
/// only for a 2xx status. `Err` is the failure text.
pub trait GoUsageHttp: Send + Sync {
    fn get(&self, url: &str, bearer: &str, timeout: Duration) -> Result<HttpReply, String>;
}

/// [`GoUsageHttp`] over the network (redirects are followed, as `fetch` does).
#[derive(Debug, Default, Clone, Copy)]
pub struct FetchGoUsage;

impl GoUsageHttp for FetchGoUsage {
    fn get(&self, url: &str, bearer: &str, timeout: Duration) -> Result<HttpReply, String> {
        let config = ureq::Agent::config_builder()
            .http_status_as_error(false)
            .tls_config(codebot_tls::for_ureq())
            .max_redirects(20)
            .proxy(None)
            .timeout_global(Some(timeout))
            .user_agent("node")
            .build();
        let agent = ureq::Agent::new_with_config(config);
        let failure = |error: ureq::Error, other: &str| {
            if matches!(error, ureq::Error::Timeout(_)) { FETCH_TIMED_OUT.to_owned() } else { other.to_owned() }
        };
        let mut response = agent
            .get(url)
            .header("Authorization", &format!("Bearer {bearer}"))
            .call()
            .map_err(|error| failure(error, FETCH_FAILED))?;
        let status = response.status().as_u16();
        let body = if (200..300).contains(&status) {
            response.body_mut().with_config().limit(u64::MAX).read_to_vec().map_err(|error| failure(error, FETCH_TERMINATED))
        } else {
            Ok(Vec::new())
        };
        Ok(HttpReply { status, body })
    }
}

/// `String.prototype.trim`.
fn js_trim(text: &str) -> &str {
    text.trim_matches(|c: char| {
        matches!(
            c,
            '\u{9}' | '\u{a}' | '\u{b}' | '\u{c}' | '\u{d}' | '\u{20}' | '\u{a0}' | '\u{1680}' | '\u{2028}' | '\u{2029}'
                | '\u{202f}' | '\u{205f}' | '\u{3000}' | '\u{feff}'
        ) || ('\u{2000}'..='\u{200a}').contains(&c)
    })
}

/// `env.NAME || fallback` (an empty value counts as unset).
fn env_value<'a>(env: &'a Env, name: &str) -> Option<&'a str> {
    env.get(name).map(String::as_str).filter(|value| !value.is_empty())
}

/// `openCodeDataDirectory(env, home)`: `$XDG_DATA_HOME/opencode`, else `~/.local/share/opencode`.
pub fn opencode_data_directory(env: &Env, home: &str) -> PathBuf {
    let base = env
        .get("XDG_DATA_HOME")
        .map(|value| js_trim(value))
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| Path::new(home).join(".local").join("share"));
    base.join("opencode")
}

/// `openCodeDatabasePath(env, home)`: none for `OPENCODE_DB=:memory:`.
pub fn opencode_database_path(env: &Env, home: &str) -> Option<PathBuf> {
    let file = env_value(env, "OPENCODE_DB").unwrap_or("opencode.db");
    if file == ":memory:" {
        return None;
    }
    let path = opencode_data_directory(env, home).join(file);
    Some(if path.is_absolute() { path } else { std::env::current_dir().unwrap_or_default().join(path) })
}

/// `readOpenCodeDatabase(path, read)`: read only, with a short busy wait.
fn read_database<A>(path: &Path, read: impl FnOnce(&Connection) -> rusqlite::Result<A>) -> rusqlite::Result<A> {
    let database = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX)?;
    database.busy_timeout(DB_BUSY_TIMEOUT)?;
    read(&database)
}

/// The text of a TEXT column (`Schema.fromJsonString` takes only strings).
fn text_column(value: Option<SqlValue>) -> Option<String> {
    match value {
        Some(SqlValue::Text(text)) => Some(text),
        _ => None,
    }
}

/// `auth.json` (or `OPENCODE_AUTH_CONTENT`): the text, empty when it cannot be read.
fn auth_text(env: &Env, home: &str) -> (String, bool) {
    if let Some(inline) = env_value(env, "OPENCODE_AUTH_CONTENT") {
        return (inline.to_owned(), true);
    }
    let path = opencode_data_directory(env, home).join("auth.json");
    let text = std::fs::read(path).map(|bytes| String::from_utf8_lossy(&bytes).into_owned()).unwrap_or_default();
    (text, false)
}

/// A JSON object (`Schema.Struct`/`Record` of a JSON text): arrays and other values are refused.
fn json_object(text: &str) -> Option<Map<String, Value>> {
    match serde_json::from_str::<Value>(text).ok()? {
        Value::Object(map) => Some(map),
        _ => None,
    }
}

/// `servedByOpenCodeConsole(server)`: no server string, or the OpenCode console.
fn served_by_console(server: Option<&Value>) -> bool {
    let Some(Value::String(server)) = server else { return true };
    let Ok(url) = url::Url::parse(server) else { return false };
    format!("{}{}", url.origin().ascii_serialization(), url.path().trim_end_matches('/')) == OPENCODE_CONSOLE_URL
}

/// `authFileApiKey(file, integration)`: an `{ type: "api", key }` entry and whether the console serves it.
fn auth_file_api_key(file: Option<&Map<String, Value>>, integration: &str) -> Option<(String, bool)> {
    let entry = file?.get(integration)?.as_object()?;
    if entry.get("type") != Some(&json!("api")) {
        return None;
    }
    let key = entry.get("key")?.as_str()?.to_owned();
    let server = entry.get("metadata").and_then(Value::as_object).and_then(|metadata| metadata.get("server"));
    Some((key, served_by_console(server)))
}

/// `StoredKey`: `{ type: "key", key, metadata?: { server? } | null }`; the key and the server.
fn stored_key(text: &str) -> Option<(String, Option<Value>)> {
    let stored = json_object(text)?;
    if stored.get("type") != Some(&json!("key")) {
        return None;
    }
    let key = stored.get("key")?.as_str()?.to_owned();
    let server = match stored.get("metadata") {
        None | Some(Value::Null) => None,
        Some(Value::Object(metadata)) => metadata.get("server").cloned(),
        Some(_) => return None,
    };
    Some((key, server))
}

/// `newestStoredKey(databasePath, integration)`.
fn newest_stored_key(path: &Path, integration: &str) -> rusqlite::Result<Option<(String, Option<Value>)>> {
    let value = read_database(path, |database| {
        database
            .query_row(
                "SELECT value FROM credential
                 WHERE integration_id = ? AND active IS NOT 0
                 ORDER BY active DESC, time_created DESC, id DESC LIMIT 1",
                [integration],
                |row| row.get::<_, SqlValue>(0),
            )
            .optional()
    })?;
    Ok(text_column(value).and_then(|text| stored_key(&text)))
}

/// `readOpenCodeStoredKey(integration, env)`: the trimmed key of the newest saved credential.
pub fn read_opencode_stored_key(integration: &str, env: &Env, home: &str) -> Option<String> {
    let path = opencode_database_path(env, home)?;
    let (key, _) = newest_stored_key(&path, integration).ok()??;
    Some(js_trim(&key).to_owned()).filter(|key| !key.is_empty())
}

/// `readConsoleKey(databasePath)`.
fn read_console_key(path: &Path) -> Option<String> {
    let (key, server) = newest_stored_key(path, "opencode").ok()??;
    if !served_by_console(server.as_ref()) {
        return None;
    }
    Some(js_trim(&key).to_owned()).filter(|key| !key.is_empty())
}

/// `readOwnKeys()`: the console key of the database, the Go key (`auth.json`, else `OPENCODE_API_KEY`), the console
/// key of `auth.json`, without repeats.
fn read_own_keys(env: &Env, home: &str) -> Vec<String> {
    let (text, inline) = auth_text(env, home);
    let file = json_object(&text);
    let go_key = auth_file_api_key(file.as_ref(), "opencode-go")
        .map(|(key, _)| key)
        .or_else(|| env.get("OPENCODE_API_KEY").cloned())
        .map(|key| js_trim(&key).to_owned());
    let console_file_key =
        auth_file_api_key(file.as_ref(), "opencode").filter(|(_, console)| *console).map(|(key, _)| js_trim(&key).to_owned());
    let console_key = if inline { None } else { opencode_database_path(env, home).and_then(|path| read_console_key(&path)) };
    let mut keys: Vec<String> = Vec::new();
    for key in [console_key, go_key, console_file_key].into_iter().flatten() {
        if !key.is_empty() && !keys.contains(&key) {
            keys.push(key);
        }
    }
    keys
}

/// `readOpenCodeGoUsage(apiKey)`: the usage of the first key the server knows; no usage when none does.
/// `env` is the app's environment (`process.env`).
pub fn read_opencode_go_usage(api_key: Option<&str>, env: &Env, home: &str, http: &dyn GoUsageHttp) -> Result<Value, String> {
    let keys = match api_key.filter(|key| !key.is_empty()) {
        Some(key) => vec![key.to_owned()],
        None => read_own_keys(env, home),
    };
    for key in keys {
        if let Some(usage) = read_go_usage(&key, http)? {
            return Ok(usage);
        }
    }
    Ok(no_usage())
}

/// `readGoUsage(apiKey)`: none when the server refuses the key (401, 403).
fn read_go_usage(key: &str, http: &dyn GoUsageHttp) -> Result<Option<Value>, String> {
    let reply = http.get(OPENCODE_GO_USAGE_URL, key, USAGE_TIMEOUT)?;
    if matches!(reply.status, 401 | 403) {
        return Ok(None);
    }
    if !(200..300).contains(&reply.status) {
        return Err(format!("OpenCode Go usage returned HTTP {}.", reply.status));
    }
    Ok(Some(opencode_go_rate_limits(&response_json(&reply.body?)?)))
}

/// `hasOpenCodeProviderKey(provider, env)`: an `auth.json` entry with a `type`, else an active saved credential.
pub fn has_opencode_provider_key(provider: &str, env: &Env, home: &str) -> bool {
    let (text, inline) = auth_text(env, home);
    if json_object(&text).and_then(|entries| entries.get(provider).cloned()).is_some_and(|entry| {
        entry.as_object().and_then(|entry| entry.get("type")).is_some_and(Value::is_string)
    }) {
        return true;
    }
    if inline {
        return false;
    }
    let Some(path) = opencode_database_path(env, home) else { return false };
    read_database(&path, |database| {
        database
            .query_row("SELECT 1 FROM credential WHERE integration_id = ? AND active IS NOT 0 LIMIT 1", [provider], |_| Ok(()))
            .optional()
    })
    .is_ok_and(|row| row.is_some())
}

/// `hasWebSearchAnswer(env, home)`: OpenCode saved the answer of its web search question. `None`: unreadable.
pub fn has_opencode_web_search_answer(env: &Env, home: &str) -> Option<bool> {
    let Some(path) = opencode_database_path(env, home).filter(|path| path.exists()) else { return Some(false) };
    read_database(&path, |database| {
        let table = database
            .query_row("SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'kv'", [], |_| Ok(()))
            .optional()?;
        if table.is_none() {
            return Ok(false);
        }
        Ok(database.query_row("SELECT 1 FROM kv WHERE key = ?", ["websearch:provider"], |_| Ok(())).optional()?.is_some())
    })
    .ok()
}

/// `readOpenCodeRefusalStatus(sessionId, env)`: the HTTP status of a `provider.auth` error in the session's last
/// message.
pub fn read_opencode_refusal_status(session_id: &str, env: &Env, home: &str) -> Option<f64> {
    let path = opencode_database_path(env, home)?;
    let data = read_database(&path, |database| {
        database
            .query_row(
                "SELECT data FROM session_message WHERE session_id = ? ORDER BY seq DESC LIMIT 1",
                [session_id],
                |row| row.get::<_, SqlValue>(0),
            )
            .optional()
    })
    .ok()
    .flatten();
    let message = json_object(&text_column(data)?)?;
    let error = message.get("error")?.as_object()?;
    if error.get("type") != Some(&json!("provider.auth")) {
        return None;
    }
    error.get("status")?.as_f64().filter(|status| status.is_finite())
}

fn no_usage() -> Value {
    json!({ "rateLimits": null, "rateLimitsByLimitId": null })
}

struct Window {
    used_percent: f64,
    window_mins: f64,
    resets_at: Option<f64>,
}

impl Window {
    fn json(&self) -> Value {
        json!({
            "usedPercent": js_number(self.used_percent),
            "windowDurationMins": js_number(self.window_mins),
            "resetsAt": self.resets_at.map_or(Value::Null, js_number),
        })
    }
}

/// A JS number as JSON (whole numbers have no fraction).
fn js_number(value: f64) -> Value {
    if value.fract() == 0.0 && value.abs() < 9e15 { json!(value as i64) } else { json!(value) }
}

fn record<'a>(value: Option<&'a Value>, key: &str) -> Option<&'a Map<String, Value>> {
    value?.as_object()?.get(key)?.as_object()
}

/// `usageWindow(window, mins)`: a finite `percent` (clamped to 0..100) and the reset time in seconds.
fn usage_window(window: Option<&Map<String, Value>>, window_mins: f64) -> Option<Window> {
    let window = window?;
    let percent = window.get("percent")?.as_f64().filter(|percent| percent.is_finite())?;
    let resets_at = window
        .get("resetsAt")
        .and_then(Value::as_str)
        .and_then(codebot_workflows::jsdate::parse_local)
        .map(|ms| ms as f64 / 1_000.0);
    Some(Window { used_percent: percent.clamp(0.0, 100.0), window_mins, resets_at })
}

/// `bindingWindow(weekly, monthly)` is the monthly window.
fn monthly_binds(weekly: &Window, monthly: &Window) -> bool {
    if weekly.used_percent >= 100.0 && monthly.used_percent >= 100.0 {
        return monthly.resets_at.unwrap_or(f64::INFINITY) >= weekly.resets_at.unwrap_or(f64::INFINITY);
    }
    monthly.used_percent > weekly.used_percent
}

/// `openCodeGoRateLimits(value)`: the Go usage answer as `account/rateLimits/read`.
pub fn opencode_go_rate_limits(value: &Value) -> Value {
    let usage = value.as_object().and_then(|value| value.get("usage")).filter(|usage| usage.is_object());
    let rolling = usage_window(record(usage, "rolling"), ROLLING_WINDOW_MINS);
    let weekly = usage_window(record(usage, "weekly"), WEEKLY_WINDOW_MINS);
    let monthly = usage_window(record(usage, "monthly"), MONTHLY_WINDOW_MINS);
    let (secondary, tertiary) = match (weekly, monthly) {
        (Some(weekly), Some(monthly)) if monthly_binds(&weekly, &monthly) => (Some(monthly), Some(weekly)),
        (Some(weekly), Some(monthly)) => (Some(weekly), Some(monthly)),
        (weekly, monthly) => (weekly.or(monthly), None),
    };
    if rolling.is_none() && secondary.is_none() {
        return no_usage();
    }
    let mut result = Map::new();
    result.insert(
        "rateLimits".into(),
        json!({
            "limitId": "opencode",
            "primary": rolling.as_ref().map_or(Value::Null, Window::json),
            "secondary": secondary.as_ref().map_or(Value::Null, Window::json),
        }),
    );
    if let Some(tertiary) = tertiary {
        result.insert("tertiary".into(), tertiary.json());
    }
    result.insert("rateLimitsByLimitId".into(), Value::Null);
    Value::Object(result)
}

/// The built-in OpenCode provider's account readers on the facade: `readRateLimits` (`readOpenCodeGoUsage` with the
/// app's saved key) and the facts `turnFailure` reads at the end of a failed turn (`savedKey`, `providerKeyStored`,
/// `providerRefusalStatus`, `savedKeyShadowed`). The app sends its agent environment and saved key again when they
/// change (`codebotAgentEnvironment`, `codebotOpenCodeKey` on each request).
#[derive(Clone)]
pub struct OpenCodeAccount {
    agent_env: std::sync::Arc<std::sync::Mutex<Env>>,
    api_key: std::sync::Arc<std::sync::Mutex<Option<String>>>,
    pub http: std::sync::Arc<dyn GoUsageHttp>,
}

impl std::fmt::Debug for OpenCodeAccount {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OpenCodeAccount").finish_non_exhaustive()
    }
}

impl OpenCodeAccount {
    pub fn new(agent_env: Env, api_key: Option<String>) -> Self {
        Self {
            agent_env: std::sync::Arc::new(std::sync::Mutex::new(agent_env)),
            api_key: std::sync::Arc::new(std::sync::Mutex::new(api_key.filter(|key| !key.is_empty()))),
            http: std::sync::Arc::new(FetchGoUsage),
        }
    }

    pub fn with_http(mut self, http: std::sync::Arc<dyn GoUsageHttp>) -> Self {
        self.http = http;
        self
    }

    pub fn set_agent_env(&self, env: Env) {
        *self.agent_env.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = env;
    }

    pub fn set_api_key(&self, key: Option<String>) {
        *self.api_key.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = key.filter(|key| !key.is_empty());
    }

    /// `context.apiKey("opencode")`.
    pub fn api_key(&self) -> Option<String> {
        self.api_key.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clone()
    }

    /// `{ ...process.env, ...context.agentEnvironment() }`.
    pub fn env(&self) -> Env {
        crate::kimi::process_env_with(&self.agent_env.lock().unwrap_or_else(std::sync::PoisonError::into_inner))
    }

    /// `readRateLimits`: `readOpenCodeGoUsage(context.apiKey("opencode"))` (its own keys come from `process.env`).
    pub fn read_rate_limits(&self) -> Result<Value, String> {
        let process: Env = codebot_bridge::process::environment().collect();
        read_opencode_go_usage(self.api_key().as_deref(), &process, &crate::kimi::home_directory(), self.http.as_ref())
    }

    /// The facts of `turnFailure` that the driver reads when a turn fails, for the session `session_id`.
    pub fn fill_turn_facts(&self, facts: &mut crate::acp_opencode::OpenCodeTurnFacts, session_id: &str) {
        let (env, home, key) = (self.env(), crate::kimi::home_directory(), self.api_key());
        let model = facts.model.clone().unwrap_or_default();
        facts.saved_key = key.is_some() && model.to_lowercase().starts_with("opencode-go/");
        if let Some(provider) = model.split_once('/').map(|(provider, _)| provider).filter(|provider| !provider.is_empty())
            && !facts.providers_with_key.iter().any(|known| known == provider)
            && has_opencode_provider_key(provider, &env, &home)
        {
            facts.providers_with_key.push(provider.to_owned());
        }
        facts.refusal_status = read_opencode_refusal_status(session_id, &env, &home)
            .filter(|status| status.fract() == 0.0 && status.abs() < 9e15)
            .map(|status| status as i64);
        facts.saved_key_shadowed =
            read_opencode_stored_key("opencode-go", &env, &home).is_some_and(|own| Some(&own) != key.as_ref());
    }
}
