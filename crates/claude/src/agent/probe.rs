//! The checks before any thread exists: `account/read` (`#readAccountEffect`, `#readAuthStatusEffect`,
//! `#billsOwnApiKey`) and `model/list` (`#listModelsEffect`, `#probeOptionsEffect`).
//!
//! `account/read` reads the stored sign-in of Claude ([`super::stored_sign_in`]) and asks the CLI
//! (`claude auth status --json`) only when there is none.

use super::options::{self, CODEBOT_CLAUDE_CLIENT, env_get, env_set};
use super::private_files::PrivateFile;
use super::stored_sign_in::{Machine, SystemCredentialStore, UnreadableSignIn, os_user, read_claude_stored_sign_in};
use super::{ClaudeAgentClient, ClaudeFailure, Inner, now_ms, other};
use crate::launch::{Launch, cli_spawn_target};
use crate::lock::Platform;
use crate::spawn_plan::{self, J};
use serde_json::{Map, Value, json};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{LazyLock, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

const AUTH_STATUS_TIMEOUT: Duration = Duration::from_secs(20);
const CLAUDE_FAST_SERVICE_TIER: &str = "fast";
/// `defaultProviderModel("claude")`: the model of the unscoped usage read (it sets the weekly window of the pushed limits).
pub const DEFAULT_MODEL: &str = "claude-haiku-5-5";
const API_KEY_ACCOUNT_TYPE: &str = "claude-api-key";
const CLI_API_KEY_ACCOUNT_TYPE: &str = "claude-cli-api-key";

/// Closes a probe query when the read ends, fails, times out or is dropped (the usage gate drops a read at its deadline).
struct CloseOnDrop(std::sync::Arc<super::query::Query>);

impl Drop for CloseOnDrop {
    fn drop(&mut self) {
        self.0.close();
    }
}

fn plain_number(value: Option<&Value>) -> Option<f64> {
    value.and_then(Value::as_f64).filter(|number| number.is_finite())
}

fn plain_text(value: Option<&Value>) -> Option<String> {
    value.and_then(Value::as_str).map(str::trim).filter(|text| !text.is_empty()).map(str::to_string)
}

fn js_number(x: f64) -> Value {
    if x.fract() == 0.0 && x.abs() < 9.0e15 { json!(x as i64) } else { json!(x) }
}

/// `claudeUsageWindow(value, windowDurationMins)`: `utilization` is already a percentage.
fn usage_window(value: Option<&Value>, minutes: i64) -> Option<Value> {
    let window = value?.as_object()?;
    let used = plain_number(window.get("utilization")).or_else(|| plain_number(window.get("percent")))?;
    let reset = plain_text(window.get("resets_at")).or_else(|| plain_text(window.get("resetsAt")));
    let resets_at = reset
        .and_then(|text| codebot_workflows::jsdate::parse_local(&text))
        .map_or(Value::Null, |ms| js_number(ms as f64 / 1_000.0));
    Some(json!({ "usedPercent": js_number(used), "windowDurationMins": minutes, "resetsAt": resets_at }))
}

/// `claudeWeeklyKey(rateLimits, model)`: the weekly window of the model family, else the whole week.
fn weekly_key(rate_limits: &Map<String, Value>, model: Option<&str>) -> &'static str {
    let name = model.unwrap_or_default().to_lowercase();
    let family = if name.contains("opus") {
        Some("seven_day_opus")
    } else if name.contains("sonnet") {
        Some("seven_day_sonnet")
    } else {
        None
    };
    family.filter(|key| usage_window(rate_limits.get(*key), 10_080).is_some()).unwrap_or("seven_day")
}

const ALL_MODELS_GROUP: &str = "All models";
const MAX_MODEL_WINDOWS: usize = 8;

fn model_window(name: Option<&Value>, window: &Value) -> Option<(String, Value)> {
    Some((plain_text(name)?, usage_window(Some(window), 10_080)?))
}

