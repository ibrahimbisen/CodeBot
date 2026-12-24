//! The profile tools of the `codebot` namespace on the Rust host: `list_models`, `read_agent`, `update_profile` and
//! `update_agents` (`#readAgent`, `#updateProfile`, `listModelsPayload` of `model-tools.ts`,
//! `update-agents-tool.ts`), and the model gate before `create_agent`, `update_profile` and `update_agents`
//! (`refusedModelChoice` of `model-change-approval.ts`, with the owner approval card `#ownerApproval`).
//!
//! The host has no provider accounts, hidden models or custom endpoints yet: `providerAccounts` is undefined for every
//! provider, no model is turned off, and no custom endpoint is listed.
use super::env::{Res, ToolEnv};
use super::host_env::HostEnv;
use super::request::ToolRequest;
use super::schema::{Z, boolean, one_of, trimmed};
use crate::contracts::{
    AGENT_ACCESS_MODES, AGENT_BACKUP_MODEL_LIMIT, AGENT_PROVIDERS, AGENT_REASONING_EFFORTS, AVATAR_MIME_TYPES,
    AVATAR_STORED_BYTES, DEFAULT_PROVIDER_ACCOUNT_ID, IDENTIFIER_LIMIT, PATH_LIMIT, is_avatar_hue, is_avatar_seed,
    is_provider_account_id, is_valid_avatar_image,
};
use crate::host::AgentHost;
use crate::providers::failover::same_model_choice;
use crate::providers::model_choice::{new_agent_model, provider_can_run, provider_not_ready_text};
use crate::texts::{Param, text, text_with};
use codebot_runtime::tools::zod::S;
use codebot_runtime::tools::{ToolError, tool_failure, tool_result, tool_text};
use serde_json::{Map, Value, json};

const AGENT_NAME: usize = 80;
const AGENT_TITLE: usize = 120;
const AGENT_DESCRIPTION: usize = 2_000;
const MODEL_NAME: usize = 160;
const UPDATE_AGENTS_LIMIT: usize = 100;
const SHORT_LIST_LENGTH: usize = 8;
const QUERY_RESULT_LIMIT: usize = 20;
const FIX_IN: &str = "Server settings > Providers";
const OPENROUTER_NO_MATCH_REASON: &str = "OpenRouter lists only the models that the privacy, provider and guardrail settings of the key's account on openrouter.ai allow. The user changes them on openrouter.ai.";
const NEEDS_USER_STATES: [&str; 3] = ["sign-in-required", "outdated", "error"];
const SIZE_ERROR: &str = "The avatar exceeds 512 KB. Resize or compress a copy with your available tools, then retry with its path. For an animated image, make an animated WebP copy so it keeps moving.";
const DAMAGED_ERROR: &str = "The image file is damaged or incomplete, so CodeBot cannot show it. Make a new PNG, JPEG, or WebP copy with your available tools, then retry with its path.";
const GIF_ERROR: &str = "CodeBot stores pictures as PNG, JPEG, or WebP, not GIF. To keep the animation, make an animated WebP copy up to 512 KB with your available tools, then retry with its path. If you cannot, tell the user that the picture will be still, and that Upload image in the app's picture editor keeps a GIF animated.";

type Fail<T> = Result<T, String>;

fn s<'a>(value: &'a Value, key: &str) -> Option<&'a str> {
    value.get(key).and_then(Value::as_str)
}

fn sv(value: &Value, key: &str) -> String {
    s(value, key).unwrap_or_default().to_string()
}

fn label(provider: &str) -> &'static str {
    codebot_providers::models::provider_label(provider)
}

fn err(message: String) -> ToolError {
    ToolError::Failed(message)
}

// ------------------------------------------------------------------ schemas

fn hue() -> Z {
    Z::S(S::Num { int: true, gt: None, gte: None, max: None }).refine(|v| is_avatar_hue(Some(v)), "Invalid avatar hue.")
}

fn seed() -> Z {
    Z::S(S::Str { trim: false, min: None, max: None, pattern: None }).refine(|v| is_avatar_seed(Some(v)), "Invalid avatar seed.")
}

fn account_id() -> Z {
    Z::S(S::Str { trim: false, min: None, max: None, pattern: None })
        .refine(|v| is_provider_account_id(Some(v)), "Use an account id from list_models.")
}

fn model_id() -> Z {
    trimmed(1, MODEL_NAME)
}

fn list_models_schema() -> Z {
    Z::strict(vec![("provider", one_of(AGENT_PROVIDERS).opt()), ("query", trimmed(1, 200).opt())])
}

fn read_agent_schema() -> Z {
    Z::strict(vec![("agentId", trimmed(1, IDENTIFIER_LIMIT).opt())])
}

fn backup_models_schema() -> Z {
    Z::strict(vec![
        ("automatic", boolean()),
        (
            "order",
            Z::array(
                Z::strict(vec![
                    ("provider", one_of(AGENT_PROVIDERS)),
                    ("model", model_id()),
                    ("providerAccountId", account_id().opt()),
                ]),
                None,
                Some(AGENT_BACKUP_MODEL_LIMIT),
            ),
        ),
    ])
}

fn update_profile_schema() -> Z {
    Z::strict(vec![
        ("agentId", trimmed(1, IDENTIFIER_LIMIT)),
        ("name", trimmed(1, AGENT_NAME).opt()),
        ("title", Z::S(S::Str { trim: false, min: None, max: Some(AGENT_TITLE), pattern: None }).opt()),
        ("description", Z::S(S::Str { trim: false, min: None, max: Some(AGENT_DESCRIPTION), pattern: None }).opt()),
        ("avatarSeed", seed().opt()),
        ("avatarHue", hue().nullable().opt()),
        ("avatarPath", trimmed(1, PATH_LIMIT).opt()),
        ("provider", one_of(AGENT_PROVIDERS).opt()),
        ("model", model_id().opt()),
        ("reasoningEffort", one_of(AGENT_REASONING_EFFORTS).opt()),
        ("providerAccountId", account_id().nullable().opt()),
        ("backupModels", backup_models_schema().nullable().opt()),
        ("access", one_of(AGENT_ACCESS_MODES).opt()),
        ("computerUse", boolean().opt()),
        ("notifications", boolean().opt()),
    ])
}

fn unique_ids(value: &Value) -> bool {
    let ids: Vec<&Value> = value.as_array().map(|items| items.iter().collect()).unwrap_or_default();
    ids.iter().enumerate().all(|(index, id)| !ids[..index].contains(id))
}

fn update_agents_schema() -> Z {
    Z::strict(vec![
        ("agentIds", Z::array(trimmed(1, IDENTIFIER_LIMIT), Some(1), Some(UPDATE_AGENTS_LIMIT)).refine(unique_ids, "Pass each agent id once.")),
        ("provider", one_of(AGENT_PROVIDERS).opt()),
        ("model", model_id().opt()),
        ("reasoningEffort", one_of(AGENT_REASONING_EFFORTS).opt()),
        ("access", one_of(AGENT_ACCESS_MODES).opt()),
        ("computerUse", boolean().opt()),
        ("notifications", boolean().opt()),
    ])
}

