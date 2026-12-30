//! Port of `src/backend/cursor-usage.ts`: the usage of the Cursor plan that the Cursor CLI is signed in with
//! (`account/rateLimits/read` of the built-in Cursor provider). The reads are blocking (run them on a blocking thread).
//!
//! The credential stores of the computer are behind [`CursorStore`]; tests give fakes.

use crate::kimi::{Env, home_directory, js_number, now_ms, response_json};
use crate::usage_http::{FetchPost, NODE_USER_AGENT, UsagePost};
use base64::Engine as _;
use serde_json::{Map, Value, json};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

const CURSOR_API_ENDPOINT: &str = "https://api2.cursor.sh";
const CURRENT_PERIOD_USAGE_PATH: &str = "/aiserver.v1.DashboardService/GetCurrentPeriodUsage";
const PLAN_INFO_PATH: &str = "/aiserver.v1.DashboardService/GetPlanInfo";
const USAGE_TIMEOUT: Duration = Duration::from_millis(10_000);
const KEYCHAIN_TIMEOUT: Duration = Duration::from_millis(3_000);
const COMMAND_POLL: Duration = Duration::from_millis(20);
const SECRET_TOOL_PATHS: [&str; 2] = ["/usr/bin/secret-tool", "/usr/local/bin/secret-tool"];
const MISS_REUSE_MS: f64 = 30.0 * 60_000.0;
const DPAPI_UNPROTECT_SCRIPT: &str = concat!(
    "$ErrorActionPreference='Stop';",
    "Add-Type -AssemblyName System.Security;",
    "$blob=[Convert]::FromBase64String([Console]::In.ReadToEnd().Trim());",
    "$plain=[Security.Cryptography.ProtectedData]::Unprotect($blob,$null,[Security.Cryptography.DataProtectionScope]::CurrentUser);",
    "[Console]::Out.Write([Convert]::ToBase64String($plain))"
);

/// The credential stores that the Cursor CLI uses.
pub trait CursorStore: Send + Sync {
    /// macOS: the access token in the keychain.
    fn keychain(&self) -> Option<String>;
    /// Linux: the sign-in (`{accessToken}` as JSON) in the secret service.
    fn secret_service(&self, env: &Env) -> Option<String>;
    /// Windows: the sign-in that DPAPI protects for this user.
    fn unprotect(&self, blob: &str, env: &Env) -> Option<String>;
}

/// The stores of this computer.
#[derive(Debug, Default, Clone, Copy)]
pub struct SystemStore;

impl CursorStore for SystemStore {
    fn keychain(&self) -> Option<String> {
        let mut command = Command::new("/usr/bin/security");
        command.args(["find-generic-password", "-a", "cursor-user", "-s", "cursor-access-token", "-w"]);
        output_of(command, None, KEYCHAIN_TIMEOUT)
    }

    fn secret_service(&self, env: &Env) -> Option<String> {
        let tool = SECRET_TOOL_PATHS.into_iter().find(|path| Path::new(path).exists()).unwrap_or("secret-tool");
        let mut command = Command::new(tool);
        codebot_bridge::process::hide_console(&mut command);
        command.args(["search", "service", "cursor-credentials", "account", "cursor-user"]);
        let set = |name: &str| env.get(name).filter(|value| !value.is_empty());
        if let (None, Some(folder)) = (set("DBUS_SESSION_BUS_ADDRESS"), set("XDG_RUNTIME_DIR")) {
            command.env("DBUS_SESSION_BUS_ADDRESS", format!("unix:path={}", Path::new(folder).join("bus").display()));
        }
        let output = output_of(command, None, USAGE_TIMEOUT)?;
        output.lines().find_map(|line| line.strip_prefix("secret = ")).map(str::to_string)
    }

    fn unprotect(&self, blob: &str, env: &Env) -> Option<String> {
        let system = env.get("SystemRoot").filter(|root| !root.is_empty()).map_or("C:\\Windows", String::as_str);
        let mut command = Command::new(format!("{system}\\System32\\WindowsPowerShell\\v1.0\\powershell.exe"));
        codebot_bridge::process::hide_console(&mut command);
        command.args(["-NoLogo", "-NoProfile", "-NonInteractive", "-Command", DPAPI_UNPROTECT_SCRIPT]);
        let output = output_of(command, Some(blob), USAGE_TIMEOUT)?;
        let plain = base64::engine::general_purpose::STANDARD.decode(output.trim()).ok()?;
        Some(String::from_utf8_lossy(&plain).into_owned())
    }
}

