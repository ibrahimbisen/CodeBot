//! The usage reads of the provider runtime: `ProviderRuntime.usage(scope, only)`, `#refreshUsage` and the kept
//! readings (`#lastUsage`, `#usageUnreported`, `#usageReadFailed`, `#usageForgets`, the `UsageReadGate`s), with
//! `normalizeAccountUsage` (`src/backend/agent/account-usage.ts`) and `UsageReadGate`
//! (`src/backend/agent/usage-read-gate.ts`).
//!
//! Not here (each answers as a runtime without the part): the Codex route read (`readCodexRoutesToOpenai`: the usage is
//! read as for a ChatGPT route), and the Cursor read (`readCursorUsage`: no Rust port, so Cursor has no own reading).
//! The limits of the unscoped read come back in picker order (TS: the order the reads finish).
use super::{ProviderError, ProviderRuntime, lock};
use crate::providers::cli::CliInfo;
use crate::providers::client::{ClientFailure, ClientHandle};
use crate::providers::{BoxFuture, drivers};
use serde_json::{Map, Value, json};
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

const ACCOUNT_USAGE_READ_TIMEOUT: Duration = Duration::from_millis(30_000);
const USAGE_READ_INTERVAL_MS: f64 = 4.0 * 60_000.0;
const USAGE_RETRY_MS: f64 = 5.0 * 60_000.0;
const USAGE_RETRY_MAX_MS: f64 = 60.0 * 60_000.0;
const MAX_USAGE_GROUPS: usize = 16;
const IDENTIFIER_LIMIT: usize = 128;
const CODEX_MODEL_PROVIDER_ACCOUNT_TYPE: &str = "codex-model-provider";

fn now_ms() -> f64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0.0, |elapsed| elapsed.as_millis() as f64)
}

pub(super) fn now_seconds() -> i64 {
    (now_ms() / 1_000.0) as i64
}

// ---------------------------------------------------------------- normalizeAccountUsage

/// `finiteNumberOrNull(value)`: the JSON number as it is, else `null`.
fn number_or_null(value: Option<&Value>) -> Value {
    match value {
        Some(number @ Value::Number(_)) => number.clone(),
        _ => Value::Null,
    }
}

/// `normalizeUsageWindow(window)`.
fn normalize_window(window: Option<&Value>) -> Value {
    let Some(window) = window.and_then(Value::as_object) else { return Value::Null };
    let Some(used) = window.get("usedPercent").and_then(Value::as_f64) else { return Value::Null };
    let used_percent = if (0.0..=100.0).contains(&used) {
        window["usedPercent"].clone()
    } else if used < 0.0 {
        json!(0)
    } else {
        json!(100)
    };
    json!({
        "usedPercent": used_percent,
        "windowDurationMins": number_or_null(window.get("windowDurationMins")),
        "resetsAt": number_or_null(window.get("resetsAt")),
    })
}

fn head(text: &str) -> String {
    codebot_runtime::js_text::utf16_head(text, IDENTIFIER_LIMIT).to_string()
}

/// `normalizeUsageGroup(group)`.
fn normalize_group(group: &Value) -> Value {
    let models: Vec<Value> = group
        .get("models")
        .and_then(Value::as_array)
        .map(|models| models.iter().take(MAX_USAGE_GROUPS).map(|m| json!(head(m.as_str().unwrap_or_default()))).collect())
        .unwrap_or_default();
    json!({
        "name": head(group.get("name").and_then(Value::as_str).unwrap_or_default()),
        "models": models,
        "primary": normalize_window(group.get("primary")),
        "secondary": normalize_window(group.get("secondary")),
    })
}

/// `normalizeAccountLimit(id, limit)`.
fn normalize_limit(id: &str, limit: &Value) -> Map<String, Value> {
    let mut out = Map::new();
    out.insert("id".into(), limit.get("limitId").filter(|v| !v.is_null()).cloned().unwrap_or_else(|| json!(id)));
    out.insert("primary".into(), normalize_window(limit.get("primary")));
    out.insert("secondary".into(), normalize_window(limit.get("secondary")));
    if let Some(credits) = limit.get("credits") {
        let available = credits.get("available").filter(|v| !v.is_null()).cloned().unwrap_or(json!(false));
        out.insert("creditsAvailable".into(), available);
    }
    out
}

fn truthy_object(value: &Value) -> bool {
    value.is_object()
}

/// `selectModelRateLimits(entries, model, fallback)`.
fn select_model_limits(entries: &[(String, Value)], model: &str, fallback: Option<(String, Value)>) -> Vec<(String, Value)> {
    let wanted = codebot_runtime::js_text::js_trim(model).to_lowercase();
    let matches = |candidate: Option<&Value>| {
        candidate.and_then(Value::as_str).is_some_and(|text| codebot_runtime::js_text::js_trim(text).to_lowercase() == wanted)
    };
    let specific: Vec<(String, Value)> = entries
        .iter()
        .filter(|(_, limit)| matches(limit.get("limitName")) || matches(limit.get("normalModelSlug")))
        .cloned()
        .collect();
    if !specific.is_empty() {
        return specific;
    }
    if let Some(fallback) = fallback {
        return vec![fallback];
    }
    entries
        .iter()
        .filter(|(id, limit)| id == "codex" || limit.get("limitId").and_then(Value::as_str) == Some("codex"))
        .cloned()
        .collect()
}