fn create_agent_schema() -> Z {
    Z::strict(vec![
        ("name", trimmed(1, AGENT_NAME)),
        ("title", Z::S(S::Str { trim: false, min: None, max: Some(AGENT_TITLE), pattern: None }).opt()),
        ("description", Z::S(S::Str { trim: false, min: None, max: Some(AGENT_DESCRIPTION), pattern: None })),
        ("avatarSeed", seed().opt()),
        ("avatarHue", hue().nullable().opt()),
        ("initialMessage", trimmed(1, 100_000)),
        ("provider", one_of(AGENT_PROVIDERS).opt()),
        ("model", model_id().opt()),
        ("reasoningEffort", one_of(AGENT_REASONING_EFFORTS).opt()),
    ])
}

fn parse(schema: &Z, params: &Value, report_input: bool) -> Res<Value> {
    let arguments = params.get("arguments");
    let parsed = if report_input { schema.safe_parse_reporting(arguments) } else { schema.safe_parse(arguments) };
    parsed.map_err(|issues| super::errors::invalid(issues, report_input))
}

// ------------------------------------------------------------------ the host's values

fn provider_statuses(host: &AgentHost) -> Vec<Value> {
    host.providers().status().get("providers").and_then(Value::as_array).cloned().unwrap_or_default()
}

struct Hooks<'a> {
    env: &'a HostEnv,
}

impl Hooks<'_> {
    fn list_agents(&self) -> Res<Vec<Value>> {
        self.env.list_agents()
    }
    fn list_models(&self) -> Vec<Value> {
        crate::status::list_models(self.env.host())
    }
    fn agent_models(&self, provider: &str, account: Option<&str>) -> Vec<Value> {
        let mut choice = Map::new();
        choice.insert("provider".into(), json!(provider));
        if let Some(account) = account {
            choice.insert("providerAccountId".into(), json!(account));
        }
        crate::providers::failover::agent_models(self.env.host(), &Value::Object(choice))
    }
    fn statuses(&self) -> Vec<Value> {
        provider_statuses(self.env.host())
    }
    /// `providerAccounts(provider)`: no account rows in the host yet.
    fn accounts(&self, _provider: &str) -> Option<Vec<Value>> {
        None
    }
}

// ------------------------------------------------------------------ model-tools.ts

fn is_provider(model: &Value, provider: &str) -> bool {
    s(model, "provider") == Some(provider)
}

fn provider_default<'a>(provider: &str, models: &'a [Value]) -> Option<&'a Value> {
    new_agent_model(provider, models).or_else(|| models.iter().find(|model| is_provider(model, provider)))
}

fn efforts(model: &Value) -> Vec<&str> {
    model.get("supportedReasoningEfforts").and_then(Value::as_array).map(|e| e.iter().filter_map(Value::as_str).collect()).unwrap_or_default()
}

fn configurable(model: &Value) -> bool {
    model.get("reasoningEffortConfigurable") != Some(&Value::Bool(false))
}

fn tool_model(model: &Value) -> Value {
    let mut out = Map::new();
    out.insert("id".into(), model.get("id").cloned().unwrap_or(Value::Null));
    out.insert("name".into(), model.get("name").cloned().unwrap_or(Value::Null));
    if configurable(model) {
        out.insert("defaultReasoningEffort".into(), model.get("defaultReasoningEffort").cloned().unwrap_or(Value::Null));
        out.insert("supportedReasoningEfforts".into(), model.get("supportedReasoningEfforts").cloned().unwrap_or(json!([])));
    }
    Value::Object(out)
}

fn short_list<'a>(own: &[&'a Value], pinned: &[String]) -> Vec<&'a Value> {
    let is_pinned = |model: &Value| pinned.iter().any(|id| Some(id.as_str()) == s(model, "id"));
    let mut room = SHORT_LIST_LENGTH as isize - own.iter().filter(|model| is_pinned(model)).count() as isize;
    own.iter()
        .filter(|model| {
            if is_pinned(model) {
                return true;
            }
            room -= 1;
            room >= 0
        })
        .copied()
        .collect()
}

fn matches_query(model: &Value, words: &[String]) -> bool {
    let text = format!("{} {}", sv(model, "id"), sv(model, "name")).to_lowercase();
    words.iter().all(|word| text.contains(word.as_str()))
}

fn empty_catalog_message(provider: &str) -> String {
    if provider == "muse" {
        return "Muse is signed in, but Muse sent no models for this account. Muse may not be available in the country where this agent runs, or this account may have no access to Muse models. The provider settings cannot fix this. Choose a model from another provider.".into();
    }
    format!("{} is ready, but it lists no models now. Choose a model from another provider.", label(provider))
}

fn truthy_text(value: Option<&Value>) -> Option<&str> {
    value.and_then(Value::as_str).filter(|text| !text.is_empty())
}

/// `listModelsPayload(models, preferredProvider, accounts, statuses, request)`.
fn list_models_payload(hooks: &Hooks<'_>, preferred: &str, provider: Option<&str>, query: Option<&str>, in_use: &[(String, String)]) -> Value {
    let models = hooks.list_models();
    let statuses = hooks.statuses();
    let words: Vec<String> = query.map(|q| q.to_lowercase().split_whitespace().map(str::to_string).collect()).unwrap_or_default();
    let mut result_room = QUERY_RESULT_LIMIT;
    let mut providers = Vec::new();
    for id in AGENT_PROVIDERS.iter().copied().filter(|id| provider.is_none_or(|p| p == *id)) {
        let Some(fallback) = provider_default(id, &models) else { continue };
        if !provider_can_run(id, &statuses) {
            continue;
        }
        let pinned: Vec<String> = std::iter::once(sv(fallback, "id"))
            .chain(in_use.iter().filter(|(p, _)| p == id).map(|(_, m)| m.clone()))
            .collect();
        let own: Vec<&Value> = models.iter().filter(|model| is_provider(model, id)).collect();
        let candidates: Vec<&Value> = if words.is_empty() { own.clone() } else { own.iter().copied().filter(|m| matches_query(m, &words)).collect() };
        let listed: Vec<&Value> = if words.is_empty() {
            short_list(&own, &pinned)
        } else {
            let taken: Vec<&Value> = candidates.iter().copied().take(result_room).collect();
            result_room -= taken.len();
            taken
        };
        let omitted = candidates.len() - listed.len();
        let mut row = Map::new();
        row.insert("provider".into(), json!(id));
        row.insert("defaultModel".into(), fallback.get("id").cloned().unwrap_or(Value::Null));
        row.insert("models".into(), Value::Array(listed.iter().map(|m| tool_model(m)).collect()));
        if omitted > 0 {
            row.insert("omittedModels".into(), json!(omitted));
        }
        if id == "openrouter" && !words.is_empty() && candidates.is_empty() {
            row.insert("noMatchReason".into(), json!(OPENROUTER_NO_MATCH_REASON));
        }
        if let Some(rows) = hooks.accounts(id) {
            row.insert("accounts".into(), Value::Array(rows));
        }
        providers.push(Value::Object(row));
    }
    let mut unavailable = Vec::new();
    for row in &statuses {
        let id = s(row, "id").unwrap_or_default();
        let off = row.get("off") == Some(&Value::Bool(true));
        let state = s(row, "state").unwrap_or_default();
        let wanted = match provider {
            None => !off && NEEDS_USER_STATES.contains(&state),
            Some(p) => id == p,
        };
        if !wanted || providers.iter().any(|listed| s(listed, "provider") == Some(id)) {
            continue;
        }
        let available = !off && state == "available";
        let ready = available && truthy_text(row.get("message")).is_none() && truthy_text(row.get("lastError")).is_none();
        let message = if ready {
            Some(empty_catalog_message(id))
        } else {
            truthy_text(row.get("message"))
                .or(if available { truthy_text(row.get("lastError")) } else { None })
                .map(str::to_string)
        };
        let mut entry = Map::new();
        entry.insert("provider".into(), json!(id));
        entry.insert("state".into(), json!(state));
        if off {
            entry.insert("off".into(), json!(true));
        }
        if let Some(message) = message {
            entry.insert("message".into(), json!(message));
        }
        if !(ready && id == "muse") {
            entry.insert("fixIn".into(), json!(FIX_IN));
        }
        unavailable.push(Value::Object(entry));
    }
    let mut payload = Map::new();
    payload.insert("preferredProvider".into(), json!(preferred));
    payload.insert("providers".into(), Value::Array(providers));
    if !unavailable.is_empty() {
        payload.insert("unavailableProviders".into(), Value::Array(unavailable));
    }
    Value::Object(payload)
}