fn model_windows(rate_limits: &Map<String, Value>) -> Vec<(String, Value)> {
    let rows = |key: &str| rate_limits.get(key).and_then(Value::as_array).cloned().unwrap_or_default();
    let mut windows: Vec<(String, Value)> =
        rows("model_scoped").iter().filter_map(|row| model_window(row.get("display_name"), row)).collect();
    if windows.is_empty() {
        windows = rows("limits")
            .iter()
            .filter(|row| row.get("kind").and_then(Value::as_str) == Some("weekly_scoped"))
            .filter_map(|row| model_window(row.pointer("/scope/model/display_name"), row))
            .collect();
    }
    windows.truncate(MAX_MODEL_WINDOWS);
    windows
}

fn usage_groups(rate_limits: &Map<String, Value>) -> Option<Value> {
    let models = model_windows(rate_limits);
    if models.is_empty() {
        return None;
    }
    let all = json!({
        "name": ALL_MODELS_GROUP,
        "models": [],
        "primary": usage_window(rate_limits.get("five_hour"), 300),
        "secondary": usage_window(rate_limits.get("seven_day"), 10_080),
    });
    let scoped = models.into_iter().map(|(name, window)| json!({ "name": name, "models": [], "primary": null, "secondary": window }));
    Some(std::iter::once(all).chain(scoped).collect())
}

/// `claudeRateLimits(value, model)`: the answer of the `get_usage` control as `account/rateLimits/read`.
fn claude_rate_limits(usage: &Value, model: Option<&str>) -> Value {
    let none = json!({ "rateLimits": null, "rateLimitsByLimitId": null });
    let Some(limits) = usage.get("rate_limits").and_then(Value::as_object).filter(|_| usage.get("rate_limits_available") == Some(&json!(true)))
    else {
        return none;
    };
    let primary = usage_window(limits.get("five_hour"), 300);
    let secondary = usage_window(limits.get(weekly_key(limits, model)), 10_080);
    if primary.is_none() && secondary.is_none() {
        return none;
    }
    let mut answer = json!({
        "rateLimits": { "limitId": "claude", "primary": primary, "secondary": secondary },
        "rateLimitsByLimitId": null,
    });
    if let Some(groups) = usage_groups(limits) {
        answer["groups"] = groups;
    }
    answer
}

fn platform() -> Platform {
    if cfg!(windows) {
        Platform::Windows
    } else if cfg!(target_os = "macos") {
        Platform::Darwin
    } else {
        Platform::Linux
    }
}

/// `parseAuthStatus`: a JSON object with a boolean `loggedIn`.
fn parse_auth_status(stdout: &str) -> Option<Map<String, Value>> {
    match serde_json::from_str::<Value>(stdout).ok()? {
        Value::Object(status) if status.get("loggedIn").is_some_and(Value::is_boolean) => Some(status),
        _ => None,
    }
}

fn text_of(status: &Map<String, Value>, key: &str) -> Option<String> {
    status.get(key).and_then(Value::as_str).map(str::to_string)
}

fn logged_in(status: &Map<String, Value>) -> bool {
    status.get("loggedIn") == Some(&Value::Bool(true))
}

/// The key that a sign-in to the Anthropic Console made. A plan comes before it.
const CONSOLE_KEY_SOURCE: &str = "/login managed key";

/// Whether the person pays for each request of this sign-in (an API key, or a cloud provider), and not with a plan.
/// Claude Code uses a key also when it is signed in to a plan.
fn pays_per_use(status: &Map<String, Value>) -> bool {
    let key = match text_of(status, "apiKeySource").as_deref() {
        None | Some("" | "none") => false,
        Some(CONSOLE_KEY_SOURCE) => text_of(status, "subscriptionType").is_none(),
        Some(_) => true,
    };
    let method = text_of(status, "authMethod");
    key || matches!(method.as_deref(), Some("api_key" | "api_key_helper" | "third_party"))
        || text_of(status, "apiProvider").is_some_and(|provider| provider != "firstParty")
}

