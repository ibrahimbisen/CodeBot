//! Kimi account reads without the agent connection: `kimi-usage.ts` (`readKimiSavedSignIn`, `readKimiUsage`,
//! `kimiRateLimits`), `kimi-sign-in-check.ts` (`kimiSavedSignInCheck`, `kimiSavedSignInVersion`), `kimi-region.ts`
//! (`kimiPythonSavedRegionEnv`) and the Kimi home folders of `process-confinement.ts`.
//! `env` is the environment the TS code reads (`{ ...process.env, ...agentEnvironment }`); `home` is `os.homedir()`.
//! HTTP goes through [`KimiHttp`] ([`FetchHttp`] in the app: no redirects, no proxy from the environment, like Node's
//! `fetch` with `redirect: "error"`).
use codebot_runtime::js_text::js_trim;
use regex::Regex;
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

pub const KIMI_CODE_BASE_URL: &str = "https://api.kimi.com/coding/v1";
const USAGE_TIMEOUT: Duration = Duration::from_secs(10);
const SIGN_IN_CHECK_TIMEOUT: Duration = Duration::from_secs(5);
const MANAGED_MODEL_PREFIX: &str = "kimi-code/";
const ROLLING_WINDOW_MINS: f64 = 300.0;
const WEEKLY_WINDOW_MINS: f64 = 10_080.0;
const MONTHLY_WINDOW_MINS: f64 = 43_200.0;
pub const EXPIRED: &str = "The Kimi sign-in token has expired.";
/// The text of a failed `fetch` (a `TypeError` in Node).
pub const FETCH_FAILED: &str = "fetch failed";
/// The text of a `fetch` stopped by `AbortSignal.timeout`.
pub const FETCH_TIMED_OUT: &str = "The operation was aborted due to timeout";
/// The text of a body read that the connection broke off (undici).
pub const FETCH_TERMINATED: &str = "terminated";
const PYTHON_GLOBAL_ENV: [(&str, &str); 2] =
    [("KIMI_CODE_OAUTH_HOST", "https://auth.kimi.ai"), ("KIMI_CODE_BASE_URL", "https://api.kimi.ai/coding/v1")];

pub type Env = HashMap<String, String>;

/// `\s` of a JS regular expression with the `u` flag.
const JS_SPACE: &str = r"[\t\n\x0B\x0C\r \u{a0}\u{1680}\u{2000}-\u{200a}\u{2028}\u{2029}\u{202f}\u{205f}\u{3000}\u{feff}]";
/// `.` of a JS regular expression without the `s` flag.
const JS_DOT: &str = r"[^\n\r\u{2028}\u{2029}]";

/// `os.homedir()`: `HOME` (`USERPROFILE` on Windows), else the account's profile folder.
pub fn home_directory() -> String {
    std::env::home_dir().map(|home| home.to_string_lossy().into_owned()).unwrap_or_default()
}

/// The environment of this process with `extra` over it (`{ ...process.env, ...extra }`).
pub fn process_env_with(extra: &Env) -> Env {
    let mut env: Env = codebot_bridge::process::environment().collect();
    env.extend(extra.iter().map(|(k, v)| (k.clone(), v.clone())));
    env
}

fn env_text<'a>(env: &'a Env, name: &str) -> Option<&'a str> {
    env.get(name).map(|value| js_trim(value)).filter(|value| !value.is_empty())
}

/// `kimiHomeDirectory`: `KIMI_SHARE_DIR`, else `~/.kimi` (the Python CLI).
pub fn kimi_home_directory(env: &Env, home: &str) -> PathBuf {
    env_text(env, "KIMI_SHARE_DIR").map(PathBuf::from).unwrap_or_else(|| Path::new(home).join(".kimi"))
}

/// `kimiCodeHomeDirectory`: `KIMI_CODE_HOME`, else `~/.kimi-code` (Kimi Code 2 and later).
pub fn kimi_code_home_directory(env: &Env, home: &str) -> PathBuf {
    env_text(env, "KIMI_CODE_HOME").map(PathBuf::from).unwrap_or_else(|| Path::new(home).join(".kimi-code"))
}