/// `normalizeAccountUsage(rateLimits, model?)`.
pub fn normalize_account_usage(rate_limits: &Value, model: Option<&str>) -> Value {
    let entries: Vec<(String, Value)> = rate_limits
        .get("rateLimitsByLimitId")
        .and_then(Value::as_object)
        .map(|map| map.iter().filter(|(_, limit)| truthy_object(limit)).map(|(k, v)| (k.clone(), v.clone())).collect())
        .unwrap_or_default();
    let fallback = rate_limits.get("rateLimits").filter(|limits| truthy_object(limits)).map(|limits| {
        (limits.get("limitId").and_then(Value::as_str).unwrap_or("codex").to_string(), limits.clone())
    });
    let selected = match model.filter(|model| !model.is_empty()) {
        Some(model) => select_model_limits(&entries, model, fallback),
        None => match fallback {
            Some(fallback) => vec![fallback],
            None => entries,
        },
    };
    let mut limits: Vec<Map<String, Value>> = selected.iter().map(|(id, limit)| normalize_limit(id, limit)).collect();
    if limits.len() == 1 {
        let groups: Vec<Value> = rate_limits
            .get("groups")
            .and_then(Value::as_array)
            .map(|groups| groups.iter().take(MAX_USAGE_GROUPS).map(normalize_group).collect())
            .unwrap_or_default();
        if !groups.is_empty() {
            limits[0].insert("groups".into(), Value::Array(groups));
        }
        if let Some(shared) = rate_limits.get("sharedQuotaWith").filter(|v| js_truthy(v)) {
            limits[0].insert("sharedQuotaWith".into(), shared.clone());
        }
        let tertiary = normalize_window(rate_limits.get("tertiary"));
        if !tertiary.is_null() {
            limits[0].insert("tertiary".into(), tertiary);
        }
    }
    json!({ "limits": limits.into_iter().map(Value::Object).collect::<Vec<_>>() })
}

fn js_truthy(value: &Value) -> bool {
    match value {
        Value::Null | Value::Bool(false) => false,
        Value::String(text) => !text.is_empty(),
        Value::Number(number) => number.as_f64().is_some_and(|n| n != 0.0),
        _ => true,
    }
}

/// The windows of a limit and of its groups with a `resetsAt`.
fn reset_times(limit: &Value) -> Vec<f64> {
    let groups = limit.get("groups").and_then(Value::as_array).cloned().unwrap_or_default();
    std::iter::once(limit.clone())
        .chain(groups)
        .flat_map(|group| {
            ["primary", "secondary", "tertiary"]
                .into_iter()
                .filter_map(|key| group.get(key).and_then(|w| w.get("resetsAt")).and_then(Value::as_f64))
                .collect::<Vec<_>>()
        })
        .collect()
}

/// `usageWindowHasReset(limit)`.
pub fn usage_window_has_reset(limit: &Value) -> bool {
    let now = now_ms() / 1_000.0;
    reset_times(limit).into_iter().any(|resets_at| resets_at <= now)
}

/// `usageWindowResetSince(limit, sinceMs)`.
pub fn usage_window_reset_since(limit: &Value, since_ms: f64) -> bool {
    let now = now_ms() / 1_000.0;
    let since = since_ms / 1_000.0;
    reset_times(limit).into_iter().any(|resets_at| resets_at > since && resets_at <= now)
}

// ---------------------------------------------------------------- UsageReadGate

#[derive(Default)]
struct GateState {
    next_read_at: f64,
    read_at: f64,
    failures: u32,
    generation: u64,
}

/// `UsageReadGate`: paces the reads of one provider (one every 4 minutes, a back-off after failures).
#[derive(Default)]
pub struct UsageReadGate {
    lock: tokio::sync::Mutex<()>,
    state: Mutex<GateState>,
}

impl UsageReadGate {
    /// `run({ read, kept, stale })`.
    pub async fn run<F>(
        &self,
        read: F,
        kept: impl FnOnce() -> Option<Value>,
        stale: impl FnOnce(f64) -> bool,
    ) -> Result<Option<Value>, ProviderError>
    where
        F: std::future::Future<Output = Result<Option<Value>, ProviderError>>,
    {
        let _permit = self.lock.lock().await;
        let (generation, started_at) = {
            let state = lock(&self.state);
            let due = now_ms() >= state.next_read_at || (state.failures == 0 && stale(state.read_at));
            if !due {
                drop(state);
                return Ok(kept());
            }
            (state.generation, now_ms())
        };
        match read.await {
            Ok(value) => {
                if lock(&self.state).generation == generation {
                    self.succeeded_at(started_at);
                }
                Ok(value)
            }
            Err(error) => {
                self.failed(generation);
                Err(error)
            }
        }
    }

    /// `unlessWaiting({ read, waiting })`.
    pub async fn unless_waiting<F>(&self, read: F, waiting: impl FnOnce() -> Value) -> Result<Value, ProviderError>
    where
        F: std::future::Future<Output = Result<Value, ProviderError>>,
    {
        let generation = {
            let state = lock(&self.state);
            if state.failures > 0 && now_ms() < state.next_read_at {
                drop(state);
                return Ok(waiting());
            }
            state.generation
        };
        match read.await {
            Ok(value) => {
                let mut state = lock(&self.state);
                if state.generation == generation {
                    state.failures = 0;
                }
                Ok(value)
            }
            Err(error) => {
                self.failed(generation);
                Err(error)
            }
        }
    }