/// `lastAuthStatuses`: the sign-in that was read last in each configuration folder, without the API key of the app.
static LAST_SIGN_INS: LazyLock<Mutex<HashMap<PathBuf, Map<String, Value>>>> = LazyLock::new(Mutex::default);

fn last_sign_ins() -> MutexGuard<'static, HashMap<PathBuf, Map<String, Value>>> {
    LAST_SIGN_INS.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Inner {
    fn keep_sign_in(&self, status: &Map<String, Value>) {
        last_sign_ins().insert(self.config_directory(), status.clone());
    }

    fn last_sign_in(&self) -> Option<Map<String, Value>> {
        last_sign_ins().get(&self.config_directory()).cloned()
    }

    /// `#onClaudeAccount`: the chats run on a Claude account, not on an API key or a cloud provider.
    pub(super) fn on_claude_account(&self) -> bool {
        self.last_sign_in().is_some_and(|last| logged_in(&last) && text_of(&last, "authMethod").as_deref() == Some("claude.ai"))
    }

    /// `#decideApiKey`: a chat that starts before this client read its account goes by the last known sign-in.
    pub(super) fn decide_api_key(&self) {
        if self.lock().account_read || self.host.fallback_api_key().is_none_or(|key| key.is_empty()) {
            return;
        }
        if let Some(last) = self.last_sign_in() {
            self.lock().on_api_key = !logged_in(&last);
        }
    }
}

/// `readClaudeStoredSignIn(environment)`; the read of the Keychain waits for another program.
async fn stored_sign_in(environment: &[(String, String)], home: PathBuf) -> Result<Option<Map<String, Value>>, UnreadableSignIn> {
    let env: HashMap<String, String> = environment.iter().cloned().collect();
    let read = move || {
        let user = os_user();
        let machine = Machine { env: &env, home: &home, os_user: user.as_deref(), platform: platform(), now_ms: now_ms() as f64 };
        read_claude_stored_sign_in(&machine, &SystemCredentialStore)
    };
    tokio::task::spawn_blocking(read).await.unwrap_or(Err(UnreadableSignIn))
}

impl ClaudeAgentClient {
    /// `#readAuthStatusEffect(withApiKey, timeoutMs)`.
    async fn read_auth_status(&self, with_api_key: bool, timeout: Duration) -> Result<Map<String, Value>, ClaudeFailure> {
        let inner = &self.inner;
        let mut env = inner.claude_environment();
        for (key, value) in inner.environment(with_api_key) {
            env_set(&mut env, &key, &value);
        }
        let mut unreadable = false;
        if !with_api_key {
            match stored_sign_in(&env, inner.host.os_home()).await {
                Ok(Some(stored)) => {
                    inner.keep_sign_in(&stored);
                    return Ok(stored);
                }
                Ok(None) => {}
                Err(UnreadableSignIn) => unreadable = true,
            }
        }
        let argv = ["auth".to_string(), "status".to_string(), "--json".to_string()];
        let target = cli_spawn_target(&inner.cli.executable, &argv, platform(), None);
        let mut command = tokio::process::Command::new(&target.command);
        // The line for cmd.exe (an npm `claude.cmd`) has its quotes already: a second quoting makes cmd.exe refuse it.
        #[cfg(windows)]
        {
            if target.windows_verbatim {
                for argument in &target.args {
                    command.raw_arg(argument);
                }
            } else {
                command.args(&target.args);
            }
            command.creation_flags(0x0800_0000);
        }
        #[cfg(not(windows))]
        command.args(&target.args);
        command.env_clear().envs(env).stdin(std::process::Stdio::null()).kill_on_drop(true);
        let outcome = tokio::time::timeout(timeout, command.output()).await;
        let (stdout, failure) = match outcome {
            Err(_) => return Err(ClaudeFailure::Timeout { method: "account/read".into() }),
            Ok(Err(error)) => (String::new(), Some(error.to_string())),
            Ok(Ok(output)) => {
                let failure = (!output.status.success()).then(|| format!("Command failed: {}", target.command));
                (String::from_utf8_lossy(&output.stdout).into_owned(), failure)
            }
        };
        let status = parse_auth_status(&stdout);
        if let Some(status) = status
            && (failure.is_none() || status.get("loggedIn") == Some(&Value::Bool(false)))
        {
            if unreadable && !logged_in(&status) && inner.last_sign_in().is_some_and(|last| logged_in(&last)) {
                return Err(other("The stored sign-in of Claude could not be read."));
            }
            if !with_api_key {
                inner.keep_sign_in(&status);
            }
            return Ok(status);
        }
        if let Some(failure) = failure {
            return Err(other(failure));
        }
        tracing::warn!(output_length = stdout.len(), "Claude exited signed in with an unreadable sign-in status.");
        let last = if with_api_key { None } else { inner.last_sign_in().filter(logged_in) };
        Ok(last.unwrap_or_else(|| Map::from_iter([("loggedIn".to_string(), Value::Bool(true))])))
    }

