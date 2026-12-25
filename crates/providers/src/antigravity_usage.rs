//! Port of `src/backend/antigravity-usage.ts`: the usage limits of the Google account that the Antigravity CLI is
//! signed in with, and the page on which Google verifies that account. The reads are blocking (run them on a blocking
//! thread). A failed read is no usage.

use crate::acp_config::js_trim;
use crate::kimi::{js_number, now_ms, response_json};
use crate::usage_groups::{group_for_model, models_of_group};
use crate::usage_http::{FetchPost, UsagePost};
use codebot_workflows::jsdate::parse_local;
use regex::Regex;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};
use std::time::Duration;

const CODE_ASSIST_URL: &str = "https://cloudcode-pa.googleapis.com/v1internal";
const DAILY_CODE_ASSIST_URL: &str = "https://daily-cloudcode-pa.googleapis.com/v1internal";
/// The address of a test server on this computer.
const TEST_CODE_ASSIST_URL: &str = "CODEBOT_DEV_ANTIGRAVITY_CODE_ASSIST_URL";
const DESKTOP_VERSION: &str = "2.24.0";
const DESKTOP_BUILD: &str = "963137146";
const QUOTA_CALL_TIMEOUT: Duration = Duration::from_millis(10_000);
const VALIDATION_LINK_TIMEOUT: Duration = Duration::from_millis(3_000);
const FIVE_HOUR_WINDOW_MINS: f64 = 300.0;
const WEEKLY_WINDOW_MINS: f64 = 10_080.0;
const UNTOUCHED_RESET_TOLERANCE_MS: f64 = 60_000.0;
const TOKEN_MARGIN_MS: f64 = 60_000.0;
const VALIDATION_REQUIRED: &str = "VALIDATION_REQUIRED";

macro_rules! pattern {
    ($name:ident, $pattern:expr) => {
        fn $name() -> &'static Regex {
            static CELL: OnceLock<Regex> = OnceLock::new();
            CELL.get_or_init(|| Regex::new($pattern).expect("usage pattern"))
        }
    };
}

pattern!(group_models, r"(?i)^Models within this group:\s*(.+?)\.?$");
pattern!(week, r"(?i)week");
pattern!(five_hours, r"(?i)(?-u:\b)5\s*-?\s*h|five.?hour");
pattern!(gemini_models, r"(?i)^gemini models$");
pattern!(gemini, r"(?i)^gemini(?-u:\b)");

fn no_usage() -> Value {
    json!({ "rateLimits": null, "rateLimitsByLimitId": null })
}

/// `validAccessToken(text)`: the token of the file when it is valid for one more minute.
fn access_token(file: &Path) -> Option<String> {
    let value: Value = serde_json::from_str(&std::fs::read_to_string(file).ok()?).ok()?;
    let token = value.get("token")?;
    let access = token.get("access_token")?.as_str().filter(|token| !token.is_empty())?;
    let expiry = token.get("expiry")?.as_str().and_then(parse_local)? as f64;
    (expiry > now_ms() + TOKEN_MARGIN_MS).then(|| access.to_string())
}

/// `localTestUrl(override)`: only a server on this computer.
fn local_test_url(url: Option<String>) -> Option<String> {
    let url = url?;
    let parsed = url::Url::parse(&url).ok()?;
    let local = parsed.scheme() == "http" && matches!(parsed.host_str(), Some("127.0.0.1" | "localhost" | "[::1]"));
    local.then(|| url.trim_end_matches('/').to_string())
}

/// `antigravityUserAgent()`.
fn user_agent() -> String {
    let os = if std::env::consts::OS == "macos" { "darwin" } else { std::env::consts::OS };
    let arch = match std::env::consts::ARCH {
        "x86_64" => "amd64",
        "aarch64" => "arm64",
        other => other,
    };
    format!("antigravity/hub/{DESKTOP_VERSION} (aidev_client; os_type={os}; arch={arch}; cl={DESKTOP_BUILD})")
}