    fn failed(&self, generation: u64) {
        let mut state = lock(&self.state);
        if state.generation != generation {
            return;
        }
        state.failures += 1;
        let wait = (USAGE_RETRY_MS * 2f64.powi(state.failures as i32 - 1)).min(USAGE_RETRY_MAX_MS);
        state.next_read_at = now_ms() + wait;
    }

    fn succeeded_at(&self, started_at: f64) {
        let mut state = lock(&self.state);
        state.failures = 0;
        state.read_at = started_at;
        state.next_read_at = now_ms() + USAGE_READ_INTERVAL_MS;
    }

    /// `succeeded()`.
    pub fn succeeded(&self) {
        self.succeeded_at(now_ms());
    }

    /// `reset()`.
    pub fn reset(&self) {
        let mut state = lock(&self.state);
        state.generation += 1;
        state.failures = 0;
        state.read_at = 0.0;
        state.next_read_at = 0.0;
    }
}

// ---------------------------------------------------------------- own reads

/// The direct usage reads of the providers that have no client for it (OpenCode Go, Kimi: `readOpenCodeGoUsage`,
/// `readKimiUsage`). `None` means no reader for the provider. The app reads the network; tests give fakes.
pub trait OwnUsageReads: Send + Sync {
    /// The raw `account/rateLimits/read` answer.
    fn read(&self, request: OwnUsageRequest) -> Option<BoxFuture<Result<Value, String>>>;
}

/// What an own read needs.
pub struct OwnUsageRequest {
    pub provider: String,
    pub api_key: Option<String>,
    /// `isPythonKimiCli(cli)`.
    pub kimi_python: bool,
    pub env: HashMap<String, String>,
    pub home: String,
}

/// The reads over the network.
pub struct NetworkUsageReads;

impl OwnUsageReads for NetworkUsageReads {
    fn read(&self, request: OwnUsageRequest) -> Option<BoxFuture<Result<Value, String>>> {
        let blocking: Box<dyn FnOnce() -> Result<Value, String> + Send> = match request.provider.as_str() {
            "opencode" => Box::new(move || {
                codebot_providers::opencode_usage::read_opencode_go_usage(
                    request.api_key.as_deref(),
                    &request.env,
                    &request.home,
                    &codebot_providers::opencode_usage::FetchGoUsage,
                )
            }),
            "kimi" => Box::new(move || {
                codebot_providers::kimi::read_kimi_usage(
                    request.kimi_python,
                    &request.env,
                    &request.home,
                    &codebot_providers::kimi::FetchHttp,
                )
            }),
            _ => return None,
        };
        Some(Box::pin(async move {
            tokio::task::spawn_blocking(blocking).await.map_err(|error| error.to_string())?
        }))
    }
}

// ---------------------------------------------------------------- the runtime's usage state

/// `#lastUsage`, `#usageUnreported`, `#usageReadFailed`, `#usageForgets`, `#usageGates`.
#[derive(Default)]
pub struct UsageState {
    last: HashMap<String, Value>,
    unreported: HashSet<String>,
    read_failed: HashSet<String>,
    /// The providers whose last read failed because the saved sign-in is expired or gone.
    sign_in_needed: HashSet<String>,
    forgets: HashMap<String, u64>,
    gates: HashMap<String, Arc<UsageReadGate>>,
    /// `#usageLimitRefreshes`: the clients with a read after a usage limit under way.
    limit_refreshes: HashSet<u64>,
    /// `#ownResetCredits`: the usage resets that the provider's own sign-in may use (`None`: the provider gave no
    /// number).
    own_reset_credits: HashMap<String, Option<f64>>,
    /// `#creditsAvailable`: the last `creditsAvailable` of each provider, to send `usage-credits-changed` on a change.
    credits_available: HashMap<String, Value>,
    released: HashMap<(String, String), Arc<ReleasedReading>>,
}

/// `#releasedUsage`: the last reading for one model of a provider that has no running process, and its pace.
#[derive(Default)]
struct ReleasedReading {
    gate: UsageReadGate,
    usage: Mutex<Option<Value>>,
}

/// `USAGE_RESET_PROVIDERS`.
const USAGE_RESET_PROVIDERS: [&str; 1] = ["codex"];
/// `PROVIDER_USAGE_RESET_OUTCOMES`.
const USAGE_RESET_OUTCOMES: [&str; 4] = ["reset", "nothingToReset", "noCredit", "alreadyRedeemed"];

pub(super) async fn consume_usage_reset(handle: &crate::providers::client::ClientHandle) -> Result<String, ProviderError> {
    let answer = handle
        .client
        .request("account/rateLimitResetCredit/consume", json!({ "idempotencyKey": uuid::Uuid::new_v4().to_string() }), None)
        .await
        .map_err(ProviderError::Client)?;
    answer
        .get("outcome")
        .and_then(Value::as_str)
        .filter(|outcome| USAGE_RESET_OUTCOMES.contains(outcome))
        .map(str::to_string)
        .ok_or_else(|| ProviderError::Other("Invalid rate limit reset outcome.".into()))
}

/// The scope of a read: the provider, model and account of an agent.
#[derive(Debug, Clone)]
pub struct UsageScope {
    pub provider: String,
    pub model: String,
    pub account_id: Option<String>,
}

/// `defaultUsageModel(provider)`.
pub fn default_usage_model(provider: &str) -> Option<String> {
    if provider == "codex" {
        return None;
    }
    Some(crate::contracts::default_provider_model(provider)).filter(|model| !model.is_empty()).map(str::to_string)
}