/// `modelList(models, provider)`.
fn model_list(models: &[Value], provider: Option<&str>) -> String {
    let ids = |id: &str| {
        let own: Vec<&Value> = models.iter().filter(|m| is_provider(m, id)).collect();
        let pinned: Vec<String> = provider_default(id, models).map(|m| sv(m, "id")).into_iter().collect();
        let mut listed: Vec<String> = short_list(&own, &pinned).iter().map(|m| sv(m, "id")).collect();
        if listed.len() < own.len() {
            listed.push("…".into());
        }
        listed.join(", ")
    };
    if let Some(provider) = provider {
        return ids(provider);
    }
    AGENT_PROVIDERS
        .iter()
        .filter(|id| models.iter().any(|m| is_provider(m, id)))
        .map(|id| format!("{id}: {}", ids(id)))
        .collect::<Vec<_>>()
        .join("; ")
}

/// `requireReasoningEffort(model, effort)`.
fn require_reasoning_effort(model: &Value, effort: &str) -> Fail<()> {
    let supported = efforts(model);
    if supported.contains(&effort) {
        return Ok(());
    }
    let id = sv(model, "id");
    Err(if !configurable(model) {
        text_with("error.agent.reasoningEffortNotConfigurable", &[("model", Param::Text(&id))])
    } else {
        text_with(
            "error.agent.reasoningEffortUnsupported",
            &[("model", Param::Text(&id)), ("effort", Param::Text(effort)), ("efforts", Param::Text(&supported.join(", ")))],
        )
    })
}

#[derive(Clone, Default)]
struct ModelRequest {
    provider: Option<String>,
    model: Option<String>,
    effort: Option<String>,
}

impl ModelRequest {
    fn of(args: &Value) -> Self {
        Self { provider: s(args, "provider").map(str::to_string), model: s(args, "model").map(str::to_string), effort: s(args, "reasoningEffort").map(str::to_string) }
    }
    fn empty(&self) -> bool {
        self.provider.is_none() && self.model.is_none() && self.effort.is_none()
    }
}

/// `requestedToolModel(request, models)`.
fn requested_tool_model(request: &ModelRequest, models: &[Value]) -> Fail<Option<Value>> {
    let provider = request.provider.as_deref();
    if let Some(provider) = provider
        && !models.iter().any(|m| is_provider(m, provider))
    {
        return Err(text_with("error.agent.providerNotListed", &[("provider", Param::Text(label(provider)))]));
    }
    let own = |m: &&Value| provider.is_none_or(|p| is_provider(m, p));
    let chosen = if let Some(model) = request.model.as_deref() {
        let found = models.iter().filter(own).find(|m| s(m, "id") == Some(model)).cloned();
        if found.is_none() && models.is_empty() {
            return Err(text("error.agent.modelUnavailable"));
        }
        let Some(found) = found else {
            let base = format!("{}[", model.split('[').next().unwrap_or(model));
            let first = models.iter().filter(own).find(|m| sv(m, "id").starts_with(&base));
            return Err(match first {
                Some(first) => {
                    let first_provider = sv(first, "provider");
                    let variants: Vec<String> = models
                        .iter()
                        .filter(|m| is_provider(m, &first_provider) && sv(m, "id").starts_with(&base))
                        .map(|m| sv(m, "id"))
                        .collect();
                    text_with(
                        "error.agent.modelVariantNotListed",
                        &[("model", Param::Text(model)), ("provider", Param::Text(label(&first_provider))), ("models", Param::Text(&variants.join(", ")))],
                    )
                }
                None => text_with("error.agent.modelNotListed", &[("model", Param::Text(model)), ("models", Param::Text(&model_list(models, provider)))]),
            });
        };
        Some(found)
    } else {
        provider.and_then(|p| provider_default(p, models).cloned())
    };
    if let (Some(chosen), Some(effort)) = (&chosen, request.effort.as_deref()) {
        require_reasoning_effort(chosen, effort)?;
    }
    Ok(chosen)
}

/// `requestedRuntime(target, request, models)`: `provider`, `model` and `reasoningEffort` of the update.
fn requested_runtime(target: &Value, request: &ModelRequest, models: &[Value]) -> Fail<Map<String, Value>> {
    let mut out = Map::new();
    if request.empty() {
        return Ok(out);
    }
    let target_provider = sv(target, "provider");
    let target_model = sv(target, "model");
    let keeps_model = request.model.is_none()
        && request.provider.as_deref() == Some(target_provider.as_str())
        && models.iter().any(|m| is_provider(m, &target_provider) && sv(m, "id") == target_model);
    let mut asked = request.clone();
    if keeps_model {
        asked.model = Some(target_model.clone());
    }
    let ordered: Vec<Value> = if request.provider.is_none() {
        models.iter().filter(|m| is_provider(m, &target_provider)).chain(models.iter().filter(|m| !is_provider(m, &target_provider))).cloned().collect()
    } else {
        models.to_vec()
    };
    if let Some(requested) = requested_tool_model(&asked, &ordered)? {
        let target_effort = sv(target, "reasoningEffort");
        let kept = if efforts(&requested).contains(&target_effort.as_str()) {
            json!(target_effort)
        } else {
            requested.get("defaultReasoningEffort").cloned().unwrap_or(Value::Null)
        };
        out.insert("provider".into(), requested.get("provider").cloned().unwrap_or(Value::Null));
        out.insert("model".into(), requested.get("id").cloned().unwrap_or(Value::Null));
        out.insert("reasoningEffort".into(), request.effort.as_deref().map_or(kept, |e| json!(e)));
        return Ok(out);
    }
    let Some(effort) = request.effort.as_deref() else { return Ok(out) };
    let Some(current) = models.iter().find(|m| is_provider(m, &target_provider) && sv(m, "id") == target_model) else {
        return Err(text_with(
            "error.agent.modelNotListed",
            &[("model", Param::Text(&target_model)), ("models", Param::Text(&model_list(models, Some(&target_provider))))],
        ));
    };
    require_reasoning_effort(current, effort)?;
    out.insert("reasoningEffort".into(), json!(effort));
    Ok(out)
}

