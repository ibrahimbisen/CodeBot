//! The provider routes of `route-providers.ts` (`providers-v1` to `providers-v8`, `custom-provider-harness-v1`,
//! `custom-provider-edit-v1`, `custom-provider-harness-choice-v1`): sign-in codes, API keys, the provider runtimes and
//! the custom providers of the host, for owners and admins.
//!
//! A refused input is 400 with its text; a failure of the service is 409 with its text (the port redacts it).
use std::sync::Arc;

use codebot_team::error::HttpError;
use serde_json::{Map, Value, json};

use super::agent_view::require_admin;
use super::{RouteAnswer, RouteRequest, ServiceFailure, js_slice};
use crate::ports::BoxFuture;
use crate::texts::text;

const V1: &str = "providers-v1";
const V2: &str = "providers-v2";
const V3: &str = "providers-v3";
const V4: &str = "providers-v4";
const V5: &str = "providers-v5";
const V8: &str = "providers-v8";
const HARNESS: &str = "custom-provider-harness-v1";
const EDIT: &str = "custom-provider-edit-v1";
const CHOICE: &str = "custom-provider-harness-choice-v1";

const CLAUDE_API_KEY: &str = "claude-api-key-v1";
const CODEX_API_KEY: &str = "codex-api-key-v1";
const MISTRAL_CODE_SIGN_IN: &str = "mistral-code-sign-in-v1";
const ANTIGRAVITY_CODE_SIGN_IN: &str = "antigravity-code-sign-in-v1";

/// The capabilities of these routes.
pub const CAPABILITIES: &[&str] = &[
    V1,
    V2,
    V3,
    V4,
    V5,
    V8,
    HARNESS,
    EDIT,
    CHOICE,
    CLAUDE_API_KEY,
    CODEX_API_KEY,
    MISTRAL_CODE_SIGN_IN,
    ANTIGRAVITY_CODE_SIGN_IN,
];

const RUNTIME_MESSAGE_LIMIT: usize = 1024;
const WIRE_PROVIDERS: &[&str] = &["codex", "claude", "grok", "opencode"];
const WIRE_PROVIDERS_V2: &[&str] = &["codex", "claude", "grok", "opencode", "antigravity"];
const SIGN_IN_V3: &[&str] = &["codex", "claude", "grok"];
const SIGN_IN_V4: &[&str] = &["codex", "claude", "grok", "cursor", "cline"];
const RUNTIMES_V4: &[&str] = &["codex", "claude", "grok", "opencode", "antigravity", "cursor", "cline"];
const RUNTIMES_V5: &[&str] = &["codex", "claude", "grok", "opencode", "antigravity", "cursor", "cline", "pi", "muse"];
const DEFAULT_HARNESS: &str = "opencode";

/// The provider lists of `@codebot/contracts/agent-providers` that the routes need.
pub struct ProviderLists {
    pub agent: &'static [&'static str],
    pub managed: &'static [&'static str],
    pub tool_runtimes: &'static [&'static str],
    pub key_only: &'static [&'static str],
    pub installers: &'static [&'static str],
}

/// The runtime actions of the provider runtime manager.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RuntimeAction {
    Status,
    Download,
    Cancel,
    Check,
}