/// `accountUsageCoversModel(provider, model)`.
fn covers_model(provider: &str, model: &str) -> bool {
    match provider {
        "opencode" => model.to_lowercase().starts_with("opencode-go/"),
        "antigravity" => {
            let lower = model.to_lowercase();
            !(lower.starts_with("claude") || lower.starts_with("gpt"))
        }
        _ => true,
    }
}

/// `readFailedLimit(provider)`.
fn read_failed_limit(provider: &str, sign_in_needed: bool) -> Value {
    let mut limit = json!({ "id": provider, "primary": null, "secondary": null, "readFailed": true });
    if sign_in_needed {
        limit["signInRequired"] = json!(true);
    }
    limit
}

/// A read that failed because the saved sign-in is expired: the user must sign in again.
fn usage_sign_in_expired(error: &ProviderError) -> bool {
    error.message() == codebot_providers::kimi::EXPIRED
}

/// `usageReadRefused(error)`.
fn usage_read_refused(error: &ProviderError) -> bool {
    if matches!(error, ProviderError::Client(ClientFailure::Rpc { code: -32000, .. })) {
        return true;
    }
    let kind = crate::engine_routes::user_errors::classify_user_error(&Value::String(error.message()));
    matches!(kind, "auth" | "permission")
}

fn has_reading(limit: &Value) -> bool {
    limit.get("primary").is_some_and(|w| !w.is_null()) || limit.get("secondary").is_some_and(|w| !w.is_null())
}

fn timed_out() -> ProviderError {
    ProviderError::Other("Usage read timed out.".into())
}

pub(super) fn no_limits() -> Value {
    json!({ "limits": [] })
}

/// The raw answer of `account/rateLimits/read` for the model.
pub(super) async fn read_rate_limits(client: &ClientHandle, provider: &str, model: Option<&str>) -> Result<Value, ProviderError> {
    let params = match model {
        _ if provider == "codex" => Value::Null,
        Some(model) => json!({ "model": model }),
        None => json!({}),
    };
    match tokio::time::timeout(ACCOUNT_USAGE_READ_TIMEOUT, client.client.request("account/rateLimits/read", params, None)).await {
        Ok(result) => result.map_err(ProviderError::Client),
        Err(_) => Err(timed_out()),
    }
}

pub(super) fn usage_of_client(rate_limits: &Value, provider: &str, model: Option<&str>) -> Value {
    normalize_account_usage(rate_limits, model.filter(|_| provider == "codex"))
}

/// `modelWords(text)`.
fn model_words(text: &str) -> Vec<String> {
    let lower = text.to_lowercase();
    let words = lower.split(|letter: char| !(letter.is_ascii_lowercase() || letter.is_ascii_digit() || letter == '.'));
    words.filter(|word| !word.is_empty()).map(str::to_string).collect()
}

fn models_of_group(group: &Value) -> impl Iterator<Item = &str> {
    group.get("models").and_then(Value::as_array).into_iter().flatten().filter_map(Value::as_str)
}

/// The groups of the limit have own windows for some models.
pub(super) fn names_models(limit: &Value) -> bool {
    limit.get("groups").and_then(Value::as_array).is_some_and(|groups| groups.iter().any(|group| models_of_group(group).next().is_some()))
}

/// `usageQuotaForModel(limit, model)`: the limit with the windows that count for the model; `None`: it has none for it.
pub(super) fn limit_for_model(limit: &Value, model: &str) -> Option<Value> {
    if model.is_empty() || !names_models(limit) {
        return Some(limit.clone());
    }
    let asked = model_words(model);
    let mut best: Option<(&Value, usize)> = None;
    for group in limit["groups"].as_array()? {
        for listed in models_of_group(group) {
            let words = model_words(listed);
            if words.len() > best.map_or(0, |(_, length)| length) && words.iter().all(|word| asked.contains(word)) {
                best = Some((group, words.len()));
            }
        }
    }
    let (group, _) = best?;
    let mut limit = limit.clone();
    for key in ["primary", "secondary"] {
        limit[key] = group[key].clone();
    }
    Some(limit)
}

impl ProviderRuntime {
    fn usage_gate(&self, provider: &str) -> Arc<UsageReadGate> {
        Arc::clone(lock(&self.usage).gates.entry(provider.to_string()).or_default())
    }

    /// Sets the direct reads (OpenCode Go, Kimi); the default reads the network.
    pub fn set_own_usage_reads(&self, reads: Arc<dyn OwnUsageReads>) {
        *self.own_reads.write().unwrap_or_else(std::sync::PoisonError::into_inner) = reads;
    }

    /// `#keepUsage(provider, usage)`.
    fn keep_usage(&self, provider: &str, usage: &Value) {
        let Some(limit) = usage["limits"].get(0).filter(|limit| has_reading(limit)) else { return };
        let mut state = lock(&self.usage);
        state.unreported.remove(provider);
        state.read_failed.remove(provider);
        state.sign_in_needed.remove(provider);
        let mut kept = limit.clone();
        kept["id"] = json!(provider);
        kept["readAt"] = json!(now_seconds());
        state.last.insert(provider.to_string(), kept);
    }

    /// `#noteCredits(client, limit)`: a change of `creditsAvailable` sends `usage-credits-changed`.
    fn note_credits(&self, provider: &str, limit: Option<&Value>) {
        let Some(available) = limit.and_then(|limit| limit.get("creditsAvailable")).filter(|value| !value.is_null()) else { return };
        let changed = lock(&self.usage).credits_available.insert(provider.to_string(), available.clone()).as_ref() != Some(available);
        if changed {
            self.sink.emit(json!({ "type": "usage-credits-changed" }));
        }
    }