/// `requireRunnableProvider` of a model change.
fn require_runnable_change(target: &Value, runtime: &Map<String, Value>, statuses: &[Value]) -> Fail<()> {
    let (Some(provider), Some(model)) = (runtime.get("provider").and_then(Value::as_str), runtime.get("model").and_then(Value::as_str)) else {
        return Ok(());
    };
    if Some(provider) == s(target, "provider") && Some(model) == s(target, "model") {
        return Ok(());
    }
    if provider_can_run(provider, statuses) {
        return Ok(());
    }
    let row = statuses.iter().find(|row| s(row, "id") == Some(provider));
    Err(provider_not_ready_text(model, label(provider), row))
}

pub(crate) fn runnable_change(host: &AgentHost, target: &Value, request: &Value) -> Result<Map<String, Value>, String> {
    let runtime = requested_runtime(target, &ModelRequest::of(request), &crate::status::list_models(host))?;
    require_runnable_change(target, &runtime, &provider_statuses(host))?;
    Ok(runtime)
}

/// `agentReasoningEffort(agent, models)`.
fn agent_reasoning_effort(agent: &Value, models: &[Value], out: &mut Map<String, Value>) {
    let model = models.iter().find(|m| s(m, "provider") == s(agent, "provider") && s(m, "id") == s(agent, "model"));
    if model.is_some_and(|m| !configurable(m)) {
        return;
    }
    out.insert("reasoningEffort".into(), agent.get("reasoningEffort").cloned().unwrap_or(Value::Null));
}

fn choice_view(choice: &Value) -> Map<String, Value> {
    let mut out = Map::new();
    out.insert("provider".into(), choice.get("provider").cloned().unwrap_or(Value::Null));
    out.insert("model".into(), choice.get("model").cloned().unwrap_or(Value::Null));
    out.insert(
        "providerAccountId".into(),
        json!(truthy_text(choice.get("providerAccountId")).unwrap_or(DEFAULT_PROVIDER_ACCOUNT_ID)),
    );
    out
}

/// `agentAccountSetup(agent)`.
fn agent_account_setup(agent: &Value, out: &mut Map<String, Value>) {
    out.insert("providerAccountId".into(), json!(truthy_text(agent.get("providerAccountId")).unwrap_or(DEFAULT_PROVIDER_ACCOUNT_ID)));
    let backups = match agent.get("backupModels").filter(|b| b.is_object()) {
        Some(backups) => json!({
            "automatic": backups.get("automatic").cloned().unwrap_or(Value::Null),
            "order": backups.get("order").and_then(Value::as_array).map(|o| o.iter().map(|c| Value::Object(choice_view(c))).collect::<Vec<_>>()).unwrap_or_default(),
        }),
        None => Value::Null,
    };
    out.insert("backupModels".into(), backups);
    let limit = match agent.get("usageLimitReturn").filter(|b| b.is_object()) {
        Some(back) => {
            let mut view = choice_view(back);
            view.insert("reasoningEffort".into(), back.get("reasoningEffort").cloned().unwrap_or(Value::Null));
            if s(back, "cause") == Some("provider-error") {
                view.insert("cause".into(), json!("provider-error"));
            }
            Value::Object(view)
        }
        None => Value::Null,
    };
    out.insert("usageLimitReturn".into(), limit);
}

fn workspace_access(agent: &Value) -> bool {
    s(agent, "access") == Some("workspace")
}

fn computer_use_enabled(agent: &Value) -> bool {
    agent.get("computerUse") != Some(&Value::Bool(false))
}

/// `widensAgentSettings(target, access, computerUse)`.
fn widens(target: &Value, access: Option<&str>, computer_use: Option<bool>) -> bool {
    (access == Some("full") && workspace_access(target)) || (computer_use == Some(true) && !computer_use_enabled(target))
}

/// `restrictionInput(access, computerUse)`.
fn restriction_input(access: Option<&str>, computer_use: Option<bool>, out: &mut Map<String, Value>) {
    if access == Some("workspace") {
        out.insert("access".into(), json!("workspace"));
    }
    if computer_use == Some(false) {
        out.insert("computerUse".into(), json!(false));
    }
}

/// `requestedBackupModels(request, modelsOf, accounts, own)`.
fn requested_backup_models(hooks: &Hooks<'_>, request: &Value, own: &Value) -> Fail<Value> {
    if request.is_null() {
        return Ok(Value::Null);
    }
    let mut order: Vec<Value> = Vec::new();
    for entry in request.get("order").and_then(Value::as_array).cloned().unwrap_or_default() {
        let provider = sv(&entry, "provider");
        let model = sv(&entry, "model");
        let account = s(&entry, "providerAccountId").unwrap_or(DEFAULT_PROVIDER_ACCOUNT_ID).to_string();
        let found = match hooks.accounts(&provider) {
            Some(rows) => rows.iter().any(|row| s(row, "id") == Some(account.as_str())),
            None => account == DEFAULT_PROVIDER_ACCOUNT_ID,
        };
        if !found {
            return Err(text_with("error.provider.accountNotFound", &[("provider", Param::Text(label(&provider)))]));
        }
        let models = hooks.agent_models(&provider, s(&entry, "providerAccountId"));
        let listed = requested_tool_model(&ModelRequest { provider: Some(provider.clone()), model: Some(model.clone()), effort: None }, &models)?;
        let mut choice = Map::new();
        choice.insert("provider".into(), json!(provider));
        choice.insert("model".into(), json!(listed.as_ref().map_or(model, |m| sv(m, "id"))));
        if account != DEFAULT_PROVIDER_ACCOUNT_ID {
            choice.insert("providerAccountId".into(), json!(account));
        }
        let choice = Value::Object(choice);
        if !std::iter::once(own).chain(order.iter()).any(|other| same_model_choice(other, &choice)) {
            order.push(choice);
        }
    }
    let automatic = request.get("automatic") == Some(&Value::Bool(true));
    Ok(if automatic || !order.is_empty() { json!({ "automatic": automatic, "order": order }) } else { Value::Null })
}

fn unknown_agent(agent_id: &str, agents: &[Value]) -> String {
    super::agents::unknown_agent_message(agent_id, agents)
}

fn require_agent(hooks: &Hooks<'_>, agent_id: &str) -> Res<Value> {
    let agents = hooks.list_agents()?;
    agents.iter().find(|agent| s(agent, "id") == Some(agent_id)).cloned().ok_or_else(|| err(unknown_agent(agent_id, &agents)))
}