/// `admin.providers` (`service`, `credentials`, `runtimes`, `customProviders`) of the host. A failure of a service is
/// [`ServiceFailure::Conflict`] with the redacted text; a refused input is [`ServiceFailure::Input`].
pub trait TeamProviders: Send + Sync {
    fn lists(&self) -> &ProviderLists;
    /// `sourceText("error.provider.noCodeSignIn", { provider: agentProviderName(id) })`.
    fn no_code_sign_in(&self, provider: &str) -> String;
    /// `normalizePastedCode(code)`, then `registerSecretValue(code)`.
    fn pasted_code(&self, code: &str) -> Result<String, String>;
    /// `parseProviderApiKeyInput(body)`: `(provider, key)`.
    fn parse_api_key(&self, body: &Map<String, Value>) -> Result<(String, String), String>;
    fn start_code_login<'a>(&'a self, provider: &'a str) -> BoxFuture<'a, Result<Value, ServiceFailure>>;
    fn submit_code_login<'a>(&'a self, provider: &'a str, code: &'a str) -> BoxFuture<'a, Result<(), ServiceFailure>>;
    fn cancel_code_login<'a>(&'a self, provider: &'a str) -> BoxFuture<'a, Result<(), ServiceFailure>>;
    /// `"missing"`, `"saved"` or `"unreadable"` (Codex: its key in use).
    fn api_key_status<'a>(&'a self, provider: &'a str) -> BoxFuture<'a, Result<String, ServiceFailure>>;
    fn set_api_key<'a>(&'a self, provider: &'a str, key: &'a str) -> BoxFuture<'a, Result<(), ServiceFailure>>;
    fn clear_api_key<'a>(&'a self, provider: &'a str) -> BoxFuture<'a, Result<(), ServiceFailure>>;
    /// The runtime snapshot after the action (`provider` for a download or a cancel).
    fn runtimes<'a>(&'a self, action: RuntimeAction, provider: Option<&'a str>) -> BoxFuture<'a, Result<Value, ServiceFailure>>;
    /// `customProviders.list()`.
    fn custom_list(&self) -> Value;
    /// `customProviders.save(parseSaveCustomProvider(body))`.
    fn custom_save(&self, body: Value) -> BoxFuture<'_, Result<Value, ServiceFailure>>;
    /// `peerUpdate(parseUpdateCustomProvider(body))`; with `choice`, `peerHarnessUpdate(input, harness)` (no harness:
    /// a failure "Unknown harness.").
    fn custom_update(&self, body: Value, choice: bool) -> BoxFuture<'_, Result<Value, ServiceFailure>>;
    /// `customProviders.remove(parseDeleteCustomProvider(body).id)`.
    fn custom_remove(&self, body: Value) -> BoxFuture<'_, Result<Value, ServiceFailure>>;
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Op {
    CodeStart,
    CodeSubmit,
    CodeCancel,
    KeyState,
    KeySet,
    KeyClear,
    Runtime(RuntimeAction),
    CustomList,
    CustomSave,
    CustomUpdate,
    CustomDelete,
}

/// The capability and the operation of a route.
fn route(path: &str) -> Option<(&'static str, Op)> {
    use RuntimeAction::{Cancel, Check, Download, Status};
    let rest = path.strip_prefix("/v1/admin/providers/")?;
    let (version, tail) = match rest.split_once('/') {
        Some((head @ ("v2" | "v3" | "v4" | "v5" | "v8" | "custom-harness" | "custom-edit" | "custom-harness-choice"), tail)) => {
            (head, tail)
        }
        _ => ("v1", rest),
    };
    let capability = match version {
        "v1" => V1,
        "v2" => V2,
        "v3" => V3,
        "v4" => V4,
        "v5" => V5,
        "v8" => V8,
        "custom-harness" => HARNESS,
        "custom-edit" => EDIT,
        _ => CHOICE,
    };
    let op = match (version, tail) {
        ("v1" | "v3" | "v4" | "v5" | "v8", "code-login/start") => Op::CodeStart,
        ("v3" | "v4" | "v5" | "v8", "code-login/submit") => Op::CodeSubmit,
        ("v1" | "v3" | "v4" | "v5" | "v8", "code-login/cancel") => Op::CodeCancel,
        ("v1" | "v5" | "v8", "api-key/state") => Op::KeyState,
        ("v1" | "v5" | "v8", "api-key/set") => Op::KeySet,
        ("v1" | "v5" | "v8", "api-key/clear") => Op::KeyClear,
        ("v1" | "v2" | "v4" | "v5" | "v8", "runtimes/status") => Op::Runtime(Status),
        ("v1" | "v2" | "v4" | "v5" | "v8", "runtimes/download") => Op::Runtime(Download),
        ("v1" | "v2" | "v4" | "v5" | "v8", "runtimes/cancel") => Op::Runtime(Cancel),
        ("v1" | "v2" | "v4" | "v5" | "v8", "runtimes/check-updates") => Op::Runtime(Check),
        ("v1" | "custom-harness" | "custom-edit" | "custom-harness-choice", "custom/list" | "list") => Op::CustomList,
        ("v1" | "custom-harness" | "custom-edit" | "custom-harness-choice", "custom/save" | "save") => Op::CustomSave,
        ("v1" | "custom-harness" | "custom-edit" | "custom-harness-choice", "custom/delete" | "delete") => Op::CustomDelete,
        ("custom-edit" | "custom-harness-choice", "update") => Op::CustomUpdate,
        _ => return None,
    };
    let custom_tail = matches!(tail, "list" | "save" | "delete" | "update");
    if (version == "v1") == custom_tail && matches!(op, Op::CustomList | Op::CustomSave | Op::CustomDelete | Op::CustomUpdate) {
        return None;
    }
    Some((capability, op))
}

fn bad(message: impl Into<String>) -> HttpError {
    HttpError::new(400, message)
}

fn unknown() -> HttpError {
    bad("Unknown provider.")
}