    /// `#forgetUsage(provider)`.
    pub(super) fn forget_usage(&self, provider: &str) {
        self.usage_gate(provider).reset();
        let mut state = lock(&self.usage);
        state.last.remove(provider);
        state.read_failed.remove(provider);
        state.sign_in_needed.remove(provider);
        state.released.retain(|(item, _), _| item != provider);
        *state.forgets.entry(provider.to_string()).or_default() += 1;
    }

    /// `#noteUsageReadFailure(provider, error, forgets)`.
    fn note_usage_read_failure(&self, provider: &str, error: &ProviderError, forgets: u64) {
        let mut state = lock(&self.usage);
        if state.forgets.get(provider).copied().unwrap_or(0) != forgets {
            return;
        }
        if usage_sign_in_expired(error) {
            state.read_failed.insert(provider.to_string());
            state.sign_in_needed.insert(provider.to_string());
            drop(state);
            self.usage_gate(provider).reset();
            return;
        }
        state.sign_in_needed.remove(provider);
        if usage_read_refused(error) {
            state.read_failed.remove(provider);
        } else {
            state.read_failed.insert(provider.to_string());
        }
    }

    pub(super) fn kept_own_usage(&self, provider: &str) -> Option<Value> {
        let state = lock(&self.usage);
        if state.unreported.contains(provider) {
            return None;
        }
        state.last.get(provider).cloned()
    }

    /// `keptReading(provider)`.
    fn kept_reading(&self, provider: &str) -> Option<Value> {
        let state = lock(&self.usage);
        if state.unreported.contains(provider) {
            return None;
        }
        state.last.get(provider).cloned().or_else(|| state.read_failed.contains(provider).then(|| read_failed_limit(provider, state.sign_in_needed.contains(provider))))
    }

    /// `#logUsageFailure(provider)`.
    fn log_usage_failure(&self, provider: &str, error: &ProviderError) {
        tracing::warn!(provider, message = %self.redact_mcp(&error.message()), "Could not read provider usage.");
    }

    /// `#refreshUsage(client, model, emit)`.
    async fn refresh_usage(
        &self,
        provider: &str,
        model: Option<&str>,
        emit: bool,
    ) -> Result<Value, ProviderError> {
        let handle = self.state().client(provider).ok_or_else(|| ProviderError::Other("The provider has no client.".into()))?;
        let rate_limits = read_rate_limits(&handle, provider, model).await?;
        let current = self.state().client(provider).is_some_and(|now| now.id == handle.id);
        if current && let Some(credits) = rate_limits.get("rateLimitResetCredits") {
            let available = credits.get("availableCount").and_then(Value::as_f64);
            lock(&self.usage).own_reset_credits.insert(provider.to_string(), available);
        }
        let usage = usage_of_client(&rate_limits, provider, model);
        self.note_credits(provider, usage["limits"].as_array().and_then(|limits| limits.iter().find(|limit| limit["id"] == provider)));
        if current && model.map(str::to_string) == default_usage_model(provider) {
            self.keep_usage(provider, &usage);
            self.usage_gate(provider).succeeded();
        }
        if emit {
            self.sink.emit(json!({ "type": "usage-changed", "usage": usage.clone() }));
        }
        Ok(usage)
    }

    pub async fn usage_resets(&self, provider: &str) -> Vec<Value> {
        if !USAGE_RESET_PROVIDERS.contains(&provider) || self.state().off.contains(provider) {
            return Vec::new();
        }
        if self.state().has_client(provider)
            && let Err(error) = self.refresh_usage(provider, default_usage_model(provider).as_deref(), false).await
        {
            self.log_usage_failure(provider, &error);
        }
        let own = lock(&self.usage).own_reset_credits.get(provider).copied().flatten();
        let mut resets: Vec<Value> =
            own.map(|available| vec![json!({ "provider": provider, "accountId": "default", "available": available })])
                .unwrap_or_default();
        resets.extend(self.account_usage_resets(provider).await);
        resets
    }

    pub async fn reset_usage(&self, provider: &str, account_id: &str) -> Result<String, ProviderError> {
        if !USAGE_RESET_PROVIDERS.contains(&provider) {
            return Err(ProviderError::Other(super::with_provider("error.provider.usageResetUnsupported", provider)));
        }
        self.require_provider_on(provider)?;
        if account_id != "default" {
            let (outcome, limit) = self.reset_account_usage(provider, account_id).await?;
            if let Some(limit) = limit {
                self.sink.emit(json!({ "type": "usage-changed", "usage": { "limits": [limit] } }));
            }
            return Ok(outcome);
        }
        if !self.state().has_client(provider) {
            self.ensure_provider(provider).await?;
        }
        let Some(handle) = self.state().client(provider) else {
            return Err(ProviderError::Other(super::with_provider("error.provider.accountNeedsConnection", provider)));
        };
        let outcome = consume_usage_reset(&handle).await?;
        match self.refresh_usage(provider, default_usage_model(provider).as_deref(), false).await {
            Ok(usage) => {
                if let Some(limit) = usage["limits"].get(0).filter(|limit| !limit["primary"].is_null() || !limit["secondary"].is_null()) {
                    let mut own = limit.clone();
                    own["id"] = json!(provider);
                    lock(&self.usage).last.insert(provider.to_string(), own.clone());
                    self.sink.emit(json!({ "type": "usage-changed", "usage": { "limits": [own] } }));
                }
            }
            Err(error) => self.log_usage_failure(provider, &error),
        }
        Ok(outcome)
    }