// ------------------------------------------------------------------ the tools

/// One of `list_models`, `read_agent`, `update_profile` and `update_agents`, after [`refused_model_choice`].
pub(super) async fn handle(env: &HostEnv, request: &ToolRequest, params: &Value, sender: &str, tool: &str) -> Res<Value> {
    match tool {
        "list_models" => list_models(env, params),
        "read_agent" => read_agent(env, params, sender).await,
        _ => {
            if let Some(refused) = refused_model_choice(env, request, params, sender).await? {
                return Ok(refused);
            }
            if tool == "update_profile" { update_profile(env, params, sender).await } else { update_agents(env, params, sender).await }
        }
    }
}

fn list_models(env: &HostEnv, params: &Value) -> Res<Value> {
    let args = parse(&list_models_schema(), params, false)?;
    let hooks = Hooks { env };
    let mut in_use = Vec::new();
    for agent in hooks.list_agents()? {
        in_use.push((sv(&agent, "provider"), sv(&agent, "model")));
        for choice in agent.pointer("/backupModels/order").and_then(Value::as_array).cloned().unwrap_or_default() {
            in_use.push((sv(&choice, "provider"), sv(&choice, "model")));
        }
        for key in ["pendingRuntime", "usageLimitReturn"] {
            if let Some(choice) = agent.get(key).filter(|c| c.is_object()) {
                in_use.push((sv(choice, "provider"), sv(choice, "model")));
            }
        }
    }
    let preferred = env.host().providers().preferred_provider();
    let payload = list_models_payload(&hooks, &preferred, s(&args, "provider"), s(&args, "query"), &in_use);
    Ok(tool_text(&env.redact_text(&payload.to_string())))
}

async fn read_agent(env: &HostEnv, params: &Value, sender: &str) -> Res<Value> {
    let args = parse(&read_agent_schema(), params, false)?;
    let hooks = Hooks { env };
    let agent_id = s(&args, "agentId").unwrap_or(sender).to_string();
    let agent = require_agent(&hooks, &agent_id)?;
    let host = env.host();
    let computer_use = computer_use_enabled(&agent);
    let configs = crate::service_parts::mcp::enabled_mcp_servers(host, Some(&agent_id)).unwrap_or_default();
    let mcp_servers = codebot_runtime::thread_lifecycle::mcp::agent_mcp_servers(configs, computer_use);
    let computer_use_ready = mcp_servers.iter().any(|server| s(server, "id") == Some(codebot_runtime::tools::net::mcp::COMPUTER_USE_MCP_SERVER_ID));
    let skills = host.services().skills().list_installed(&agent_id).await;
    let access = if workspace_access(&agent) { "workspace" } else { "full" };
    // `approvalAutomation.autoApproves(agentId)`: the saved auto-approve setting.
    let auto_approve = crate::engine_routes::thread_ports::auto_approves(host, &agent_id);
    let permissions = if access == "workspace" { "workspace" } else if auto_approve { "full" } else { "ask" };
    let levels: Vec<&str> = if s(&agent, "provider") != Some("claude") || permissions == "ask" {
        vec!["workspace", "ask", "full"]
    } else {
        vec!["workspace", "full"]
    };
    let models = hooks.agent_models(&sv(&agent, "provider"), s(&agent, "providerAccountId"));
    let mut out = Map::new();
    for key in ["id", "name", "title", "description", "provider", "model"] {
        out.insert(key.into(), agent.get(key).cloned().unwrap_or(Value::Null));
    }
    agent_reasoning_effort(&agent, &models, &mut out);
    if let Some(pending) = agent.get("pendingRuntime").filter(|p| p.is_object()) {
        out.insert("pendingRuntime".into(), pending.clone());
    }
    agent_account_setup(&agent, &mut out);
    out.insert("access".into(), json!(access));
    out.insert("permissions".into(), json!(permissions));
    out.insert("permissionLevels".into(), json!(levels));
    out.insert("computerUse".into(), json!(computer_use));
    if computer_use {
        out.insert("computerUseReady".into(), json!(computer_use_ready));
        let missing = if computer_use_ready { Vec::new() } else { host.tools().missing_permissions() };
        if !missing.is_empty() {
            out.insert("computerUseMissingPermissions".into(), json!(missing));
        }
    }
    out.insert("notifications".into(), agent.get("notifications").cloned().unwrap_or(Value::Null));
    match skills {
        Ok(skills) => {
            let listed: Vec<Value> = skills
                .iter()
                .map(|skill| {
                    let mut row = Map::new();
                    row.insert("skillId".into(), skill.get("skillId").cloned().unwrap_or(Value::Null));
                    row.insert("name".into(), skill.get("name").cloned().unwrap_or(Value::Null));
                    if let Some(description) = truthy_text(skill.get("description")) {
                        row.insert("description".into(), json!(description));
                    }
                    row.insert("origin".into(), json!(s(skill, "origin").unwrap_or("marketplace")));
                    row.insert("enabled".into(), json!(skill.get("enabled") != Some(&Value::Bool(false))));
                    row.insert("state".into(), skill.get("state").cloned().unwrap_or(Value::Null));
                    row.insert("installedVersion".into(), skill.get("installedVersion").cloned().unwrap_or(Value::Null));
                    if let Some(problem) = skill.get("problem").filter(|p| !p.is_null()) {
                        row.insert("problem".into(), problem.clone());
                    }
                    Value::Object(row)
                })
                .collect();
            out.insert("skills".into(), Value::Array(listed));
        }
        Err(error) => {
            out.insert("skillsError".into(), json!(error.to_string()));
        }
    }
    let routines: Vec<Value> = crate::routine_crud::list(host, &agent_id)
        .unwrap_or_default()
        .iter()
        .map(|routine| {
            json!({
                "id": routine.get("id"),
                "name": routine.get("name"),
                "active": routine.get("active"),
                "schedule": routine.pointer("/trigger/schedule"),
                "nextRunAt": routine.pointer("/trigger/nextRunAt"),
            })
        })
        .collect();
    out.insert("routines".into(), Value::Array(routines));
    out.insert(
        "mcpServers".into(),
        Value::Array(mcp_servers.iter().map(|server| json!({ "name": server.get("name"), "transport": server.get("transport") })).collect()),
    );
    Ok(tool_text(&env.redact_text(&Value::Object(out).to_string())))
}