/// `readRateLimits` and `readVerificationLink` of the built-in Gemini provider, for one token file.
#[derive(Clone)]
pub struct AntigravityAccount {
    pub token_file: PathBuf,
    pub http: Arc<dyn UsagePost>,
}

impl std::fmt::Debug for AntigravityAccount {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AntigravityAccount").finish_non_exhaustive()
    }
}

impl AntigravityAccount {
    pub fn new(token_file: PathBuf) -> Self {
        Self { token_file, http: Arc::new(FetchPost) }
    }

    fn call(&self, token: &str, endpoint: &str, method: &str, body: &Value, timeout: Duration) -> Option<Value> {
        let test = cfg!(debug_assertions).then(|| local_test_url(std::env::var(TEST_CODE_ASSIST_URL).ok())).flatten();
        let url = format!("{}:{method}", test.as_deref().unwrap_or(endpoint));
        let reply = self.http.post(&url, token, &user_agent(), body, timeout).ok()?;
        if !(200..300).contains(&reply.status) {
            return None;
        }
        response_json(&reply.body.ok()?).ok()
    }

    /// `readAntigravityQuota`: the answer of `account/rateLimits/read` for `model`.
    pub fn read_rate_limits(&self, model: Option<&str>) -> Value {
        self.quota(model).unwrap_or_else(no_usage)
    }

    fn quota(&self, model: Option<&str>) -> Option<Value> {
        let token = access_token(&self.token_file)?;
        let answer = self.call(&token, CODE_ASSIST_URL, "loadCodeAssist", &json!({}), QUOTA_CALL_TIMEOUT)?;
        let project = answer.get("cloudaicompanionProject")?.as_str().filter(|project| !project.is_empty())?;
        let requested_at = now_ms();
        let body = json!({ "project": project });
        let summary = self.call(&token, DAILY_CODE_ASSIST_URL, "retrieveUserQuotaSummary", &body, QUOTA_CALL_TIMEOUT)?;
        Some(rate_limits(&summary, model, requested_at))
    }

    /// `readAntigravityValidationLink`: the page on which Google verifies this account, when it asks for that.
    pub fn read_validation_link(&self) -> Option<String> {
        let token = access_token(&self.token_file)?;
        let answer = self.call(&token, CODE_ASSIST_URL, "loadCodeAssist", &json!({}), VALIDATION_LINK_TIMEOUT)?;
        let tiers = answer.get("ineligibleTiers")?.as_array()?;
        tiers
            .iter()
            .filter(|tier| tier.get("reasonCode").and_then(Value::as_str) == Some(VALIDATION_REQUIRED))
            .filter_map(|tier| tier.get("validationUrl").and_then(Value::as_str))
            .find(|link| is_google_account_link(link))
            .map(str::to_string)
    }
}

/// `isGoogleAccountLink(link)`.
fn is_google_account_link(link: &str) -> bool {
    url::Url::parse(link).is_ok_and(|url| url.scheme() == "https" && url.host_str() == Some("accounts.google.com"))
}

/// `antigravityRateLimits(summary, model, requestedAt)`.
pub fn rate_limits(summary: &Value, model: Option<&str>, requested_at: f64) -> Value {
    let mut groups = quota_groups(summary, requested_at);
    groups.retain(|group| !group["primary"].is_null() || !group["secondary"].is_null());
    let listed = groups.iter().any(|group| models_of_group(group).next().is_some());
    let model = model.filter(|model| !model.is_empty());
    let group = match model {
        Some(model) if listed => group_for_model(&groups, model),
        Some(_) => gemini_group(&groups),
        None => gemini_group(&groups).or_else(|| least_room(&groups)),
    };
    let Some(group) = group.cloned() else { return no_usage() };
    json!({
        "rateLimits": { "limitId": "antigravity", "primary": group["primary"], "secondary": group["secondary"] },
        "rateLimitsByLimitId": null,
        "groups": groups,
    })
}

fn used(window: &Value) -> f64 {
    window.get("usedPercent").and_then(Value::as_f64).unwrap_or(0.0)
}