    /// The own read of a provider that the runtime reads without a client of the gate (`readOwn`).
    async fn read_own_usage(&self, provider: &str) -> Result<Option<Value>, ProviderError> {
        let usage = match provider {
            "opencode" | "kimi" | "cursor" => {
                let kimi_python = if provider == "kimi" {
                    let Some(version) = self.state().cli.get("kimi").map(|cli| cli.version.clone()) else { return Ok(None) };
                    codebot_providers::kimi::is_python_kimi_cli(&version)
                } else {
                    false
                };
                let context = self.context();
                let mut env: HashMap<String, String> = std::env::vars().collect();
                env.extend(context.agent_environment());
                let home = self
                    .host
                    .read()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .upgrade()
                    .map(|host| host.home().display().to_string())
                    .unwrap_or_else(codebot_providers::kimi::home_directory);
                let reads = Arc::clone(&self.own_reads.read().unwrap_or_else(std::sync::PoisonError::into_inner));
                let request = OwnUsageRequest { provider: provider.to_string(), api_key: context.api_key(provider), kimi_python, env, home };
                let Some(read) = reads.read(request) else { return Ok(None) };
                let raw = match tokio::time::timeout(ACCOUNT_USAGE_READ_TIMEOUT, read).await {
                    Ok(result) => result.map_err(ProviderError::Other)?,
                    Err(_) => return Err(timed_out()),
                };
                normalize_account_usage(&raw, None)
            }
            _ => {
                if !drivers::reports_usage(provider) {
                    return Ok(None);
                }
                let account_type = (provider == "codex")
                    .then(|| self.state().accounts.get("codex").and_then(|a| a.get("type")).and_then(Value::as_str).map(str::to_string))
                    .flatten();
                if matches!(account_type.as_deref(), Some("apiKey" | CODEX_MODEL_PROVIDER_ACCOUNT_TYPE)) {
                    return Ok(None);
                }
                let (released, has_client, paused) = {
                    let state = self.state();
                    (state.released.contains(provider), state.has_client(provider), state.start_paused(provider))
                };
                let released = released && !has_client;
                let last = lock(&self.usage).last.get(provider).cloned();
                if released {
                    if let Some(kept) = last.as_ref().filter(|kept| !usage_window_has_reset(kept)) {
                        return Ok(Some(kept.clone()));
                    }
                    if lock(&self.usage).unreported.contains(provider) {
                        return Ok(None);
                    }
                }
                if paused {
                    return Ok(self.kept_reading(provider));
                }
                if !has_client {
                    self.ensure_provider(provider).await?;
                }
                if !self.state().has_client(provider) {
                    return Ok(None);
                }
                let usage = self.refresh_usage(provider, default_usage_model(provider).as_deref(), false).await?;
                let first = usage["limits"].get(0).cloned();
                let first_has_reading = first.as_ref().is_some_and(has_reading);
                let last = lock(&self.usage).last.get(provider).cloned();
                if let Some(last) = last.filter(|last| !first_has_reading && !usage_window_has_reset(last)) {
                    return Ok(Some(last));
                }
                usage
            }
        };
        let limit = usage["limits"].get(0).cloned();
        let Some(mut limit) = limit.filter(has_reading) else {
            let mut state = lock(&self.usage);
            state.unreported.insert(provider.to_string());
            state.read_failed.remove(provider);
            state.sign_in_needed.remove(provider);
            return Ok(None);
        };
        self.keep_usage(provider, &usage);
        limit["id"] = json!(provider);
        limit["readAt"] = json!(now_seconds());
        Ok(Some(limit))
    }

    /// `usage(scope?, only?)`: the limits of the providers (no scope) or of one agent's provider and model.
    pub async fn usage(&self, scope: Option<UsageScope>, only: Option<&str>) -> Result<Value, ProviderError> {
        match scope {
            None => Ok(self.read_all_usage(only).await),
            Some(scope) => self.read_scoped_usage(&scope).await,
        }
    }

    async fn read_scoped_usage(&self, scope: &UsageScope) -> Result<Value, ProviderError> {
        let UsageScope { provider, model, account_id } = scope;
        if !covers_model(provider, model) {
            return Ok(no_limits());
        }
        if let Some(account) = self.stored_account(provider, account_id.as_deref()) {
            return self.account_usage_for(&account, model).await;
        }
        let gate = self.usage_gate(provider);
        if self.state().has_client(provider) {
            return gate.unless_waiting(self.refresh_usage(provider, Some(model), false), no_limits).await;
        }
        let Some(cli) = self.released_usage_cli(provider) else { return Ok(no_limits()) };
        gate.unless_waiting(self.read_released_usage(provider, model, &cli), no_limits).await
    }

    /// `#releasedUsageCli(provider)`: the CLI that can read the usage while the provider has no process.
    fn released_usage_cli(&self, provider: &str) -> Option<CliInfo> {
        if !drivers::reports_usage(provider)
            || !super::accounts::usage_stays_in_session(provider)
            || lock(&self.usage).unreported.contains(provider)
        {
            return None;
        }
        let state = self.state();
        let account_type = state.accounts.get(provider).and_then(|account| account.get("type")).and_then(Value::as_str);
        let pays_per_use = provider == "codex" && matches!(account_type, Some("apiKey" | CODEX_MODEL_PROVIDER_ACCOUNT_TYPE));
        if pays_per_use || !state.released.contains(provider) || state.has_client(provider) {
            return None;
        }
        state.cli.get(provider).cloned()
    }