    /// `#billsOwnApiKey(status)`.
    fn bills_own_api_key(&self, status: &Map<String, Value>) -> bool {
        let source = status.get("apiKeySource").and_then(Value::as_str);
        if !matches!(source, Some("ANTHROPIC_API_KEY" | "apiKeyHelper")) {
            return false;
        }
        if status.get("apiProvider").is_some_and(|provider| provider.as_str() != Some("firstParty")) {
            return false;
        }
        if !matches!(status.get("authMethod").and_then(Value::as_str), Some("api_key" | "api_key_helper")) {
            return false;
        }
        let own = self.inner.environment(false);
        let mut env = self.inner.claude_environment();
        for (key, value) in &own {
            env_set(&mut env, key, value);
        }
        if env_get(&own, "ANTHROPIC_API_KEY").is_some_and(|key| !key.is_empty())
            || env_get(&env, "ANTHROPIC_BASE_URL").is_some_and(|url| !url.is_empty())
        {
            return false;
        }
        let config = env_get(&env, "CLAUDE_CONFIG_DIR")
            .filter(|dir| !dir.is_empty())
            .map(std::path::PathBuf::from)
            .unwrap_or_else(|| self.inner.host.os_home().join(".claude"));
        let settings = options::read_settings_file(&config.join("settings.json"));
        !settings
            .get("env")
            .and_then(Value::as_object)
            .and_then(|env| env.get("ANTHROPIC_BASE_URL"))
            .is_some_and(|url| !matches!(url, Value::Null | Value::Bool(false)) && url.as_str() != Some(""))
    }

    /// `account/read`.
    pub(super) async fn read_account(&self, timeout: Option<Duration>) -> Result<Value, ClaudeFailure> {
        let wait = timeout.unwrap_or_default().max(AUTH_STATUS_TIMEOUT);
        let mut status = self.read_auth_status(false, wait).await?;
        let on_api_key = !logged_in(&status) && self.inner.host.fallback_api_key().is_some_and(|key| !key.is_empty());
        if on_api_key {
            status = self.read_auth_status(true, wait).await?;
        }
        let on_api_key = on_api_key && logged_in(&status);
        let cli_api_key = logged_in(&status) && !on_api_key && self.bills_own_api_key(&status);
        {
            let mut state = self.inner.lock();
            state.on_api_key = on_api_key;
            state.account_read = true;
            state.cli_api_key = cli_api_key;
        }
        if !logged_in(&status) {
            return Ok(json!({ "account": null, "requiresOpenaiAuth": false }));
        }
        let kind = if on_api_key {
            API_KEY_ACCOUNT_TYPE
        } else if cli_api_key {
            CLI_API_KEY_ACCOUNT_TYPE
        } else {
            "claude"
        };
        let mut account = json!({
            "type": kind,
            "email": text_of(&status, "email"),
            "planType": text_of(&status, "subscriptionType"),
            "organization": text_of(&status, "orgId"),
        });
        if on_api_key || pays_per_use(&status) {
            account["paysPerUse"] = json!(true);
        }
        Ok(json!({ "account": account, "requiresOpenaiAuth": false }))
    }