/// The stores of a home that is not the one of the user of this process: none.
struct NoStore;

impl CursorStore for NoStore {
    fn keychain(&self) -> Option<String> {
        None
    }

    fn secret_service(&self, _: &Env) -> Option<String> {
        None
    }

    fn unprotect(&self, _: &str, _: &Env) -> Option<String> {
        None
    }
}

/// The standard output of a program that ends well within `limit`.
fn output_of(mut command: Command, input: Option<&str>, limit: Duration) -> Option<String> {
    let stdin = if input.is_some() { Stdio::piped() } else { Stdio::null() };
    let mut child = command.stdin(stdin).stdout(Stdio::piped()).stderr(Stdio::null()).spawn().ok()?;
    if let (Some(input), Some(mut pipe)) = (input, child.stdin.take()) {
        let _ = pipe.write_all(input.as_bytes());
    }
    let mut pipe = child.stdout.take()?;
    let reader = std::thread::spawn(move || {
        let mut output = Vec::new();
        pipe.read_to_end(&mut output).map(|_| output)
    });
    let start = Instant::now();
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if start.elapsed() < limit => std::thread::sleep(COMMAND_POLL),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
        }
    };
    let output = reader.join().ok()?.ok()?;
    status.success().then(|| String::from_utf8_lossy(&output).into_owned())
}

/// The systems that keep the sign-in in different places.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum System {
    MacOs,
    Windows,
    Linux,
}

impl System {
    pub fn current() -> Self {
        match std::env::consts::OS {
            "macos" => Self::MacOs,
            "windows" => Self::Windows,
            _ => Self::Linux,
        }
    }
}

/// `cursorAuthFile(env, home)`.
fn auth_file(system: System, env: &Env, home: &Path) -> PathBuf {
    let folder = |name: &str, default: PathBuf| env.get(name).filter(|value| !value.is_empty()).map_or(default, PathBuf::from);
    match system {
        System::MacOs => home.join(".cursor").join("auth.json"),
        System::Windows => folder("APPDATA", home.join("AppData").join("Roaming")).join("Cursor").join("auth.json"),
        System::Linux => folder("XDG_CONFIG_HOME", home.join(".config")).join("cursor").join("auth.json"),
    }
}

/// `CursorAuth`: the fields `accessToken` and `storedIn` of a sign-in, both optional texts.
fn decode_auth(text: &str) -> Option<(Option<String>, Option<String>)> {
    let auth: Map<String, Value> = serde_json::from_str(text).ok()?;
    let field = |name: &str| match auth.get(name) {
        None => Some(None),
        Some(Value::String(text)) => Some(Some(text.clone())),
        Some(_) => None,
    };
    Some((field("accessToken")?, field("storedIn")?))
}

/// `storedSecretRead`: the last read of a credential store, kept while its version file is the same.
struct StoredRead {
    file: PathBuf,
    modified: std::time::SystemTime,
    read_at: f64,
    token: Option<String>,
}

static STORED_READ: Mutex<Option<StoredRead>> = Mutex::new(None);

/// `readStoredAccessToken(versionFile, readSecret)`.
fn stored_token(file: PathBuf, read: impl FnOnce() -> Option<String>) -> Option<String> {
    let modified = std::fs::metadata(&file).ok()?.modified().ok()?;
    let mut kept = STORED_READ.lock().unwrap_or_else(PoisonError::into_inner);
    if let Some(kept) = kept.as_ref().filter(|kept| kept.file == file && kept.modified == modified)
        && (kept.token.is_some() || now_ms() - kept.read_at < MISS_REUSE_MS)
    {
        return kept.token.clone();
    }
    let token = read().and_then(|secret| decode_auth(&secret)?.0).filter(|token| !token.is_empty());
    *kept = Some(StoredRead { file, modified, read_at: now_ms(), token: token.clone() });
    token
}

/// `readAccessToken()`: the access token of the signed-in Cursor CLI.
pub fn read_access_token(system: System, env: &Env, home: &Path, store: &dyn CursorStore) -> Option<String> {
    if system == System::MacOs
        && let Some(token) = store.keychain().map(|token| token.trim().to_string()).filter(|token| !token.is_empty())
    {
        return Some(token);
    }
    let file = auth_file(system, env, home);
    let (token, stored_in) = decode_auth(&std::fs::read_to_string(&file).ok()?)?;
    if let Some(token) = token.filter(|token| !token.is_empty()) {
        return Some(token);
    }
    if stored_in.as_deref() != Some("os-secret-store") {
        return None;
    }
    match system {
        System::MacOs => None,
        System::Linux => stored_token(file, || store.secret_service(env)),
        System::Windows => {
            let protected = file.with_file_name("auth.dpapi");
            stored_token(protected.clone(), || {
                let entry: Value = serde_json::from_str(&std::fs::read_to_string(&protected).ok()?).ok()?;
                let version = entry.get("version").and_then(Value::as_f64);
                let blob = entry.get("dpapi").and_then(Value::as_str).filter(|_| version == Some(1.0))?;
                store.unprotect(blob, env)
            })
        }
    }
}