    /// `#pacedReleasedUsage` and `#readReleasedUsage`: a process that runs only for this read.
    async fn read_released_usage(&self, provider: &str, model: &str, cli: &CliInfo) -> Result<Value, ProviderError> {
        let key = (provider.to_string(), model.to_string());
        let paced = Arc::clone(lock(&self.usage).released.entry(key).or_default());
        let read = async {
            let (client, _) = self.authenticate_client(provider, cli, None).await?;
            let rate_limits = read_rate_limits(&client, provider, Some(model)).await;
            client.client.stop().await;
            self.hooks().on_client_stopped(&client).await;
            let usage = usage_of_client(&rate_limits?, provider, Some(model));
            *lock(&paced.usage) = Some(usage.clone());
            Ok(Some(usage))
        };
        let usage = paced.gate.run(read, || lock(&paced.usage).clone(), |_| false).await?;
        Ok(usage.unwrap_or_else(no_limits))
    }

    async fn read_all_usage(&self, only: Option<&str>) -> Value {
        let rows = self.status()["providers"].as_array().cloned().unwrap_or_default();
        let field = |row: &Value, key: &str| row.get(key).and_then(Value::as_str).map(str::to_string);
        let mut statuses: Vec<(String, Value)> = rows
            .into_iter()
            .filter_map(|row| field(&row, "id").map(|id| (id, row)))
            .filter(|(id, row)| {
                drivers::is_agent_provider(id)
                    && !row.get("off").and_then(Value::as_bool).unwrap_or(false)
                    && !(field(row, "connectionState").as_deref() == Some("connecting")
                        && row.get("signInPending").and_then(Value::as_bool).unwrap_or(false))
            })
            .collect();
        statuses.retain(|(id, row)| {
            only.is_none_or(|only| only == id) && field(row, "state").as_deref() == Some("available")
        });
        let order = |id: &str| {
            crate::providers::model_choice::PICKER_PROVIDERS.iter().position(|picker| *picker == id).unwrap_or(usize::MAX)
        };
        statuses.sort_by_key(|(id, _)| order(id));
        let collected: Mutex<Vec<(String, Value)>> = Mutex::new(Vec::new());
        let reads = statuses.iter().map(|(provider, row)| {
            let collected = &collected;
            async move {
                if field(row, "connectionState").as_deref() == Some("connecting") {
                    let kept = self.kept_reading(provider);
                    if let Some(kept) = kept.filter(|kept| !usage_window_has_reset(kept)) {
                        lock(collected).push((provider.clone(), kept));
                    }
                    return;
                }
                let forgets = lock(&self.usage).forgets.get(provider).copied().unwrap_or(0);
                let gate = self.usage_gate(provider);
                let read = gate
                    .run(
                        self.read_own_usage(provider),
                        || self.kept_reading(provider),
                        |read_at| {
                            lock(&self.usage).last.get(provider).is_some_and(|kept| usage_window_reset_since(kept, read_at))
                        },
                    )
                    .await;
                let limit = match read {
                    Ok(limit) => limit,
                    Err(error) => {
                        self.log_usage_failure(provider, &error);
                        self.note_usage_read_failure(provider, &error, forgets);
                        self.kept_reading(provider)
                    }
                };
                let Some(limit) = limit else { return };
                let snapshot = {
                    let mut collected = lock(collected);
                    collected.push((provider.clone(), limit));
                    collected.iter().map(|(_, limit)| limit.clone()).collect::<Vec<_>>()
                };
                if only.is_none() {
                    self.sink.emit(json!({ "type": "usage-changed", "usage": { "limits": snapshot } }));
                }
            }
        });
        futures_util::future::join_all(reads).await;
        let mut collected = collected.into_inner().unwrap_or_else(std::sync::PoisonError::into_inner);
        for limit in self.account_usage_limits(only).await {
            let provider = limit.get("id").and_then(Value::as_str).unwrap_or_default().to_string();
            collected.push((provider, limit));
        }
        collected.sort_by_key(|(provider, _)| order(provider));
        let limits: Vec<Value> = collected
            .into_iter()
            .map(|(provider, mut limit)| {
                let account_id = limit.get("accountId").and_then(Value::as_str).map(str::to_string);
                if let Some(key) = self.usage_account_key(&provider, account_id.as_deref()) {
                    limit["accountKey"] = json!(key);
                }
                limit
            })
            .collect();
        json!({ "limits": limits })
    }

    /// `readPoolUsage(provider)`: `usage(undefined, provider)` with its failure ignored.
    pub async fn read_pool_usage(&self, provider: &str) {
        let _ = self.usage(None, Some(provider)).await;
    }