    /// `#probeOptionsEffect`: the options of a query that only asks questions (no thread, nothing saved), with the file that
    /// has the sign-in settings of the user. The file must stay as long as the query runs.
    fn signed_in_probe_options(&self) -> (J, Vec<(String, String)>, Option<PrivateFile>) {
        let inner = &self.inner;
        let (mut options, env) = self.probe_options();
        if inner.host.user_setup() {
            return (options, env, None);
        }
        let file = options::read_settings_file(&inner.config_directory().join("settings.json"));
        let environment = inner.host.agent_environment();
        let sign_in = options::without_replaced_gateway(options::sign_in_settings(&file), environment.as_deref());
        if sign_in.is_empty() {
            return (options, env, None);
        }
        let without = "Claude checks its models and usage without the sign-in settings.";
        let file = inner.private_file("claude-settings", "probe", &Value::Object(sign_in).to_string(), without);
        if let Some(file) = &file {
            options.set("settings", J::Str(file.path()));
        }
        (options, env, file)
    }

    /// The options of a query that only asks questions, without a sign-in from the settings of the user.
    pub(super) fn probe_options(&self) -> (J, Vec<(String, String)>) {
        let inner = &self.inner;
        let user_setup = inner.host.user_setup();
        let on_api_key = inner.lock().on_api_key;
        let mut env = inner.claude_environment();
        for (key, value) in inner.environment(on_api_key) {
            env_set(&mut env, &key, &value);
        }
        for (key, value) in CODEBOT_CLAUDE_CLIENT {
            env_set(&mut env, key, value);
        }
        if env_get(&env, "ANTHROPIC_API_KEY").is_some_and(|key| !key.is_empty()) {
            env_set(&mut env, "CLAUDE_CODE_ENTRYPOINT", "sdk-ts");
        }
        let sources: Vec<&str> = if user_setup { vec!["user", "project", "local"] } else { Vec::new() };
        let cwd = std::env::current_dir().map(|dir| dir.to_string_lossy().into_owned()).unwrap_or_default();
        let mut entries: Vec<(&str, J)> = vec![("cwd", J::Str(cwd))];
        entries.push(("pathToClaudeCodeExecutable", J::Str(inner.cli.executable.clone())));
        entries.push(("settingSources", J::Arr(sources.into_iter().map(|s| J::Str(s.into())).collect())));
        entries.push(("mcpServers", J::Obj(Vec::new())));
        entries.push(("strictMcpConfig", J::Bool(true)));
        entries.push(("persistSession", J::Bool(false)));
        entries.push(("env", J::Obj(env.iter().map(|(k, v)| (k.clone(), J::Str(v.clone()))).collect())));
        (J::Obj(entries.into_iter().map(|(key, value)| (key.to_string(), value)).collect()), env)
    }

    /// `codebot/slashCommands/probe` (`#probeCommandsEffect`): the built-in commands of the installed CLI, read from the
    /// initialize answer of a query that sends no prompt, in an empty temporary folder with no setting sources
    /// (`claudeCommandProbeOptions`), so the list has no project or user commands.
    pub(super) async fn probe_commands(&self, timeout: Option<Duration>) -> Result<Value, ClaudeFailure> {
        let (options, env, _settings) = self.signed_in_probe_options();
        let folder = std::env::temp_dir().join(format!("codebot-slash-probe-{}", super::new_uuid()));
        std::fs::create_dir_all(&folder).map_err(|error| other(error.to_string()))?;
        let options = match options {
            J::Obj(entries) => J::Obj(
                entries
                    .into_iter()
                    .map(|(key, value)| match key.as_str() {
                        "cwd" => (key, J::Str(folder.to_string_lossy().into_owned())),
                        "settingSources" => (key, J::Arr(Vec::new())),
                        _ => (key, value),
                    })
                    .collect(),
            ),
            other => other,
        };
        let result = async {
            let spawn = spawn_plan::plan(&options, &env).map_err(other)?;
            if !self.running() {
                return Err(other("Claude Agent SDK is not running."));
            }
            let (query, _outputs) = super::query::Query::start(spawn, Launch::Direct);
            let _close = CloseOnDrop(std::sync::Arc::clone(&query));
            let wait = timeout.unwrap_or(Duration::from_secs(60));
            let answer = tokio::time::timeout(wait, query.initialization())
                .await
                .map_err(|_| ClaudeFailure::Timeout { method: "codebot/slashCommands/probe".into() })?
                .map_err(other)?;
            let version = plain_text(answer.get("claude_code_version")).filter(|version| version.len() <= 80);
            let commands = crate::slash::decode_claude_slash_commands(answer.get("commands").unwrap_or(&Value::Null));
            Ok(json!({ "engineVersion": version, "commands": commands }))
        }
        .await;
        let _ = std::fs::remove_dir_all(&folder);
        result
    }