/// `loadAvatarFile(path, workspacePath)`: `(mimeType, bytes)`.
pub(super) fn load_avatar(path: &str, workspace: &str) -> Fail<(String, Vec<u8>)> {
    let full = std::path::Path::new(workspace).join(path);
    let metadata = std::fs::metadata(&full).map_err(|_| "CodeBot could not open the avatar file. Use an existing local image path.".to_string())?;
    if !metadata.is_file() {
        return Err("The avatar path must refer to a regular file.".into());
    }
    if metadata.len() > AVATAR_STORED_BYTES as u64 {
        return Err(SIZE_ERROR.into());
    }
    let bytes = std::fs::read(&full).map_err(|_| "CodeBot could not open the avatar file. Use an existing local image path.".to_string())?;
    if bytes.len() > AVATAR_STORED_BYTES {
        return Err(SIZE_ERROR.into());
    }
    let Some(mime) = AVATAR_MIME_TYPES.iter().find(|mime| is_valid_avatar_image(mime, &bytes)) else {
        return Err(if bytes.starts_with(b"GIF8") { GIF_ERROR } else { "Choose a valid PNG, JPEG, or WebP avatar image." }.into());
    };
    if *mime == "image/webp" {
        let declared = bytes.get(4..8).map_or(0, |b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]) as usize);
        if bytes.len() < 8 + declared {
            return Err(DAMAGED_ERROR.into());
        }
    }
    Ok(((*mime).to_string(), bytes))
}

async fn apply_update(env: &HostEnv, input: Map<String, Value>, sender: &str) -> Res<Value> {
    crate::lifecycle::service::update(env.host(), input, Some(sender), true)
        .await
        .map(Value::Object)
        .map_err(|error| err(error.message))
}

async fn update_profile(env: &HostEnv, params: &Value, sender: &str) -> Res<Value> {
    let args = parse(&update_profile_schema(), params, true)?;
    let hooks = Hooks { env };
    let has = |key: &str| args.get(key).is_some();
    if has("avatarPath") && has("avatarSeed") {
        return Err(err("Use avatarPath or avatarSeed, not both.".into()));
    }
    let any = ["name", "title", "description", "avatarSeed", "notifications", "provider", "model", "reasoningEffort", "providerAccountId", "backupModels", "access", "computerUse", "avatarHue", "avatarPath"]
        .iter()
        .any(|key| has(key));
    if !any {
        return Err(err("At least one profile field is required.".into()));
    }
    let agents = hooks.list_agents()?;
    let Some(sender_agent) = agents.iter().find(|agent| s(agent, "id") == Some(sender)).cloned() else {
        return Err(err("The calling agent no longer exists.".into()));
    };
    let agent_id = sv(&args, "agentId");
    let target = require_agent(&hooks, &agent_id)?;
    let access = s(&args, "access");
    let computer_use = args.get("computerUse").and_then(Value::as_bool);
    if widens(&target, access, computer_use) {
        return Ok(tool_failure(&text("error.agent.onlyUserWidensSettings")));
    }
    let account_arg = args.get("providerAccountId");
    let account_for = |provider: &str| -> Option<String> {
        match account_arg {
            Some(value) => value.as_str().map(str::to_string),
            None if Some(provider) == s(&target, "provider") => s(&target, "providerAccountId").map(str::to_string),
            None => None,
        }
    };
    let request = ModelRequest::of(&args);
    let requested_provider = request.provider.clone().unwrap_or_else(|| sv(&target, "provider"));
    let models = hooks.agent_models(&requested_provider, account_for(&requested_provider).as_deref());
    let runtime = requested_runtime(&target, &request, &models).map_err(err)?;
    require_runnable_change(&target, &runtime, &hooks.statuses()).map_err(err)?;
    let own_provider = runtime.get("provider").and_then(Value::as_str).map_or_else(|| sv(&target, "provider"), str::to_string);
    let mut after = Map::new();
    after.insert("provider".into(), json!(own_provider));
    after.insert("model".into(), runtime.get("model").cloned().unwrap_or_else(|| target.get("model").cloned().unwrap_or(Value::Null)));
    if let Some(account) = account_for(&own_provider) {
        after.insert("providerAccountId".into(), json!(account));
    }
    let after = Value::Object(after);
    let current = crate::providers::failover::agent_model_choice(&target);
    let own = match target.get("usageLimitReturn").filter(|r| r.is_object()) {
        Some(back) if same_model_choice(&after, &current) => back.clone(),
        _ => after,
    };
    let backups = match args.get("backupModels") {
        None => None,
        Some(request) => Some(requested_backup_models(&hooks, request, &own).map_err(err)?),
    };
    let image = match s(&args, "avatarPath") {
        Some(path) => Some(load_avatar(path, s(&sender_agent, "workspacePath").unwrap_or_default()).map_err(err)?),
        None => None,
    };
    let mut input = Map::new();
    input.insert("agentId".into(), json!(agent_id));
    for key in ["name", "title", "description", "avatarSeed", "notifications"] {
        if let Some(value) = args.get(key) {
            input.insert(key.into(), value.clone());
        }
    }
    input.extend(runtime);
    if let Some(account) = account_arg {
        input.insert("providerAccountId".into(), account.clone());
    }
    if let Some(backups) = backups {
        input.insert("backupModels".into(), backups);
    }
    restriction_input(access, computer_use, &mut input);
    if let Some(hue) = args.get("avatarHue") {
        input.insert("avatarHue".into(), hue.clone());
    }
    let mut updated = apply_update(env, input, sender).await?;
    if image.is_some() || has("avatarSeed") {
        let store = env.host().store().map_err(|error| err(error.message))?;
        let picture = image.as_ref().map(|(mime, bytes)| (mime.as_str(), bytes.as_slice()));
        updated = Value::Object(store.set_avatar(&agent_id, picture).map_err(|error| err(error.message))?);
        crate::lifecycle::emit_agents_changed(env.host()).map_err(|error| err(error.message))?;
    }
    let updated_models = hooks.agent_models(&sv(&updated, "provider"), s(&updated, "providerAccountId"));
    let mut out = Map::new();
    for key in ["id", "name", "title", "description", "avatarSeed", "avatarHue", "avatarUrl", "provider", "model"] {
        out.insert(key.into(), updated.get(key).cloned().unwrap_or(Value::Null));
    }
    agent_reasoning_effort(&updated, &updated_models, &mut out);
    if let Some(pending) = updated.get("pendingRuntime").filter(|p| p.is_object()) {
        out.insert("pendingRuntime".into(), pending.clone());
    }
    agent_account_setup(&updated, &mut out);
    out.insert("access".into(), json!(if workspace_access(&updated) { "workspace" } else { "full" }));
    out.insert("computerUse".into(), json!(computer_use_enabled(&updated)));
    out.insert("notifications".into(), updated.get("notifications").cloned().unwrap_or(Value::Null));
    Ok(tool_text(&Value::Object(out).to_string()))
}