/// `postDashboard(endpoint, path, accessToken)`: none when the server does not know the token (401, 403).
fn post_dashboard(http: &dyn UsagePost, endpoint: &str, path: &str, token: &str) -> Result<Option<Value>, String> {
    let url = format!("{}{path}", endpoint.trim_end_matches('/'));
    let reply = http.post(&url, token, NODE_USER_AGENT, &json!({}), USAGE_TIMEOUT)?;
    match reply.status {
        401 | 403 => Ok(None),
        200..=299 => response_json(&reply.body?).map(Some),
        status => Err(format!("Cursor usage returned HTTP {status}.")),
    }
}

/// `readCursorUsage()` with the access token.
pub fn read_usage(token: Option<&str>, env: &Env, http: &dyn UsagePost) -> Result<Value, String> {
    let Some(token) = token else { return Ok(no_usage()) };
    let endpoint = env.get("CURSOR_API_ENDPOINT").map(|url| url.trim()).filter(|url| !url.is_empty()).unwrap_or(CURSOR_API_ENDPOINT);
    let (usage, plan) = std::thread::scope(|scope| {
        let plan = scope.spawn(|| post_dashboard(http, endpoint, PLAN_INFO_PATH, token));
        (post_dashboard(http, endpoint, CURRENT_PERIOD_USAGE_PATH, token), plan.join())
    });
    let Some(usage) = usage? else { return Ok(no_usage()) };
    let merged = matches!(plan, Ok(Ok(Some(plan))) if plan.get("isMerged") == Some(&json!(true)));
    Ok(rate_limits(&usage, merged))
}

fn no_usage() -> Value {
    json!({ "rateLimits": null, "rateLimitsByLimitId": null })
}

/// `Int64`: a number, or its text. `Err`: another value.
fn int64(value: Option<&Value>) -> Result<Option<f64>, ()> {
    match value {
        None => Ok(None),
        Some(Value::Number(number)) => number.as_f64().map(Some).ok_or(()),
        Some(Value::String(text)) => text.trim().parse::<f64>().ok().filter(|number| number.is_finite()).map(Some).ok_or(()),
        Some(_) => Err(()),
    }
}

/// `cursorRateLimits(value, merged)`: the plan usage as `account/rateLimits/read`. A merged plan shares its quota with
/// Grok and has one total.
pub fn rate_limits(value: &Value, merged: bool) -> Value {
    decoded_limits(value, merged).unwrap_or_else(|()| no_usage())
}

fn decoded_limits(value: &Value, merged: bool) -> Result<Value, ()> {
    let empty = Map::new();
    let period = value.as_object().ok_or(())?;
    let plan = period.get("planUsage").and_then(Value::as_object).unwrap_or(&empty);
    let start = int64(period.get("billingCycleStart"))?;
    let end = int64(period.get("billingCycleEnd"))?;
    let percent = |key: &str| match plan.get(key) {
        None => Ok(None),
        Some(value) => value.as_f64().map(Some).ok_or(()),
    };
    let (auto, api, total) = (percent("autoPercentUsed")?, percent("apiPercentUsed")?, percent("totalPercentUsed")?);
    let minutes = match (start, end) {
        (Some(start), Some(end)) if end > start => js_number(((end - start) / 60_000.0).round()),
        _ => Value::Null,
    };
    let resets_at = end.filter(|end| *end != 0.0).map_or(Value::Null, |end| js_number(end / 1_000.0));
    let window = |used: Option<f64>| {
        used.map_or(Value::Null, |used| {
            json!({ "usedPercent": js_number(used.clamp(0.0, 100.0)), "windowDurationMins": minutes, "resetsAt": resets_at })
        })
    };
    let split = !merged && (auto.is_some() || api.is_some());
    let primary = window(if split { auto } else { total });
    let secondary = window(api.filter(|_| split));
    if primary.is_null() && secondary.is_null() {
        return Ok(no_usage());
    }
    let mut limits = json!({
        "rateLimits": { "limitId": "cursor", "primary": primary, "secondary": secondary },
        "rateLimitsByLimitId": null,
    });
    let all = window(total.filter(|_| split));
    if !all.is_null() {
        limits["tertiary"] = all;
    }
    if merged {
        limits["sharedQuotaWith"] = json!("grok");
    }
    Ok(limits)
}