fn not_managed() -> HttpError {
    bad(text("error.team.providerNotManaged"))
}

/// The catch of the route: a service failure is 409 with its (redacted) text.
fn conflict(failure: ServiceFailure) -> HttpError {
    match failure {
        ServiceFailure::Input(message) => HttpError::new(400, message),
        ServiceFailure::Conflict(message) | ServiceFailure::Failed(message) => HttpError::new(409, message),
    }
}

struct Parse<'a> {
    providers: &'a dyn TeamProviders,
    body: &'a Map<String, Value>,
}

impl Parse<'_> {
    /// `parseProviderId(body.provider)`.
    fn agent(&self) -> Result<String, HttpError> {
        let lists = self.providers.lists();
        match self.body.get("provider").and_then(Value::as_str) {
            Some(id) if lists.agent.contains(&id) => Ok(id.to_string()),
            _ => Err(unknown()),
        }
    }

    fn one_of(&self, allowed: &[&str]) -> Result<String, HttpError> {
        let id = self.agent()?;
        if allowed.contains(&id.as_str()) { Ok(id) } else { Err(unknown()) }
    }

    fn managed(&self, id: &str) -> bool {
        self.providers.lists().managed.contains(&id)
    }

    /// `managedProvider` (v1): a wire provider that the host manages.
    fn managed_v1(&self) -> Result<String, HttpError> {
        let id = self.one_of(WIRE_PROVIDERS)?;
        if self.managed(&id) { Ok(id) } else { Err(not_managed()) }
    }

    /// `managedProviderV2` and `managedProviderV4`.
    fn managed_in(&self, allowed: &[&str]) -> Result<String, HttpError> {
        let id = self.agent()?;
        if !self.managed(&id) {
            return Err(not_managed());
        }
        if allowed.contains(&id.as_str()) { Ok(id) } else { Err(unknown()) }
    }

    /// `managedProviderV8`.
    fn managed_v8(&self) -> Result<String, HttpError> {
        let id = self.agent()?;
        if self.managed(&id) { Ok(id) } else { Err(not_managed()) }
    }

    /// `downloadableProviderV8`.
    fn downloadable_v8(&self) -> Result<String, HttpError> {
        let id = self.agent()?;
        let lists = self.providers.lists();
        if self.managed(&id) || lists.installers.contains(&id.as_str()) { Ok(id) } else { Err(not_managed()) }
    }

    /// `keyProviderV8`.
    fn key_v8(&self) -> Result<String, HttpError> {
        let id = self.agent()?;
        if self.providers.lists().key_only.contains(&id.as_str()) { Ok(id) } else { self.managed_v8() }
    }

    /// `pastedCode(body)`.
    fn code(&self) -> Result<String, HttpError> {
        let Some(code) = self.body.get("code").and_then(Value::as_str) else { return Err(bad("Invalid sign-in code.")) };
        self.providers.pasted_code(code).map_err(bad)
    }

    fn api_key(&self) -> Result<(String, String), HttpError> {
        self.providers.parse_api_key(self.body).map_err(bad)
    }
}

/// `wireStatus(status)`.
fn wire_status(status: Option<&Value>) -> Value {
    let mut status = status.cloned().unwrap_or_else(|| json!({}));
    if let Some(fields) = status.as_object_mut() {
        let message = fields.get("message").and_then(Value::as_str).map(|message| js_slice(message, RUNTIME_MESSAGE_LIMIT));
        fields.insert("message".into(), message.map_or(Value::Null, Value::String));
    }
    status
}

/// `wireSnapshot` (v1), `wireSnapshotV2`, `wireSnapshotV4`, `wireSnapshotV5`: the providers of the version.
fn wire_snapshot(snapshot: &Value, providers: &[&str]) -> Value {
    let mut wire = Map::new();
    for id in providers {
        wire.insert((*id).to_string(), wire_status(snapshot.pointer(&format!("/providers/{id}"))));
    }
    json!({
        "revision": snapshot.get("revision").cloned().unwrap_or(json!(0)),
        "providers": wire,
        "toolRuntimes": { "bun": wire_status(snapshot.pointer("/toolRuntimes/bun")) },
    })
}

fn with_id(id: &str, status: &Value) -> Value {
    let mut row = Map::new();
    row.insert("id".into(), json!(id));
    if let Some(fields) = wire_status(Some(status)).as_object() {
        for (key, value) in fields {
            row.insert(key.clone(), value.clone());
        }
    }
    Value::Object(row)
}