/// `isPythonKimiCli`: versions before 2 are the Python CLI.
pub fn is_python_kimi_cli(version: &str) -> bool {
    let digits: String = js_trim(version).chars().enumerate().take_while(|(at, c)| c.is_ascii_digit() || (*at == 0 && (*c == '-' || *c == '+'))).map(|(_, c)| c).collect();
    digits.parse::<f64>().is_ok_and(|major| major < 2.0)
}

/// `kimiPythonLoginEnv`.
pub fn kimi_python_login_env(global: bool) -> Env {
    if global { PYTHON_GLOBAL_ENV.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect() } else { Env::new() }
}

/// `kimiPythonSavedRegionEnv`: the global sign-in addresses when the saved config points at `api.kimi.ai`.
pub fn kimi_python_saved_region_env(env: &Env, home: &str) -> Env {
    static BASE_URL: OnceLock<Regex> = OnceLock::new();
    let Some(config) = read_text(&kimi_home_directory(env, home).join("config.toml")) else { return Env::new() };
    let global = BASE_URL.get_or_init(|| {
        Regex::new(&format!(r#"(?:^|[\n\r\u{{2028}}\u{{2029}}]){JS_SPACE}*base_url{JS_SPACE}*={JS_SPACE}*["']https://api\.kimi\.ai/"#)).unwrap()
    });
    kimi_python_login_env(global.is_match(&config))
}

/// `readFile(path, "utf8")`; `None` for any failure.
fn read_text(path: &Path) -> Option<String> {
    std::fs::read(path).ok().map(|bytes| String::from_utf8_lossy(&bytes).into_owned())
}

struct ManagedProvider {
    base_url: Option<String>,
    key: Option<String>,
}

fn managed_provider(config: &str) -> ManagedProvider {
    static LINES: OnceLock<[Regex; 5]> = OnceLock::new();
    let [provider_header, oauth_header, base_url_line, key_line, inline_key] = LINES.get_or_init(|| {
        let s = JS_SPACE;
        let quoted = |name: &str| Regex::new(&format!(r#"^{name}{s}*={s}*(?:"([^"]*)"|'([^']*)')"#)).unwrap();
        let header = |tail: &str| {
            Regex::new(&format!(r#"^\[{s}*providers\.(?:"managed:kimi-code"|'managed:kimi-code'){tail}{s}*\]{s}*(?:#{JS_DOT}*)?$"#)).unwrap()
        };
        [
            header(""),
            header(r"\.oauth"),
            quoted("base_url"),
            quoted("key"),
            Regex::new(&format!(r#"^oauth{s}*={s}*\{{{JS_DOT}*(?-u:\b)key{s}*={s}*(?:"([^"]*)"|'([^']*)')"#)).unwrap(),
        ]
    });
    let value = |re: &Regex, line: &str| re.captures(line).and_then(|c| c.get(1).or_else(|| c.get(2))).map(|m| m.as_str().to_string());
    let mut section = None;
    let mut found = ManagedProvider { base_url: None, key: None };
    for raw in config.split('\n') {
        let line = js_trim(raw.strip_suffix('\r').unwrap_or(raw));
        if line.starts_with('[') {
            section = if provider_header.is_match(line) {
                Some("provider")
            } else if oauth_header.is_match(line) {
                Some("oauth")
            } else {
                None
            };
            continue;
        }
        match section {
            Some("provider") => {
                found.base_url = found.base_url.take().or_else(|| value(base_url_line, line));
                found.key = found.key.take().or_else(|| value(inline_key, line));
            }
            Some("oauth") => found.key = found.key.take().or_else(|| value(key_line, line)),
            _ => {}
        }
    }
    found
}

fn credential_name(key: &str) -> Option<String> {
    let name = key.strip_prefix("oauth/").unwrap_or(key);
    (!name.is_empty() && !name.contains(['/', '\\']) && !name.starts_with('.')).then(|| name.to_string())
}

/// `apiUrl`: an `https:` address without user, query or fragment, without trailing slashes.
fn api_url(base_url: &str) -> Option<String> {
    let url = url::Url::parse(base_url).ok()?;
    if url.scheme() != "https"
        || !url.username().is_empty()
        || url.password().is_some_and(|p| !p.is_empty())
        || url.query().is_some_and(|q| !q.is_empty())
        || url.fragment().is_some_and(|f| !f.is_empty())
    {
        return None;
    }
    Some(format!("{}{}", url.origin().ascii_serialization(), url.path().trim_end_matches('/')))
}

/// `KimiSavedSignIn`.
#[derive(Debug, Clone, PartialEq)]
pub struct SavedSignIn {
    pub managed: bool,
    pub path: String,
    pub api_url: String,
    pub access_token: String,
    pub refresh_token: Option<String>,
    pub expires_at: Option<f64>,
}

impl SavedSignIn {
    /// `tokenHash`.
    fn token_hash(&self) -> String {
        let token = self.refresh_token.as_deref().unwrap_or(&self.access_token);
        Sha256::digest(token.as_bytes()).iter().map(|b| format!("{b:02x}")).collect()
    }

    fn expired(&self) -> bool {
        self.expires_at.is_some_and(|at| at * 1_000.0 <= now_ms())
    }
}

pub(crate) fn now_ms() -> f64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() as f64).unwrap_or(0.0)
}

/// `KimiToken` decoded from the credential file.
fn token(text: &str) -> Option<(String, Option<String>, Option<f64>)> {
    let Value::Object(record) = codebot_line_json::parse_value(text.as_bytes()).ok()? else { return None };
    let access = record.get("access_token")?.as_str().filter(|t| !t.is_empty())?.to_string();
    let refresh = match record.get("refresh_token") {
        None | Some(Value::Null) => None,
        Some(Value::String(text)) => Some(text.clone()),
        Some(_) => return None,
    };
    let expires = match record.get("expires_at") {
        None => None,
        Some(Value::Number(n)) => Some(n.as_f64().filter(|v| v.is_finite())?),
        Some(_) => return None,
    };
    Some((access, refresh.filter(|t| !t.is_empty()), expires))
}

/// `readKimiSavedSignIn`: the token of the managed Kimi Code provider (or the default one).
pub fn read_saved_sign_in(python: bool, env: &Env, home: &str) -> Option<SavedSignIn> {
    let home = if python { kimi_home_directory(env, home) } else { kimi_code_home_directory(env, home) };
    let config = read_text(&home.join("config.toml"))?;
    let provider = managed_provider(&config);
    let name = credential_name(provider.key.as_deref().unwrap_or("oauth/kimi-code"));
    let base = env_text(env, "KIMI_CODE_BASE_URL").map(str::to_string).or(provider.base_url.filter(|b| !b.is_empty())).unwrap_or_else(|| KIMI_CODE_BASE_URL.into());
    let (Some(name), Some(api_url)) = (name, api_url(&base)) else { return None };
    let path = home.join("credentials").join(format!("{name}.json"));
    let (access_token, refresh_token, expires_at) = token(&read_text(&path)?)?;
    Some(SavedSignIn {
        managed: provider.key.is_some(),
        path: path.to_string_lossy().into_owned(),
        api_url,
        access_token,
        refresh_token,
        expires_at,
    })
}

/// `kimiSavedSignInVersion`: a hash of the saved token, to see when a sign-in wrote a new one.
pub fn saved_sign_in_version(python: bool, env: &Env, home: &str) -> Option<String> {
    read_saved_sign_in(python, env, home).map(|sign_in| sign_in.token_hash())
}

/// An HTTP answer: the status and the body (empty when it was not read; `Err` is the text of a failed read).
#[derive(Debug, Clone, PartialEq)]
pub struct HttpReply {
    pub status: u16,
    pub body: Result<Vec<u8>, String>,
}

/// `fetch(url, { headers: { Authorization: "Bearer …", Accept: "application/json" }, redirect: "error" })` with a
/// time limit for the request and the body. `read_body` says, from the status, whether the caller reads the body.
/// `Err` is the failure text ([`FETCH_FAILED`], [`FETCH_TIMED_OUT`]).
pub trait KimiHttp: Send + Sync {
    fn get(&self, url: &str, bearer: &str, timeout: Duration, read_body: fn(u16) -> bool) -> Result<HttpReply, String>;
}

/// [`KimiHttp`] over the network.
#[derive(Debug, Default, Clone, Copy)]
pub struct FetchHttp;

impl KimiHttp for FetchHttp {
    fn get(&self, url: &str, bearer: &str, timeout: Duration, read_body: fn(u16) -> bool) -> Result<HttpReply, String> {
        let config = ureq::Agent::config_builder()
            .http_status_as_error(false)
            .tls_config(codebot_tls::for_ureq())
            .max_redirects(0)
            .proxy(None)
            .timeout_global(Some(timeout))
            .user_agent("node")
            .build();
        let agent = ureq::Agent::new_with_config(config);
        let failure = |error: ureq::Error, other: &str| if matches!(error, ureq::Error::Timeout(_)) { FETCH_TIMED_OUT.to_string() } else { other.to_string() };
        let mut response = agent
            .get(url)
            .header("Authorization", &format!("Bearer {bearer}"))
            .header("Accept", "application/json")
            .call()
            .map_err(|error| failure(error, FETCH_FAILED))?;
        let status = response.status().as_u16();
        if matches!(status, 301 | 302 | 303 | 307 | 308) {
            return Err(FETCH_FAILED.into());
        }
        let body = if read_body(status) {
            response.body_mut().with_config().limit(u64::MAX).read_to_vec().map_err(|error| failure(error, FETCH_TERMINATED))
        } else {
            Ok(Vec::new())
        };
        Ok(HttpReply { status, body })
    }
}

/// `response.json()` of undici: a byte order mark is dropped, the `TextDecoder` drops one more, then `JSON.parse`.
pub fn response_json(body: &[u8]) -> Result<Value, String> {
    const BOM: &[u8] = b"\xEF\xBB\xBF";
    let body = body.strip_prefix(BOM).unwrap_or(body);
    let body = body.strip_prefix(BOM).unwrap_or(body);
    let text = String::from_utf8_lossy(body);
    codebot_line_json::parse_value(text.as_bytes()).map_err(|_| crate::v8_json::v8_json_error(&text))
}

/// `getUsages`: `None` when the server does not know the token (401, 403, 404).
fn get_usages(http: &dyn KimiHttp, url: &str, token: &str) -> Result<Option<Value>, String> {
    let reply = http.get(url, token, USAGE_TIMEOUT, |status| (200..300).contains(&status))?;
    if matches!(reply.status, 401 | 403 | 404) {
        return Ok(None);
    }
    if !(200..300).contains(&reply.status) {
        return Err(format!("Kimi usage returned HTTP {}.", reply.status));
    }
    response_json(&reply.body?).map(Some)
}

fn no_usage() -> Value {
    json!({"rateLimits": null, "rateLimitsByLimitId": null})
}

/// `readKimiUsage`: the rate limit windows of the saved Kimi Code sign-in (`account/rateLimits/read`).
pub fn read_kimi_usage(python: bool, env: &Env, home: &str, http: &dyn KimiHttp) -> Result<Value, String> {
    let Some(sign_in) = read_saved_sign_in(python, env, home) else { return Ok(no_usage()) };
    if sign_in.expired() {
        return Err(EXPIRED.into());
    }
    let own = sign_in.api_url == KIMI_CODE_BASE_URL;
    let usage = match get_usages(http, &format!("{}/usages", sign_in.api_url), &sign_in.access_token) {
        Ok(usage) => usage.filter(|value| !value.is_null()),
        Err(error) if own => return Err(error),
        Err(_) => None,
    };
    let usage = match usage {
        None if !own => get_usages(http, &format!("{KIMI_CODE_BASE_URL}/usages"), &sign_in.access_token)?,
        other => other,
    };
    Ok(match usage {
        None | Some(Value::Null) => no_usage(),
        Some(value) => kimi_rate_limits(&value),
    })
}

/// `globalThis.Number(text)`.
fn js_string_to_number(text: &str) -> f64 {
    static DECIMAL: OnceLock<Regex> = OnceLock::new();
    let text = js_trim(text);
    if text.is_empty() {
        return 0.0;
    }
    for (prefix, radix) in [("0x", 16), ("0X", 16), ("0o", 8), ("0O", 8), ("0b", 2), ("0B", 2)] {
        if let Some(digits) = text.strip_prefix(prefix) {
            if digits.is_empty() || !digits.chars().all(|c| c.is_digit(radix)) {
                return f64::NAN;
            }
            return digits.chars().fold(0.0, |total, c| total * f64::from(radix) + f64::from(c.to_digit(radix).unwrap_or(0)));
        }
    }
    match text {
        "Infinity" | "+Infinity" => return f64::INFINITY,
        "-Infinity" => return f64::NEG_INFINITY,
        _ => {}
    }
    let decimal = DECIMAL.get_or_init(|| Regex::new(r"^[+-]?(?:[0-9]+\.?[0-9]*|\.[0-9]+)(?:[eE][+-]?[0-9]+)?$").unwrap());
    if decimal.is_match(text) { text.parse::<f64>().unwrap_or(f64::NAN) } else { f64::NAN }
}

/// `Count`: a finite number, or a text that `Number()` reads as one. `Err` when the field is there but not a count.
fn count(record: &Map<String, Value>, key: &str) -> Result<Option<f64>, ()> {
    match record.get(key) {
        None => Ok(None),
        Some(Value::Number(n)) => n.as_f64().filter(|v| v.is_finite()).map(Some).ok_or(()),
        Some(Value::String(text)) => Some(js_string_to_number(text)).filter(|v| v.is_finite()).map(Some).ok_or(()),
        Some(_) => Err(()),
    }
}

fn optional_text<'a>(record: &'a Map<String, Value>, key: &str) -> Result<Option<&'a str>, ()> {
    match record.get(key) {
        None => Ok(None),
        Some(Value::String(text)) => Ok(Some(text)),
        Some(_) => Err(()),
    }
}

fn resets_at(value: Option<&str>) -> Option<f64> {
    let value = value.filter(|v| !v.is_empty())?;
    codebot_workflows::jsdate::parse_local(value).map(|ms| ms as f64 / 1_000.0)
}

/// A JS number as JSON (`NaN` and the infinities are `null`, whole numbers have no fraction).
pub(crate) fn js_number(value: f64) -> Value {
    if !value.is_finite() {
        Value::Null
    } else if value.fract() == 0.0 && value.abs() < 9e15 {
        json!(value as i64)
    } else {
        json!(value)
    }
}

#[derive(Debug, Clone, Copy)]
struct Window {
    used_percent: f64,
    window_mins: Option<f64>,
    resets_at: Option<f64>,
}

impl Window {
    fn json(&self) -> Value {
        json!({
            "usedPercent": js_number(self.used_percent),
            "windowDurationMins": self.window_mins.map_or(Value::Null, js_number),
            "resetsAt": self.resets_at.map_or(Value::Null, js_number),
        })
    }
}

fn percent(used: f64) -> f64 {
    if used.is_nan() { f64::NAN } else { used.clamp(0.0, 100.0) }
}

/// `detailWindow`.
fn detail_window(value: Option<&Value>, window_mins: Option<f64>) -> Option<Window> {
    let record = value?.as_object()?;
    let limit = count(record, "limit").ok()?;
    let used = count(record, "used").ok()?;
    let remaining = count(record, "remaining").ok()?;
    let reset_time = optional_text(record, "resetTime").ok()?;
    let spent = used.or(match (limit, remaining) {
        (Some(limit), Some(remaining)) => Some(limit - remaining),
        _ => None,
    });
    let limit = limit.filter(|l| *l != 0.0 && !l.is_nan())?;
    if limit <= 0.0 {
        return None;
    }
    let spent = spent?;
    Some(Window { used_percent: percent(spent / limit * 100.0), window_mins, resets_at: resets_at(reset_time) })
}

/// `ratioWindow`.
fn ratio_window(value: Option<&Value>, window_mins: f64) -> Option<Window> {
    let record = value?.as_object()?;
    let used = count(record, "used_ratio").ok()??;
    let reset_time = optional_text(record, "reset_time").ok()?;
    Some(Window { used_percent: percent(used * 100.0), window_mins: Some(window_mins), resets_at: resets_at(reset_time) })
}

/// Names on `Object.prototype`: `TIME_UNIT_MINS[name]` is a function for them, and the window length is `NaN`.
const PROTOTYPE_NAMES: [&str; 12] = [
    "constructor",
    "__defineGetter__",
    "__defineSetter__",
    "hasOwnProperty",
    "__lookupGetter__",
    "__lookupSetter__",
    "isPrototypeOf",
    "propertyIsEnumerable",
    "toString",
    "valueOf",
    "__proto__",
    "toLocaleString",
];

fn time_unit_mins(unit: &str) -> Option<f64> {
    match unit {
        "TIME_UNIT_MINUTE" => Some(1.0),
        "TIME_UNIT_HOUR" => Some(60.0),
        "TIME_UNIT_DAY" => Some(1_440.0),
        other if PROTOTYPE_NAMES.contains(&other) => Some(f64::NAN),
        _ => None,
    }
}

fn record_field<'a>(value: &'a Value, key: &str) -> Option<&'a Value> {
    value.as_object()?.get(key).filter(|v| v.is_object())
}

/// `rollingWindow`: the shortest window of `limits`.
fn rolling_window(items: &[Value]) -> Option<Window> {
    let mut shortest: Option<Window> = None;
    for item in items {
        let window = record_field(item, "window").and_then(Value::as_object).and_then(|window| {
            let duration = count(window, "duration").ok()??;
            let unit = window.get("timeUnit")?.as_str()?;
            Some((duration, unit.to_string()))
        });
        let mins = window.and_then(|(duration, unit)| time_unit_mins(&unit).map(|minutes| duration * minutes));
        let reading = detail_window(record_field(item, "detail").or(Some(item)), mins);
        if let Some(reading) = reading {
            let shorter = match &shortest {
                None => true,
                Some(known) => mins.unwrap_or(f64::INFINITY) < known.window_mins.unwrap_or(f64::INFINITY),
            };
            if shorter {
                shortest = Some(reading);
            }
        }
    }
    shortest
}

/// `bindingWindow`: whether the monthly window limits first (else the weekly one).
fn monthly_binds(weekly: &Window, monthly: &Window) -> bool {
    if weekly.used_percent >= 100.0 && monthly.used_percent >= 100.0 {
        return monthly.resets_at.unwrap_or(f64::INFINITY) >= weekly.resets_at.unwrap_or(f64::INFINITY);
    }
    monthly.used_percent > weekly.used_percent
}

/// `kimiRateLimits`: the `/usages` answer as `account/rateLimits/read`.
pub fn kimi_rate_limits(value: &Value) -> Value {
    let usages = record_field(value, "usages");
    let limits: &[Value] = value.as_object().and_then(|v| v.get("limits")).and_then(Value::as_array).map(Vec::as_slice).unwrap_or(&[]);
    let usage_of = |key: &str| usages.and_then(|u| record_field(u, key));
    let primary = rolling_window(limits).or_else(|| ratio_window(usage_of("limit_5h"), ROLLING_WINDOW_MINS));
    let weekly = detail_window(record_field(value, "usage"), Some(WEEKLY_WINDOW_MINS)).or_else(|| ratio_window(usage_of("limit_7d"), WEEKLY_WINDOW_MINS));
    let monthly = ratio_window(usage_of("limit_month_total"), MONTHLY_WINDOW_MINS);
    let (secondary, tertiary) = match (weekly, monthly) {
        (Some(weekly), Some(monthly)) if monthly_binds(&weekly, &monthly) => (Some(monthly), Some(weekly)),
        (Some(weekly), Some(monthly)) => (Some(weekly), Some(monthly)),
        (weekly, monthly) => (weekly.or(monthly), None),
    };
    if primary.is_none() && secondary.is_none() {
        return no_usage();
    }
    let mut result = Map::new();
    result.insert(
        "rateLimits".into(),
        json!({
            "limitId": "kimi",
            "primary": primary.map_or(Value::Null, |w| w.json()),
            "secondary": secondary.map_or(Value::Null, |w| w.json()),
        }),
    );
    if let Some(tertiary) = tertiary {
        result.insert("tertiary".into(), tertiary.json());
    }
    result.insert("rateLimitsByLimitId".into(), Value::Null);
    Value::Object(result)
}

/// How a server refused the saved sign-in after an empty answer: only for this turn (the token expired), or until
/// the user signs in again.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Refusal {
    Turn,
    Lasting,
}

fn refused_sign_ins() -> &'static Mutex<HashMap<String, String>> {
    static REFUSED: OnceLock<Mutex<HashMap<String, String>>> = OnceLock::new();
    REFUSED.get_or_init(Mutex::default)
}