async fn update_agents(env: &HostEnv, params: &Value, sender: &str) -> Res<Value> {
    let args = parse(&update_agents_schema(), params, true)?;
    let hooks = Hooks { env };
    let request = ModelRequest::of(&args);
    let access = s(&args, "access");
    let computer_use = args.get("computerUse").and_then(Value::as_bool);
    let notifications = args.get("notifications").cloned();
    if request.empty() && access.is_none() && computer_use.is_none() && notifications.is_none() {
        return Err(err("At least one setting is required.".into()));
    }
    if !hooks.list_agents()?.iter().any(|agent| s(agent, "id") == Some(sender)) {
        return Err(err("The calling agent no longer exists.".into()));
    }
    if request.provider.is_some() || request.model.is_some() {
        requested_tool_model(&request, &hooks.list_models()).map_err(err)?;
    }
    let mut results = Vec::new();
    let ids: Vec<String> = args["agentIds"].as_array().map(|ids| ids.iter().filter_map(Value::as_str).map(str::to_string).collect()).unwrap_or_default();
    for agent_id in ids {
        let outcome: Result<Value, String> = async {
            let agents = hooks.list_agents().map_err(|error| error.message())?;
            let Some(target) = agents.iter().find(|agent| s(agent, "id") == Some(agent_id.as_str())).cloned() else {
                return Err(unknown_agent(&agent_id, &agents));
            };
            if widens(&target, access, computer_use) {
                return Err(text("error.agent.onlyUserWidensSettings"));
            }
            let own_provider = request.provider.clone().unwrap_or_else(|| sv(&target, "provider"));
            let account = if Some(own_provider.as_str()) == s(&target, "provider") { s(&target, "providerAccountId") } else { None };
            let models = hooks.agent_models(&own_provider, account);
            let runtime = requested_runtime(&target, &request, &models)?;
            require_runnable_change(&target, &runtime, &hooks.statuses())?;
            let mut input = Map::new();
            input.insert("agentId".into(), json!(agent_id));
            if let Some(notifications) = &notifications {
                input.insert("notifications".into(), notifications.clone());
            }
            input.extend(runtime);
            restriction_input(access, computer_use, &mut input);
            let updated = apply_update(env, input, sender).await.map_err(|error| error.message())?;
            let updated_models = hooks.agent_models(&sv(&updated, "provider"), s(&updated, "providerAccountId"));
            let mut row = Map::new();
            row.insert("agentId".into(), json!(agent_id));
            row.insert("ok".into(), json!(true));
            row.insert("name".into(), updated.get("name").cloned().unwrap_or(Value::Null));
            row.insert("provider".into(), updated.get("provider").cloned().unwrap_or(Value::Null));
            row.insert("model".into(), updated.get("model").cloned().unwrap_or(Value::Null));
            agent_reasoning_effort(&updated, &updated_models, &mut row);
            if let Some(pending) = updated.get("pendingRuntime").filter(|p| p.is_object()) {
                row.insert("pendingRuntime".into(), pending.clone());
            }
            row.insert("access".into(), json!(if workspace_access(&updated) { "workspace" } else { "full" }));
            row.insert("computerUse".into(), json!(computer_use_enabled(&updated)));
            row.insert("notifications".into(), updated.get("notifications").cloned().unwrap_or(Value::Null));
            Ok(Value::Object(row))
        }
        .await;
        results.push(match outcome {
            Ok(row) => row,
            Err(message) => {
                let message = env.redact_mcp(&message);
                tracing::warn!(agent_id, error = %message, "An agent in update_agents was not updated.");
                json!({ "agentId": agent_id, "ok": false, "error": message })
            }
        });
    }
    let updated = results.iter().filter(|row| row.get("ok") == Some(&Value::Bool(true))).count();
    Ok(tool_result(&json!({ "updated": updated, "failed": results.len() - updated, "results": results })))
}

// ------------------------------------------------------------------ refusedModelChoice

/// `(?:^|[^a-z])word(?:[^a-z]|$)`, case-insensitive.
fn has_word(text: &str, word: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    let bytes = lower.as_bytes();
    let mut from = 0;
    while let Some(found) = lower[from..].find(word) {
        let start = from + found;
        let end = start + word.len();
        let before = start == 0 || !bytes[start - 1].is_ascii_lowercase();
        let after = end >= bytes.len() || !bytes[end].is_ascii_lowercase();
        if before && after {
            return true;
        }
        from = start + 1;
    }
    false
}

fn is_opus_model(model: &str) -> bool {
    has_word(model, "opus")
}

/// `isBelowOpus({ provider, model })`.
fn is_below_opus(provider: &str, model: &str) -> bool {
    if provider != "claude" || model.is_empty() {
        return false;
    }
    let id = model.find('/').map_or(model, |slash| &model[slash + 1..]);
    let claude = id == model || ["claude", "opus", "sonnet", "haiku", "fable"].iter().any(|word| has_word(id, word));
    claude && !is_opus_model(model)
}

/// `listedOpus(hooks)`.
fn listed_opus(hooks: &Hooks<'_>) -> Option<Value> {
    let models = hooks.list_models();
    let opus = new_agent_model("claude", &models)?.clone();
    (is_opus_model(&sv(&opus, "id")) && provider_can_run("claude", &hooks.statuses())).then_some(opus)
}

struct Asked {
    provider: String,
    model: String,
    reason: String,
    inherited: bool,
}

fn model_name(models: &[Value], provider: &str, model: &str) -> String {
    models.iter().find(|m| is_provider(m, provider) && s(m, "id") == Some(model)).and_then(|m| s(m, "name")).unwrap_or(model).to_string()
}

/// `askedCreation(params, caller, hooks)` (with `creationModelRequest`).
fn asked_creation(hooks: &Hooks<'_>, params: &Value, caller: &Value) -> Fail<Vec<Asked>> {
    let Ok(args) = create_agent_schema().safe_parse(params.get("arguments")) else { return Ok(Vec::new()) };
    let request = ModelRequest::of(&args);
    let listed = hooks.list_models();
    let caller_provider = sv(caller, "provider");
    let caller_model = sv(caller, "model");
    let (requested, inherited) = if let Some(named) = requested_tool_model(&request, &listed)? {
        let provider = sv(&named, "provider");
        if !provider_can_run(&provider, &hooks.statuses()) {
            return Err("provider not ready".into());
        }
        (Some(named), false)
    } else {
        let opus = if is_below_opus(&caller_provider, &caller_model) { listed_opus(hooks) } else { None };
        let inherited = if opus.is_none() {
            listed.iter().find(|m| is_provider(m, &caller_provider) && sv(m, "id") == caller_model).cloned()
        } else {
            None
        };
        if opus.is_none() && inherited.is_none() && (caller_provider == "acp" || !listed.iter().any(|m| is_provider(m, &caller_provider))) {
            return Err("creator model not listed".into());
        }
        let is_inherited = inherited.is_some();
        let requested = opus.or(inherited);
        if let (Some(requested), Some(effort)) = (&requested, request.effort.as_deref()) {
            require_reasoning_effort(requested, effort)?;
        }
        (requested, is_inherited)
    };
    let Some(requested) = requested else { return Ok(Vec::new()) };
    if inherited && caller_provider != "claude" {
        return Ok(Vec::new());
    }
    let name = sv(&args, "name");
    Ok(vec![Asked {
        provider: sv(&requested, "provider"),
        model: sv(&requested, "id"),
        inherited,
        reason: text_with("status.agent.createWithModel", &[("agent", Param::Text(&name)), ("model", Param::Text(&sv(&requested, "name")))]),
    }])
}