/// `wireSnapshotV8(snapshot)`.
fn wire_snapshot_v8(snapshot: &Value, lists: &ProviderLists) -> Value {
    let providers: Vec<Value> = lists
        .managed
        .iter()
        .chain(lists.installers.iter())
        .filter_map(|id| snapshot.pointer(&format!("/providers/{id}")).map(|status| with_id(id, status)))
        .collect();
    let tools: Vec<Value> = lists
        .tool_runtimes
        .iter()
        .filter_map(|id| snapshot.pointer(&format!("/toolRuntimes/{id}")).map(|status| with_id(id, status)))
        .collect();
    json!({ "revision": snapshot.get("revision").cloned().unwrap_or(json!(0)), "providers": providers, "toolRuntimes": tools })
}

fn wire_snapshot_for(capability: &str, snapshot: &Value, lists: &ProviderLists) -> Value {
    match capability {
        V1 => wire_snapshot(snapshot, WIRE_PROVIDERS),
        V2 => wire_snapshot(snapshot, WIRE_PROVIDERS_V2),
        V4 => wire_snapshot(snapshot, RUNTIMES_V4),
        V5 => wire_snapshot(snapshot, RUNTIMES_V5),
        _ => wire_snapshot_v8(snapshot, lists),
    }
}

/// `wireCustomProvider`, `wireHarnessCustomProvider` or `wireEditCustomProvider` for the route's capability.
fn wire_custom(capability: &str, provider: &Value) -> Value {
    let mut wire = provider.clone();
    let Some(fields) = wire.as_object_mut() else { return wire };
    let header_names = fields.remove("headerNames");
    let harness = fields.remove("harness");
    if let Some(models) = fields.get_mut("models").and_then(Value::as_array_mut) {
        for model in models.iter_mut() {
            *model = json!({ "id": model.get("id").cloned().unwrap_or(Value::Null), "name": model.get("name").cloned().unwrap_or(Value::Null) });
        }
    }
    if capability == V1 {
        return wire;
    }
    fields.insert("harness".into(), harness.filter(|harness| !harness.is_null()).unwrap_or_else(|| json!(DEFAULT_HARNESS)));
    if capability == HARNESS {
        return wire;
    }
    fields.insert("headerNames".into(), header_names.filter(|names| !names.is_null()).unwrap_or_else(|| json!([])));
    wire
}

fn wire_custom_list(capability: &str, list: &Value) -> Value {
    Value::Array(list.as_array().into_iter().flatten().map(|provider| wire_custom(capability, provider)).collect())
}

/// `wireResult(route, result)`.
fn wire_result(capability: &str, mut result: Value) -> Value {
    if let Some(providers) = result.get("providers") {
        let wire = wire_custom_list(capability, providers);
        result["providers"] = wire;
    }
    result
}

/// `releasedSaveBody(body)`: no harness, and only the released model fields.
fn released_save_body(body: &Map<String, Value>) -> Map<String, Value> {
    let mut released = body.clone();
    released.remove("harness");
    if let Some(models) = released.get_mut("models").and_then(Value::as_array_mut) {
        for model in models.iter_mut() {
            if let Some(fields) = model.as_object_mut() {
                for key in ["contextWindow", "maxOutput", "reasoningEfforts", "inputs"] {
                    fields.remove(key);
                }
            }
        }
    }
    released
}

/// `harnessChoiceBody(body)`.
fn harness_choice_body(body: &Map<String, Value>) -> Map<String, Value> {
    let mut released = released_save_body(body);
    if let Some(harness) = body.get("harness") {
        released.insert("harness".into(), harness.clone());
    }
    released
}