/// `geminiGroup(groups)`.
fn gemini_group(groups: &[Value]) -> Option<&Value> {
    let named = |pattern: &Regex| groups.iter().find(|group| group["name"].as_str().is_some_and(|name| pattern.is_match(name)));
    named(gemini_models()).or_else(|| named(gemini()))
}

/// `leastRoom(groups)`.
fn least_room(groups: &[Value]) -> Option<&Value> {
    let most = |group: &Value| used(&group["primary"]).max(used(&group["secondary"]));
    groups.iter().reduce(|kept, group| if most(kept) >= most(group) { kept } else { group })
}

/// `quotaGroups(summary, requestedAt)`.
fn quota_groups(summary: &Value, requested_at: f64) -> Vec<Value> {
    let text = |value: &Value, key: &str| value.get(key).and_then(Value::as_str).map(str::to_string);
    let mut groups: Vec<Value> = Vec::new();
    for entry in summary.get("groups").and_then(Value::as_array).into_iter().flatten() {
        let Some(name) = text(entry, "displayName").map(|name| js_trim(&name).to_string()).filter(|name| !name.is_empty()) else {
            continue;
        };
        let description = text(entry, "description").unwrap_or_default();
        let listed = group_models().captures(js_trim(&description)).and_then(|found| found.get(1)).map_or("", |list| list.as_str());
        let models: Vec<&str> = listed.split(',').map(js_trim).filter(|model| !model.is_empty()).collect();
        let mut group = json!({ "name": name, "models": models, "primary": null, "secondary": null });
        for bucket in entry.get("buckets").and_then(Value::as_array).into_iter().flatten() {
            let Some((minutes, window)) = bucket_window(bucket, requested_at) else { continue };
            let place = if minutes == Some(FIVE_HOUR_WINDOW_MINS) { "primary" } else { "secondary" };
            if group[place].is_null() || used(&group[place]) < used(&window) {
                group[place] = window;
            }
        }
        groups.push(group);
    }
    if groups.iter().any(|group| models_of_group(group).next().is_some()) {
        for group in &mut groups {
            if models_of_group(group).next().is_none() {
                group["models"] = json!([group["name"]]);
            }
        }
    }
    groups
}

/// One bucket of a group: the length of its window, and the window.
fn bucket_window(bucket: &Value, requested_at: f64) -> Option<(Option<f64>, Value)> {
    let text = |key: &str| bucket.get(key).and_then(Value::as_str);
    let reset = text("resetTime").and_then(parse_local).map(|at| at as f64);
    let left = match bucket.get("remainingFraction") {
        Some(left) => left.as_f64()?,
        None => omitted_fraction(bucket, reset)?,
    };
    let label = format!("{} {}", text("window").unwrap_or_default(), text("displayName").unwrap_or_default());
    let minutes = if week().is_match(&label) {
        Some(WEEKLY_WINDOW_MINS)
    } else {
        five_hours().is_match(&label).then_some(FIVE_HOUR_WINDOW_MINS)
    };
    let untouched = left == 1.0
        && bucket.get("description").is_none()
        && minutes.zip(reset).is_some_and(|(minutes, reset)| {
            (reset - requested_at - minutes * 60_000.0).abs() <= UNTOUCHED_RESET_TOLERANCE_MS
        });
    let resets_at = reset.filter(|_| !untouched).map_or(Value::Null, |reset| js_number(reset / 1_000.0));
    let window = json!({
        "usedPercent": js_number((100.0 - left * 100.0).clamp(0.0, 100.0)),
        "windowDurationMins": minutes.map_or(Value::Null, js_number),
        "resetsAt": resets_at,
    });
    Some((minutes, window))
}