/// `readRateLimits` of the built-in Cursor provider.
#[derive(Clone)]
pub struct CursorAccount {
    pub store: Arc<dyn CursorStore>,
    pub http: Arc<dyn UsagePost>,
}

impl std::fmt::Debug for CursorAccount {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CursorAccount").finish_non_exhaustive()
    }
}

impl Default for CursorAccount {
    fn default() -> Self {
        Self { store: Arc::new(SystemStore), http: Arc::new(FetchPost) }
    }
}

impl CursorAccount {
    pub fn read_rate_limits(&self) -> Result<Value, String> {
        self.read_rate_limits_in(&codebot_bridge::process::environment().collect(), Path::new(&home_directory()))
    }

    pub fn read_rate_limits_in(&self, env: &Env, home: &Path) -> Result<Value, String> {
        let own = home == Path::new(&home_directory());
        let store: &dyn CursorStore = if own { self.store.as_ref() } else { &NoStore };
        let token = read_access_token(System::current(), env, home, store);
        read_usage(token.as_deref(), env, self.http.as_ref())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::kimi::HttpReply;
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[derive(Default)]
    struct Store {
        keychain: Option<String>,
        secret: Option<String>,
        plain: Option<String>,
        reads: AtomicUsize,
    }

    impl CursorStore for Store {
        fn keychain(&self) -> Option<String> {
            self.keychain.clone()
        }

        fn secret_service(&self, _: &Env) -> Option<String> {
            self.reads.fetch_add(1, Ordering::SeqCst);
            self.secret.clone()
        }

        fn unprotect(&self, blob: &str, _: &Env) -> Option<String> {
            assert_eq!(blob, "AQID");
            self.plain.clone()
        }
    }

    struct Server {
        usage: Result<(u16, Value), String>,
        plan: Result<(u16, Value), String>,
        urls: Mutex<Vec<String>>,
    }

    impl UsagePost for Server {
        fn post(&self, url: &str, bearer: &str, _: &str, body: &Value, _: Duration) -> Result<HttpReply, String> {
            assert_eq!((bearer, body), ("t1", &json!({})));
            self.urls.lock().unwrap().push(url.to_string());
            let answer = if url.ends_with(PLAN_INFO_PATH) { &self.plan } else { &self.usage };
            let (status, body) = answer.clone()?;
            Ok(HttpReply { status, body: Ok(body.to_string().into_bytes()) })
        }
    }

    fn server(usage: Result<(u16, Value), String>, plan: Result<(u16, Value), String>) -> Server {
        Server { usage, plan, urls: Mutex::new(Vec::new()) }
    }

    fn month(plan: Value) -> Value {
        json!({ "billingCycleStart": "1796083200000", "billingCycleEnd": 1798761600000_i64, "planUsage": plan })
    }

    fn write(file: &Path, value: Value) {
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(file, value.to_string()).unwrap();
    }

    #[test]
    fn a_plan_shows_its_two_parts_and_the_total() {
        let split = rate_limits(&month(json!({ "autoPercentUsed": 12.5, "apiPercentUsed": 140, "totalPercentUsed": 30 })), false);
        let window = |used: Value| json!({ "usedPercent": used, "windowDurationMins": 44640, "resetsAt": 1798761600 });
        assert_eq!(
            split,
            json!({
                "rateLimits": { "limitId": "cursor", "primary": window(json!(12.5)), "secondary": window(json!(100)) },
                "rateLimitsByLimitId": null,
                "tertiary": window(json!(30)),
            })
        );
        let total = rate_limits(&month(json!({ "totalPercentUsed": 30 })), false);
        assert_eq!(total["rateLimits"], json!({ "limitId": "cursor", "primary": window(json!(30)), "secondary": null }));
        assert_eq!(total.get("tertiary"), None);
        let merged = rate_limits(&month(json!({ "autoPercentUsed": 1, "totalPercentUsed": 30 })), true);
        assert_eq!(merged["rateLimits"]["primary"], window(json!(30)));
        assert_eq!((&merged["sharedQuotaWith"], merged.get("tertiary")), (&json!("grok"), None));
    }

    #[test]
    fn an_answer_without_a_plan_is_no_usage() {
        for value in [
            json!({}),
            json!([]),
            month(json!({})),
            month(json!({ "totalPercentUsed": "30" })),
            json!({ "billingCycleEnd": "soon", "planUsage": { "totalPercentUsed": 30 } }),
        ] {
            assert_eq!(rate_limits(&value, false), no_usage(), "{value}");
        }
        let open = rate_limits(&json!({ "planUsage": { "totalPercentUsed": 30 } }), false);
        assert_eq!(open["rateLimits"]["primary"], json!({ "usedPercent": 30, "windowDurationMins": null, "resetsAt": null }));
    }

    #[test]
    fn the_usage_comes_from_the_server_of_the_plan() {
        let usage = month(json!({ "totalPercentUsed": 30, "autoPercentUsed": 2 }));
        let env = Env::from([("CURSOR_API_ENDPOINT".to_string(), " http://127.0.0.1:9/ ".to_string())]);
        let merged = server(Ok((200, usage.clone())), Ok((200, json!({ "isMerged": true }))));
        assert_eq!(read_usage(Some("t1"), &env, &merged).unwrap()["sharedQuotaWith"], json!("grok"));
        let mut urls = merged.urls.into_inner().unwrap();
        urls.sort();
        assert_eq!(urls, [format!("http://127.0.0.1:9{CURRENT_PERIOD_USAGE_PATH}"), format!("http://127.0.0.1:9{PLAN_INFO_PATH}")]);
        let own = server(Ok((200, usage.clone())), Err("fetch failed".into()));
        assert_eq!(read_usage(Some("t1"), &Env::new(), &own).unwrap()["rateLimits"]["primary"]["usedPercent"], json!(2));
        let refused = server(Ok((401, json!({}))), Ok((401, json!({}))));
        assert_eq!(read_usage(Some("t1"), &Env::new(), &refused).unwrap(), no_usage());
        let broken = server(Ok((500, json!({}))), Ok((200, json!({}))));
        assert_eq!(read_usage(Some("t1"), &Env::new(), &broken).unwrap_err(), "Cursor usage returned HTTP 500.");
        assert_eq!(read_usage(None, &Env::new(), &broken).unwrap(), no_usage());
    }

    #[test]
    fn the_token_comes_from_the_store_of_the_system() {
        let folder = tempfile::tempdir().unwrap();
        let home = folder.path();
        let token = |system: System, store: &Store| read_access_token(system, &Env::new(), home, store);
        let keychain = Store { keychain: Some(" k1\n".into()), ..Store::default() };
        assert_eq!(token(System::MacOs, &keychain).as_deref(), Some("k1"));
        assert_eq!(token(System::MacOs, &Store::default()), None);
        write(&home.join(".cursor/auth.json"), json!({ "accessToken": "f1" }));
        assert_eq!(token(System::MacOs, &Store::default()).as_deref(), Some("f1"));

        let secret = Store { secret: Some(r#"{"accessToken":"s1"}"#.into()), ..Store::default() };
        write(&home.join(".config/cursor/auth.json"), json!({ "storedIn": "os-secret-store" }));
        assert_eq!(token(System::Linux, &secret).as_deref(), Some("s1"));
        assert_eq!(token(System::Linux, &secret).as_deref(), Some("s1"));
        assert_eq!(secret.reads.load(Ordering::SeqCst), 1, "the same sign-in is read once");

        write(&home.join("AppData/Roaming/Cursor/auth.json"), json!({ "storedIn": "os-secret-store" }));
        let plain = Store { plain: Some(r#"{"accessToken":"w1"}"#.into()), ..Store::default() };
        assert_eq!(token(System::Windows, &plain), None, "no protected file");
        write(&home.join("AppData/Roaming/Cursor/auth.dpapi"), json!({ "version": 1, "dpapi": "AQID" }));
        assert_eq!(token(System::Windows, &plain).as_deref(), Some("w1"));
    }

    #[test]
    #[cfg(unix)]
    fn a_slow_program_is_ended() {
        let shell = |script: &str| {
            let mut command = Command::new("/bin/sh");
            command.args(["-c", script]);
            command
        };
        assert_eq!(output_of(shell("printf hi"), None, USAGE_TIMEOUT).as_deref(), Some("hi"));
        assert_eq!(output_of(shell("cat"), Some("in"), USAGE_TIMEOUT).as_deref(), Some("in"));
        assert_eq!(output_of(shell("printf hi; exit 3"), None, USAGE_TIMEOUT), None);
        assert_eq!(output_of(shell("exec sleep 30"), None, Duration::from_millis(60)), None);
    }
}