    /// `applyPushedUsage(source, params)`: a client pushed `account/rateLimits/updated` (Claude and Codex after a turn).
    /// The windows of the push replace the kept ones, and the shown limits go out as one `usage-changed`.
    pub fn apply_pushed_usage(&self, source: &crate::ports::SharedClient, params: &Value) {
        let provider = {
            let state = self.state();
            let Some(handle) = self.handle_of(&state, source) else { return };
            let Some((provider, _)) = state.clients.iter().find(|(_, current)| current.id == handle.id) else { return };
            provider.clone()
        };
        let Some(pushed) = pushed_usage_limit(&provider, params) else { return };
        let mut noted = None;
        let limits = {
            let mut usage = lock(&self.usage);
            let kept = usage.last.get(&provider).cloned();
            let window = |key: &str| {
                let pushed = pushed.get(key).filter(|window| !window.is_null());
                pushed.or_else(|| kept.as_ref().and_then(|kept| kept.get(key)).filter(|window| !window.is_null())).cloned().unwrap_or(Value::Null)
            };
            let mut limit = kept.as_ref().and_then(Value::as_object).cloned().unwrap_or_default();
            limit.insert("id".into(), json!(provider));
            limit.insert("primary".into(), window("primary"));
            limit.insert("secondary".into(), window("secondary"));
            if let Some(credits) = pushed.get("creditsAvailable") {
                limit.insert("creditsAvailable".into(), credits.clone());
            }
            limit.insert("readAt".into(), json!(now_seconds()));
            follow_all_models(&provider, &mut limit);
            usage.unreported.remove(&provider);
            usage.read_failed.remove(&provider);
            usage.sign_in_needed.remove(&provider);
            usage.last.insert(provider.clone(), Value::Object(limit));
            noted = usage.last.get(&provider).cloned();
            let state = self.state();
            let shown = |item: &str| !usage.unreported.contains(item) && (state.has_client(item) || state.released.contains(item));
            let order = |id: &str| crate::providers::model_choice::PICKER_PROVIDERS.iter().position(|picker| picker == &id).unwrap_or(usize::MAX);
            let mut kept: Vec<(&String, &Value)> = usage.last.iter().filter(|(item, _)| shown(item)).collect();
            kept.sort_by_key(|(item, _)| order(item));
            let mut failed: Vec<&String> = usage.read_failed.iter().filter(|item| !usage.last.contains_key(*item) && shown(item)).collect();
            failed.sort_by_key(|item| order(item));
            kept.into_iter().map(|(_, limit)| limit.clone()).chain(failed.into_iter().map(|item| read_failed_limit(item, usage.sign_in_needed.contains(item)))).collect::<Vec<_>>()
        };
        self.note_credits(&provider, noted.as_ref());
        self.sink.emit(json!({ "type": "usage-changed", "usage": { "limits": limits } }));
    }

    /// `refreshUsageAfterLimit(source)`: a turn hit a usage limit; read the provider's limits again in the background.
    pub fn refresh_usage_after_limit(&self, source: &crate::ports::SharedClient) {
        let provider = {
            let state = self.state();
            let Some(handle) = self.handle_of(&state, source) else { return };
            let Some((provider, _)) = state.clients.iter().find(|(_, current)| current.id == handle.id) else { return };
            provider.clone()
        };
        if !drivers::reports_usage(&provider) {
            return;
        }
        let Some(current) = self.state().client(&provider) else { return };
        if !lock(&self.usage).limit_refreshes.insert(current.id) {
            return;
        }
        let runtime = self.arc();
        self.fork(async move {
            if let Ok(usage) = runtime.refresh_usage(&provider, None, false).await
                && usage["limits"].as_array().is_some_and(|limits| !limits.is_empty())
            {
                if default_usage_model(&provider).is_some() {
                    runtime.usage_gate(&provider).reset();
                }
                runtime.sink.emit(json!({ "type": "usage-changed", "usage": usage }));
            }
            lock(&runtime.usage).limit_refreshes.remove(&current.id);
        });
    }
}

/// The first group of a Claude reading has the windows of all models, the same as the limit.
fn follow_all_models(provider: &str, limit: &mut Map<String, Value>) {
    if provider != "claude" {
        return;
    }
    let windows = ["primary", "secondary"].map(|key| (key, limit.get(key).cloned().unwrap_or(Value::Null)));
    let Some(all) = limit.get_mut("groups").and_then(|groups| groups.get_mut(0)) else { return };
    for (key, window) in windows {
        all[key] = window;
    }
}

/// `pushedUsageLimit(provider, params)`: the limit of an `account/rateLimits/updated` push, `None` when it is not this
/// provider's or has no window.
fn pushed_usage_limit(provider: &str, params: &Value) -> Option<Value> {
    let rate_limits = params.get("rateLimits").filter(|limits| limits.is_object())?;
    let limit_id = rate_limits.get("limitId").and_then(Value::as_str).unwrap_or(provider);
    if limit_id != provider {
        return None;
    }
    let mut windows = rate_limits.as_object().cloned()?;
    let credits = windows.remove("credits");
    let source = if credits.as_ref().is_some_and(js_truthy) { rate_limits.clone() } else { Value::Object(windows) };
    let usage = normalize_account_usage(&json!({ "rateLimits": source, "rateLimitsByLimitId": null }), None);
    let limit = usage["limits"].get(0)?.clone();
    has_reading(&limit).then_some(limit)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_pushed_claude_window_moves_the_group_of_all_models_and_not_fable() {
        let limit = json!({
            "id": "claude",
            "primary": { "usedPercent": 70 },
            "secondary": { "usedPercent": 20 },
            "groups": [
                { "name": "All models", "models": [], "primary": { "usedPercent": 10 }, "secondary": { "usedPercent": 20 } },
                { "name": "Fable", "models": [], "primary": null, "secondary": { "usedPercent": 37 } },
            ],
        });
        let mut limit = limit.as_object().cloned().unwrap_or_default();
        follow_all_models("claude", &mut limit);
        assert_eq!(limit["groups"][0]["primary"]["usedPercent"], 70);
        assert_eq!(limit["groups"][1]["secondary"]["usedPercent"], 37);
    }
}