/// `omittedFraction(bucket)`: Google leaves out a zero, so a bucket with only a reset time is used up.
fn omitted_fraction(bucket: &Value, reset: Option<f64>) -> Option<f64> {
    let used_up =
        reset.is_some() && bucket.get("remainingAmount").is_none() && bucket.get("disabled").and_then(Value::as_bool) != Some(true);
    used_up.then_some(0.0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::kimi::HttpReply;
    use std::sync::Mutex;

    const NOW: f64 = 1_798_300_000_000.0;
    const RESET: &str = "2026-12-28T00:00:00Z";
    const RESET_AT: i64 = 1_798_416_000;

    type Call = (String, String, String, Value);

    #[derive(Default)]
    struct Server {
        answers: Mutex<Vec<Result<HttpReply, String>>>,
        calls: Mutex<Vec<Call>>,
    }

    impl UsagePost for Server {
        fn post(&self, url: &str, bearer: &str, agent: &str, body: &Value, _: Duration) -> Result<HttpReply, String> {
            self.calls.lock().unwrap().push((url.into(), bearer.into(), agent.into(), body.clone()));
            self.answers.lock().unwrap().remove(0)
        }
    }

    fn ok(body: Value) -> Result<HttpReply, String> {
        Ok(HttpReply { status: 200, body: Ok(body.to_string().into_bytes()) })
    }

    fn account(folder: &Path, expiry: &str, answers: Vec<Result<HttpReply, String>>) -> (AntigravityAccount, Arc<Server>) {
        let token_file = folder.join("token");
        let token = json!({ "token": { "access_token": "at-1", "expiry": expiry }, "id_token_email": "a@example.com" });
        std::fs::write(&token_file, token.to_string()).unwrap();
        let server = Arc::new(Server { answers: Mutex::new(answers), ..Server::default() });
        (AntigravityAccount { token_file, http: server.clone() }, server)
    }

    fn summary() -> Value {
        json!({ "groups": [
            { "displayName": "Gemini Models", "description": "Models within this group: Gemini 3.1 Pro, Gemini 3 Flash.", "buckets": [
                { "window": "5h", "remainingFraction": 0.75, "resetTime": RESET },
                { "displayName": "Weekly limit", "remainingFraction": 0.4, "resetTime": RESET },
                { "displayName": "Weekly limit", "remainingFraction": 0.9, "resetTime": RESET },
            ] },
            { "displayName": "Claude and GPT models", "description": "Models within this group: Claude Opus 5.6, GPT-OSS.", "buckets": [
                { "window": "weekly", "resetTime": RESET },
            ] },
            { "displayName": " ", "buckets": [{ "window": "weekly", "remainingFraction": 0 }] },
            { "displayName": "Empty", "buckets": [] },
        ] })
    }

    #[test]
    fn the_limits_are_those_of_the_group_of_the_model() {
        let gemini = rate_limits(&summary(), Some("gemini-3.1-pro-high"), NOW);
        assert_eq!(
            gemini["rateLimits"],
            json!({
                "limitId": "antigravity",
                "primary": { "usedPercent": 25, "windowDurationMins": 300, "resetsAt": RESET_AT },
                "secondary": { "usedPercent": 60, "windowDurationMins": 10080, "resetsAt": RESET_AT },
            })
        );
        let names: Vec<&Value> = gemini["groups"].as_array().unwrap().iter().map(|group| &group["name"]).collect();
        assert_eq!(names, [&json!("Gemini Models"), &json!("Claude and GPT models")]);
        let claude = rate_limits(&summary(), Some("claude-opus-5.6"), NOW);
        assert_eq!(claude["rateLimits"]["secondary"]["usedPercent"], json!(100), "a left out share is used up");
        assert_eq!(rate_limits(&summary(), None, NOW)["rateLimits"], gemini["rateLimits"]);
        assert_eq!(rate_limits(&summary(), Some("another-model"), NOW)["rateLimits"], Value::Null);
    }

    #[test]
    fn a_window_that_was_not_used_has_no_reset_time() {
        let bucket = |extra: Value| {
            let mut bucket = json!({ "window": "five hours", "remainingFraction": 1, "resetTime": "2026-12-26T19:46:30Z" });
            bucket.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
            let requested = parse_local("2026-12-26T14:46:40Z").unwrap() as f64;
            bucket_window(&bucket, requested).map(|(_, window)| window["resetsAt"].clone())
        };
        assert_eq!(bucket(json!({})), Some(Value::Null));
        assert_eq!(bucket(json!({ "description": "x" })), Some(json!(1_798_314_390)));
        assert_eq!(bucket(json!({ "remainingFraction": 0.5 })), Some(json!(1_798_314_390)));
        assert_eq!(bucket_window(&json!({ "window": "weekly" }), NOW), None);
        assert_eq!(bucket_window(&json!({ "window": "weekly", "resetTime": RESET, "remainingAmount": "3" }), NOW), None);
        assert_eq!(bucket_window(&json!({ "window": "weekly", "resetTime": RESET, "disabled": true }), NOW), None);
    }

    #[test]
    fn the_quota_is_read_for_the_project_of_the_account() {
        let folder = tempfile::tempdir().unwrap();
        let answers = vec![ok(json!({ "cloudaicompanionProject": "p-1" })), ok(summary())];
        let (reader, server) = account(folder.path(), "2999-01-01T00:00:00Z", answers);
        assert_eq!(reader.read_rate_limits(Some("gemini-3-flash"))["rateLimits"]["primary"]["usedPercent"], json!(25));
        let calls = server.calls.lock().unwrap();
        assert_eq!(calls[0].0, "https://cloudcode-pa.googleapis.com/v1internal:loadCodeAssist");
        assert_eq!(calls[1].0, "https://daily-cloudcode-pa.googleapis.com/v1internal:retrieveUserQuotaSummary");
        assert_eq!((calls[1].1.as_str(), &calls[1].3), ("at-1", &json!({ "project": "p-1" })));
        assert!(calls[0].2.starts_with("antigravity/hub/"));
    }

    #[test]
    fn a_failed_read_or_an_old_token_is_no_usage() {
        let folder = tempfile::tempdir().unwrap();
        let (old, server) = account(folder.path(), "2000-01-01T00:00:00Z", vec![]);
        assert_eq!(old.read_rate_limits(None), no_usage());
        assert!(server.calls.lock().unwrap().is_empty());
        for answers in [
            vec![Err("fetch failed".to_string())],
            vec![Ok(HttpReply { status: 403, body: Ok(vec![]) })],
            vec![ok(json!({}))],
            vec![ok(json!({ "cloudaicompanionProject": "p" })), Ok(HttpReply { status: 200, body: Ok(b"no json".to_vec()) })],
        ] {
            let (reader, _) = account(folder.path(), "2999-01-01T00:00:00Z", answers);
            assert_eq!(reader.read_rate_limits(None), no_usage());
        }
        let missing = AntigravityAccount { token_file: folder.path().join("none"), http: Arc::new(Server::default()) };
        assert_eq!(missing.read_rate_limits(None), no_usage());
    }

    #[test]
    fn the_page_of_the_check_is_only_a_google_account_page() {
        let folder = tempfile::tempdir().unwrap();
        let link = |tiers: Value| {
            let (reader, _) = account(folder.path(), "2999-01-01T00:00:00Z", vec![ok(json!({ "ineligibleTiers": tiers }))]);
            reader.read_validation_link()
        };
        let page = "https://accounts.google.com/signin/continue?x=1";
        let tier = |reason: &str, url: &str| json!({ "reasonCode": reason, "validationUrl": url });
        assert_eq!(link(json!([tier("OTHER", page), tier(VALIDATION_REQUIRED, page)])).as_deref(), Some(page));
        assert_eq!(link(json!([tier("OTHER", page)])), None);
        assert_eq!(link(json!([tier(VALIDATION_REQUIRED, "http://accounts.google.com/x")])), None);
        assert_eq!(link(json!([tier(VALIDATION_REQUIRED, "https://accounts.google.com.example.com/x")])), None);
    }

    #[test]
    fn a_test_server_must_be_on_this_computer() {
        let url = |url: &str| local_test_url(Some(url.into()));
        assert_eq!(url("http://127.0.0.1:8080/v1//").as_deref(), Some("http://127.0.0.1:8080/v1"));
        assert_eq!(url("http://[::1]:9").as_deref(), Some("http://[::1]:9"));
        assert_eq!(url("https://127.0.0.1"), None);
        assert_eq!(url("http://example.com"), None);
        assert_eq!(local_test_url(None), None);
    }
}