    /// `model/list`: the models of the answer to the initialize control of a query that sends no prompt.
    pub(super) async fn list_models(&self, timeout: Option<Duration>) -> Result<Value, ClaudeFailure> {
        let (options, env, _settings) = self.signed_in_probe_options();
        let spawn = spawn_plan::plan(&options, &env).map_err(other)?;
        if !self.running() {
            return Err(other("Claude Agent SDK is not running."));
        }
        let (query, _outputs) = super::query::Query::start(spawn, Launch::Direct);
        let _close = CloseOnDrop(query.clone());
        let answer = match timeout {
            Some(wait) => tokio::time::timeout(wait, query.initialization())
                .await
                .map_err(|_| ClaudeFailure::Timeout { method: "model/list".into() })?,
            None => query.initialization().await,
        };
        let answer = answer.map_err(other)?;
        let discovered = answer.get("models").and_then(Value::as_array).cloned().unwrap_or_default();
        let mut seen: Vec<(String, Value)> = Vec::new();
        for model in discovered {
            let value = model.get("value").and_then(Value::as_str).unwrap_or_default().trim().to_string();
            let resolved = model.get("resolvedModel").and_then(Value::as_str).map(|id| id.trim().to_string()).unwrap_or_default();
            let id = if resolved.is_empty() { value } else { resolved };
            if id.is_empty() || seen.iter().any(|(known, _)| *known == id) {
                continue;
            }
            seen.push((id, model));
        }
        let mut capabilities = std::collections::HashMap::new();
        let mut sdk_values = Vec::new();
        let mut result = Vec::new();
        for (id, model) in &seen {
            let mut efforts: Vec<String> = Vec::new();
            for effort in model.get("supportedEffortLevels").and_then(Value::as_array).into_iter().flatten() {
                if let Some(effort) = effort.as_str().filter(|effort| options::CLAUDE_EFFORTS.contains(effort))
                    && !efforts.iter().any(|known| known == effort)
                {
                    efforts.push(effort.to_string());
                }
            }
            if efforts.is_empty() {
                efforts.push("medium".into());
            }
            let default = if efforts.iter().any(|effort| effort == "high") { "high".to_string() } else { efforts[0].clone() };
            capabilities.insert(
                id.clone(),
                if model.get("supportsEffort") == Some(&Value::Bool(false)) { None } else { Some((efforts.clone(), default.clone())) },
            );
            let value = model.get("value").and_then(Value::as_str).unwrap_or_default().trim();
            sdk_values.push((id.clone(), if value == "default" || value.is_empty() { id.clone() } else { value.to_string() }));
            let mut listed = efforts.clone();
            if listed.iter().any(|effort| effort == options::CLAUDE_ULTRACODE_EFFORT) {
                listed.push("ultra".into());
            }
            let mut entry = Map::new();
            entry.insert("model".into(), json!(id));
            entry.insert("displayName".into(), model.get("displayName").cloned().unwrap_or(Value::Null));
            entry.insert("defaultReasoningEffort".into(), json!(default));
            entry.insert(
                "supportedReasoningEfforts".into(),
                Value::Array(listed.iter().map(|effort| json!({ "reasoningEffort": effort })).collect()),
            );
            if model.get("supportsFastMode").is_some_and(|fast| !matches!(fast, Value::Null | Value::Bool(false))) {
                entry.insert("serviceTiers".into(), json!([{ "id": CLAUDE_FAST_SERVICE_TIER, "name": "Fast" }]));
            }
            result.push(Value::Object(entry));
        }
        {
            let mut state = self.inner.lock();
            state.effort_capabilities = capabilities;
            state.model_sdk_values = sdk_values.clone();
            state.listed_models.extend(sdk_values.into_iter().map(|(id, _)| id));
        }
        Ok(json!({ "data": result }))
    }