/// `kimiSavedSignInCheck(env).refusedAfterEmptyAnswer(model)`: a managed Kimi Code model answered nothing; ask the
/// server whether it still takes the saved token.
pub fn refused_after_empty_answer(model: Option<&str>, env: &Env, home: &str, http: &dyn KimiHttp) -> Option<Refusal> {
    if !model.is_some_and(|m| m.starts_with(MANAGED_MODEL_PREFIX)) {
        return None;
    }
    let sign_in = read_saved_sign_in(true, env, home).filter(|s| s.managed)?;
    let reply = http.get(&format!("{}/models", sign_in.api_url), &sign_in.access_token, SIGN_IN_CHECK_TIMEOUT, |_| false).ok()?;
    if reply.status != 401 {
        return None;
    }
    if sign_in.expired() {
        return Some(Refusal::Turn);
    }
    refused_sign_ins().lock().unwrap().insert(sign_in.path.clone(), sign_in.token_hash());
    Some(Refusal::Lasting)
}

/// `kimiSavedSignInCheck(env).refusedAtStart()`: the server refused this saved token before, and no new sign-in
/// wrote another one.
pub fn refused_at_start(env: &Env, home: &str) -> bool {
    let Some(sign_in) = read_saved_sign_in(true, env, home).filter(|s| s.managed) else { return false };
    let mut refused = refused_sign_ins().lock().unwrap();
    match refused.get(&sign_in.path) {
        None => false,
        Some(hash) if *hash == sign_in.token_hash() => true,
        Some(_) => {
            refused.remove(&sign_in.path);
            false
        }
    }
}

/// The Kimi account readers of one client: `readRateLimits` (`readKimiUsage`) and, for the Python CLI,
/// `savedSignInCheck`. The agent environment is the app's (`context.agentEnvironment()`); the app sends it again when
/// it changes.
#[derive(Clone)]
pub struct KimiAccount {
    pub python: bool,
    pub sign_in_check: bool,
    pub agent_env: Arc<Mutex<Env>>,
    pub http: Arc<dyn KimiHttp>,
}

impl std::fmt::Debug for KimiAccount {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("KimiAccount").field("python", &self.python).field("sign_in_check", &self.sign_in_check).finish_non_exhaustive()
    }
}

impl KimiAccount {
    pub fn new(python: bool, sign_in_check: bool, agent_env: Env) -> Self {
        Self { python, sign_in_check, agent_env: Arc::new(Mutex::new(agent_env)), http: Arc::new(FetchHttp) }
    }

    pub fn env(&self) -> Env {
        process_env_with(&self.agent_env.lock().unwrap())
    }

    pub fn set_agent_env(&self, env: Env) {
        *self.agent_env.lock().unwrap() = env;
    }
}