/// `askedChanges(params, hooks)` (with `requestedChange` and `changedModel`).
fn asked_changes(hooks: &Hooks<'_>, params: &Value) -> Fail<Vec<Asked>> {
    let tool = s(params, "tool").unwrap_or_default();
    let schema = if tool == "update_profile" { update_profile_schema() } else { update_agents_schema() };
    let Ok(args) = schema.safe_parse(params.get("arguments")) else { return Ok(Vec::new()) };
    let (agent_ids, account_arg, backups): (Vec<String>, Option<Value>, Vec<Value>) = if tool == "update_profile" {
        let backups = args
            .pointer("/backupModels/order")
            .and_then(Value::as_array)
            .map(|order| {
                order
                    .iter()
                    .map(|choice| {
                        let mut out = Map::new();
                        out.insert("provider".into(), choice.get("provider").cloned().unwrap_or(Value::Null));
                        out.insert("model".into(), choice.get("model").cloned().unwrap_or(Value::Null));
                        if let Some(account) = truthy_text(choice.get("providerAccountId")) {
                            out.insert("providerAccountId".into(), json!(account));
                        }
                        Value::Object(out)
                    })
                    .collect()
            })
            .unwrap_or_default();
        (vec![sv(&args, "agentId")], args.get("providerAccountId").cloned(), backups)
    } else {
        (args["agentIds"].as_array().map(|ids| ids.iter().filter_map(Value::as_str).map(str::to_string).collect()).unwrap_or_default(), None, Vec::new())
    };
    let request = ModelRequest::of(&args);
    let agents = hooks.list_agents().map_err(|error| error.message())?;
    let mut groups: Vec<(String, String, String, Vec<String>)> = Vec::new();
    let mut asked = Vec::new();
    for agent_id in agent_ids {
        let Some(target) = agents.iter().find(|agent| s(agent, "id") == Some(agent_id.as_str())) else { continue };
        if request.provider.is_some() || request.model.is_some() {
            let provider = request.provider.clone().unwrap_or_else(|| sv(target, "provider"));
            let own_account = if Some(provider.as_str()) == s(target, "provider") { s(target, "providerAccountId").map(str::to_string) } else { None };
            let account = match &account_arg {
                None => own_account,
                Some(value) => value.as_str().map(str::to_string),
            };
            let models = hooks.agent_models(&provider, account.as_deref());
            let runtime = requested_runtime(target, &request, &models)?;
            require_runnable_change(target, &runtime, &hooks.statuses())?;
            if let Some(model) = runtime.get("model").and_then(Value::as_str) {
                let current = target.get("pendingRuntime").filter(|p| p.is_object()).unwrap_or(target);
                let next_provider = runtime.get("provider").and_then(Value::as_str).map_or_else(|| sv(target, "provider"), str::to_string);
                if !(Some(next_provider.as_str()) == s(current, "provider") && Some(model) == s(current, "model")) {
                    let name = model_name(&models, &next_provider, model);
                    let target_name = sv(target, "name");
                    match groups.iter_mut().find(|(p, m, _, _)| *p == next_provider && m == model) {
                        Some(group) => group.3.push(target_name),
                        None => groups.push((next_provider, model.to_string(), name, vec![target_name])),
                    }
                }
            }
        }
        for choice in &backups {
            let provider = sv(choice, "provider");
            let model = sv(choice, "model");
            if !is_below_opus(&provider, &model) {
                continue;
            }
            let known = target.pointer("/backupModels/order").and_then(Value::as_array).is_some_and(|order| order.iter().any(|other| same_model_choice(other, choice)));
            if known {
                continue;
            }
            let name = model_name(&hooks.agent_models(&provider, s(choice, "providerAccountId")), &provider, &model);
            asked.push(Asked {
                reason: text_with("status.agent.addBackupModel", &[("agent", Param::Text(&sv(target, "name"))), ("model", Param::Text(&name))]),
                provider,
                model,
                inherited: false,
            });
        }
    }
    for (provider, model, name, names) in groups {
        asked.push(Asked {
            reason: text_with("status.agent.changeModel", &[("agents", Param::Text(&names.join(", "))), ("model", Param::Text(&name))]),
            provider,
            model,
            inherited: false,
        });
    }
    Ok(asked)
}

/// `refusedModelChoice(params, hooks, approval)`: a model below Opus needs a person's message, and the owner accepts
/// it on a card. `None`: the call goes on.
pub(super) async fn refused_model_choice(env: &HostEnv, request: &ToolRequest, params: &Value, sender: &str) -> Res<Option<Value>> {
    let hooks = Hooks { env };
    let opus = listed_opus(&hooks);
    let caller = hooks.list_agents()?.into_iter().find(|agent| s(agent, "id") == Some(sender));
    let choices = if s(params, "tool") == Some("create_agent") {
        match &caller {
            Some(caller) => asked_creation(&hooks, params, caller).unwrap_or_default(),
            None => Vec::new(),
        }
    } else {
        asked_changes(&hooks, params).unwrap_or_default()
    };
    let asked: Vec<Asked> = choices.into_iter().filter(|choice| is_below_opus(&choice.provider, &choice.model)).collect();
    if asked.is_empty() {
        return Ok(None);
    }
    let turn_id = s(params, "turnId").unwrap_or_default();
    let thread_id = s(params, "threadId").unwrap_or_default();
    let by_person = super::turn::requested_by_person_in(env, sender, turn_id, thread_id)?;
    let opus_id = opus.as_ref().map(|opus| sv(opus, "id"));
    if !by_person {
        let Some(refused) = asked.iter().find(|choice| !choice.inherited) else { return Ok(None) };
        return Ok(Some(tool_failure(&format!(
            "Nothing was changed. {} is below Opus, and only a person's message, in your CodeBot chat or a thread they opened, can choose it. Continue with {}, or tell the user. Do not retry with this model in this turn.",
            refused.model,
            opus_id.as_deref().unwrap_or("the current model")
        ))));
    }
    for choice in &asked {
        let approval = json!({
            "requestId": request.id_json(),
            "agentId": sender,
            "threadId": env.public_thread_id(sender, thread_id)?,
            "turnId": params.get("turnId").cloned().unwrap_or(Value::Null),
            "kind": "permissions",
            "command": null,
            "cwd": null,
            "reason": choice.reason,
            "grantRoot": null,
            "permissions": null,
        });
        let decision = crate::attention::await_tool_approval(
            env.host(),
            env.shared_client()?,
            &request.to_json(),
            request.signal.is_cancelled(),
            &approval,
            false,
            true,
        )
        .await
        .map_err(|error| err(error.message))?;
        if decision == "accept" || decision == "acceptForSession" {
            continue;
        }
        return Ok(Some(tool_result(&if decision == "cancel" {
            json!({ "status": "cancelled", "next": "Nobody answered the card, so nothing was changed." })
        } else {
            json!({
                "status": "declined",
                "next": format!(
                    "The user selected Deny, so nothing was changed. Do not choose this model another way, and do not ask again for this request.{}",
                    opus_id.as_deref().map(|id| format!(" You can use {id}.")).unwrap_or_default()
                ),
            })
        })));
    }
    Ok(None)
}