/// `routeProviders`; `None` when no route matches.
pub async fn route_providers(
    request: &RouteRequest<'_>,
    providers: Option<&Arc<dyn TeamProviders>>,
) -> Result<Option<RouteAnswer>, HttpError> {
    if request.method != "POST" {
        return Ok(None);
    }
    let Some((capability, op)) = route(request.path) else { return Ok(None) };
    let Some(providers) = providers.filter(|_| request.has(capability)) else {
        return Err(HttpError::new(400, text("error.team.providersUnsupported")));
    };
    require_admin(request)?;
    let body = request.body()?;
    let parse = Parse { providers: providers.as_ref(), body: &body };
    let lists = providers.lists();
    let ok = |value: Value| Ok(Some(RouteAnswer::Json(200, value)));
    match op {
        Op::CodeStart => {
            let id = match capability {
                V1 => parse.one_of(WIRE_PROVIDERS)?,
                V3 => parse.one_of(SIGN_IN_V3)?,
                V4 | V5 => parse.one_of(SIGN_IN_V4)?,
                _ => parse.agent()?,
            };
            if capability == V1 && id != "codex" {
                return Err(HttpError::new(409, providers.no_code_sign_in(&id)));
            }
            ok(providers.start_code_login(&id).await.map_err(conflict)?)
        }
        Op::CodeSubmit => {
            let id = match capability {
                V3 => parse.one_of(SIGN_IN_V3)?,
                V4 | V5 => parse.one_of(SIGN_IN_V4)?,
                _ => parse.agent()?,
            };
            let code = parse.code()?;
            providers.submit_code_login(&id, &code).await.map_err(conflict)?;
            ok(json!({}))
        }
        Op::CodeCancel => {
            let id = match capability {
                V1 => parse.one_of(WIRE_PROVIDERS)?,
                V3 => parse.one_of(SIGN_IN_V3)?,
                V4 | V5 => parse.one_of(SIGN_IN_V4)?,
                _ => parse.agent()?,
            };
            if capability != V1 || id == "codex" {
                providers.cancel_code_login(&id).await.map_err(conflict)?;
            }
            ok(json!({}))
        }
        Op::KeyState | Op::KeyClear => {
            let id = match capability {
                V8 => parse.key_v8()?,
                V5 => parse.one_of(RUNTIMES_V5)?,
                _ => parse.one_of(WIRE_PROVIDERS)?,
            };
            if op == Op::KeyClear {
                providers.clear_api_key(&id).await.map_err(conflict)?;
                return ok(json!({}));
            }
            ok(json!({ "status": providers.api_key_status(&id).await.map_err(conflict)? }))
        }
        Op::KeySet => {
            let (id, key) = parse.api_key()?;
            let allowed = match capability {
                V5 => !lists.key_only.contains(&id.as_str()),
                V1 => WIRE_PROVIDERS.contains(&id.as_str()),
                _ => true,
            };
            if !allowed {
                return Err(unknown());
            }
            providers.set_api_key(&id, &key).await.map_err(conflict)?;
            ok(json!({}))
        }
        Op::Runtime(action) => {
            let id = match action {
                RuntimeAction::Download | RuntimeAction::Cancel => Some(match capability {
                    V1 => parse.managed_v1()?,
                    V2 => parse.managed_in(WIRE_PROVIDERS_V2)?,
                    V4 => parse.managed_in(RUNTIMES_V4)?,
                    V5 => parse.one_of(RUNTIMES_V5)?,
                    _ => parse.downloadable_v8()?,
                }),
                _ => None,
            };
            let snapshot = providers.runtimes(action, id.as_deref()).await.map_err(conflict)?;
            ok(wire_snapshot_for(capability, &snapshot, lists))
        }
        Op::CustomList => ok(wire_custom_list(capability, &providers.custom_list())),
        Op::CustomSave => {
            let input = if capability == CHOICE { harness_choice_body(&body) } else { released_save_body(&body) };
            let result = providers.custom_save(Value::Object(input)).await.map_err(conflict)?;
            ok(wire_result(capability, result))
        }
        Op::CustomUpdate => {
            let choice = capability == CHOICE;
            let input = if choice { harness_choice_body(&body) } else { released_save_body(&body) };
            let result = providers.custom_update(Value::Object(input), choice).await.map_err(conflict)?;
            ok(wire_result(capability, result))
        }
        Op::CustomDelete => {
            let result = providers.custom_remove(Value::Object(body.clone())).await.map_err(conflict)?;
            ok(wire_result(capability, result))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_routes_have_their_capability() {
        assert_eq!(route("/v1/admin/providers/code-login/start"), Some((V1, Op::CodeStart)));
        assert_eq!(route("/v1/admin/providers/code-login/submit"), None);
        assert_eq!(route("/v1/admin/providers/v8/api-key/state"), Some((V8, Op::KeyState)));
        assert_eq!(route("/v1/admin/providers/v2/runtimes/check-updates"), Some((V2, Op::Runtime(RuntimeAction::Check))));
        assert_eq!(route("/v1/admin/providers/v2/api-key/state"), None);
        assert_eq!(route("/v1/admin/providers/custom/list"), Some((V1, Op::CustomList)));
        assert_eq!(route("/v1/admin/providers/custom/update"), None);
        assert_eq!(route("/v1/admin/providers/custom-edit/update"), Some((EDIT, Op::CustomUpdate)));
        assert_eq!(route("/v1/admin/providers/custom-harness/update"), None);
        assert_eq!(route("/v1/admin/providers/custom-harness-choice/save"), Some((CHOICE, Op::CustomSave)));
        assert_eq!(route("/v1/admin/providers/custom-edit/custom/list"), None);
    }
}