    /// `account/rateLimits/read` (`#readUsageEffect`): the plan windows that the CLI reads for a query that sends no
    /// prompt (the `get_usage` control of the SDK; the CLI asks claude.ai with its own sign-in).
    pub(super) async fn read_usage(&self, model: Option<&str>, timeout: Option<Duration>) -> Result<Value, ClaudeFailure> {
        let (options, env, _settings) = self.signed_in_probe_options();
        let spawn = spawn_plan::plan(&options, &env).map_err(other)?;
        if !self.running() {
            return Err(other("Claude Agent SDK is not running."));
        }
        let wait = timeout.unwrap_or_else(|| self.inner.host.request_timeout());
        let (query, _outputs) = super::query::Query::start(spawn, Launch::Direct);
        let _close = CloseOnDrop(query.clone());
        let usage = tokio::time::timeout(wait, query.control(json!({ "subtype": "get_usage", "skip_behaviors": true }), wait + Duration::from_secs(1)))
            .await
            .map_err(|_| ClaudeFailure::Timeout { method: "account/rateLimits/read".into() })?
            .map_err(other)?;
        if usage.get("rate_limits_available") == Some(&json!(true)) && !usage.get("rate_limits").is_some_and(Value::is_object) {
            return Err(other("Claude could not read the plan usage."));
        }
        if model == Some(DEFAULT_MODEL)
            && let Some(limits) = usage.get("rate_limits").and_then(Value::as_object)
        {
            self.inner.lock().weekly_limit_key = weekly_key(limits, model).to_string();
        }
        Ok(claude_rate_limits(&usage, model))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The answers of `claude auth status --json` 2.1.353.
    #[test]
    fn a_sign_in_that_costs_money_for_each_request_is_known() {
        let paid = |status: Value| pays_per_use(status.as_object().unwrap());
        let key = |source: &str| json!({ "loggedIn": true, "authMethod": "api_key", "apiProvider": "firstParty", "apiKeySource": source });
        assert!(paid(key("ANTHROPIC_API_KEY")));
        assert!(paid(json!({ "loggedIn": true, "authMethod": "api_key_helper", "apiProvider": "firstParty", "apiKeySource": "apiKeyHelper" })));
        assert!(paid(json!({ "loggedIn": true, "authMethod": "third_party", "apiProvider": "bedrock" })));
        let signed_in = |plan: Value, source: Value| {
            json!({ "loggedIn": true, "authMethod": "claude.ai", "apiProvider": "firstParty", "subscriptionType": plan, "apiKeySource": source })
        };
        assert!(!paid(signed_in(json!("max"), Value::Null)));
        assert!(!paid(signed_in(json!("max"), json!(CONSOLE_KEY_SOURCE))));
        assert!(paid(signed_in(Value::Null, json!(CONSOLE_KEY_SOURCE))));
        assert!(paid(signed_in(json!("max"), json!("ANTHROPIC_API_KEY"))), "a key is used before the plan");
        // A sign-in that says nothing about a key stays in the pool.
        assert!(!paid(json!({ "loggedIn": true, "authMethod": "claude.ai", "email": "a@b.c" })));
        assert!(!paid(json!({ "loggedIn": true, "authMethod": "oauth_token", "apiProvider": "firstParty" })));
        assert!(!paid(json!({ "loggedIn": true })));
    }
}
