use std::sync::Arc;

use codebot_team::error::HttpError;
use serde_json::{Map, Value, json};

use super::agent_view::require_admin;
use super::browser::TeamBrowser;
use super::host_sign_in::{HostSignInPages, OpenPage};
use super::{RouteAnswer, RouteRequest, ServiceFailure};
use crate::ports::BoxFuture;
use crate::texts::text;

pub const PROVIDER_ACCOUNTS_CAPABILITY: &str = "provider-accounts-v1";
pub const PROVIDER_ACCOUNT_POOL_CAPABILITY: &str = "provider-account-pool-v1";
/// The pool routes also take and give the order of the accounts.
pub const PROVIDER_ACCOUNT_ORDER_CAPABILITY: &str = "provider-account-order-v1";
pub const PROVIDER_ACCOUNT_CODE_CAPABILITY: &str = "provider-account-code-v1";
pub const PROVIDER_MANY_ACCOUNTS_CAPABILITY: &str = "provider-many-accounts-v1";
pub const PROVIDER_ACCOUNT_MODELS_CAPABILITY: &str = "provider-account-models-v1";
pub const PROVIDER_ACCOUNT_KEYS_CAPABILITY: &str = "provider-account-keys-v1";
pub const LIVE_VOICE_ACCOUNT_CAPABILITY: &str = "live-voice-account-v1";
pub const PROVIDER_ACCOUNT_USE_CAPABILITY: &str = "provider-account-use-v1";
pub const PROVIDER_ACCOUNT_USAGE_DETAILS_CAPABILITY: &str = "provider-account-usage-details-v1";
pub const CAPABILITIES: [&str; 9] = [
    PROVIDER_ACCOUNT_USE_CAPABILITY,
    PROVIDER_ACCOUNTS_CAPABILITY,
    PROVIDER_ACCOUNT_POOL_CAPABILITY,
    PROVIDER_ACCOUNT_ORDER_CAPABILITY,
    PROVIDER_ACCOUNT_CODE_CAPABILITY,
    PROVIDER_MANY_ACCOUNTS_CAPABILITY,
    PROVIDER_ACCOUNT_MODELS_CAPABILITY,
    PROVIDER_ACCOUNT_KEYS_CAPABILITY,
    PROVIDER_ACCOUNT_USAGE_DETAILS_CAPABILITY,
];

pub(crate) const MESSAGE_LIMIT: usize = 2_000;
const LABEL_LIMIT: usize = 60;
const PROVIDER_LIMIT: usize = 64;
const FROZEN_ACCOUNTS_LIMIT: usize = 10;
const CODE_LIMIT: usize = 2_048;

const LIST: &str = "/v1/admin/providers/accounts/list";
const USAGE: &str = "/v1/admin/providers/accounts/usage";
const SIGN_IN_START: &str = "/v1/admin/providers/accounts/sign-in/start";
const SIGN_IN_STATUS: &str = "/v1/admin/providers/accounts/sign-in/status";
const SIGN_IN_CANCEL: &str = "/v1/admin/providers/accounts/sign-in/cancel";
const RENAME: &str = "/v1/admin/providers/accounts/rename";
const REMOVE: &str = "/v1/admin/providers/accounts/remove";
const AGENT: &str = "/v1/admin/providers/accounts/agent";
const POOL_LIST: &str = "/v1/admin/providers/accounts/pool";
const POOL_UPDATE: &str = "/v1/admin/providers/accounts/pool/update";
const CODE_START: &str = "/v1/admin/providers/accounts/code/start";
const CODE_SUBMIT: &str = "/v1/admin/providers/accounts/code/submit";
const CODE_STATUS: &str = "/v1/admin/providers/accounts/code/status";
const CODE_CANCEL: &str = "/v1/admin/providers/accounts/code/cancel";
const MODELS: &str = "/v1/admin/providers/accounts/models";
const KEY_CONNECT: &str = "/v1/admin/providers/accounts/key/connect";
const LIVE_VOICE: &str = "/v1/admin/providers/accounts/live-voice";
const LIVE_VOICE_UPDATE: &str = "/v1/admin/providers/accounts/live-voice/update";
const USE_LIST: &str = "/v1/admin/providers/accounts/use";
const USE_UPDATE: &str = "/v1/admin/providers/accounts/use/update";
const MODELS_LIMIT: usize = 1_000;
const KEY_LIMIT: usize = 512;

pub trait TeamProviderAccounts: Send + Sync {
    fn is_provider(&self, provider: &str) -> bool;
    fn ended_text(&self, provider: &str) -> String;
    fn status(&self) -> BoxFuture<'static, Result<Value, ServiceFailure>>;
    fn agents(&self) -> BoxFuture<'static, Result<Vec<Value>, ServiceFailure>>;
    fn usage(&self) -> BoxFuture<'static, Result<Value, ServiceFailure>>;
    fn usage_details(&self) -> BoxFuture<'static, Result<Value, ServiceFailure>>;
    fn sign_in(&self, provider: &str, account_id: Option<&str>, open: OpenPage) -> BoxFuture<'static, Result<(), String>>;
    fn cancel_sign_in(&self, provider: &str) -> BoxFuture<'static, Result<(), ServiceFailure>>;
    fn rename(&self, provider: &str, account_id: &str, label: Option<&str>) -> BoxFuture<'static, Result<(), ServiceFailure>>;
    fn remove(&self, provider: &str, account_id: &str) -> BoxFuture<'static, Result<(), ServiceFailure>>;
    fn set_agent_account(&self, agent_id: &str, account_id: Option<&str>) -> BoxFuture<'static, Result<(), ServiceFailure>>;
    fn set_pool(
        &self,
        provider: &str,
        enabled: bool,
        left_out: Vec<String>,
        order: Option<Vec<String>>,
    ) -> BoxFuture<'static, Result<(), ServiceFailure>>;
    fn start_code(&self, provider: &str, account_id: Option<&str>) -> BoxFuture<'static, Result<Value, ServiceFailure>>;
    fn submit_code(&self, provider: &str, account_id: &str, code: &str) -> BoxFuture<'static, Result<(), ServiceFailure>>;
    fn code_status(&self, provider: &str, account_id: &str) -> BoxFuture<'static, Result<Value, ServiceFailure>>;
    fn cancel_code(&self, provider: &str, account_id: &str) -> BoxFuture<'static, Result<(), ServiceFailure>>;
    fn connect_key(&self, provider: &str, account_id: Option<&str>, key: &str) -> BoxFuture<'static, Result<(), ServiceFailure>>;
    fn use_account(&self, provider: &str, account_id: &str, accept_cost: bool) -> BoxFuture<'static, Result<(), ServiceFailure>>;
    fn live_voice_ready(&self) -> bool;
    fn set_live_voice_account(&self, account_id: Option<&str>) -> BoxFuture<'static, Result<(), ServiceFailure>>;
}

fn is_account_id(value: &str) -> bool {
    value == "default"
        || (value.len() == 17
            && value.starts_with('a')
            && value[1..].bytes().all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte)))
}

fn invalid(field: &str) -> HttpError {
    HttpError::new(400, format!("{field} is invalid."))
}

pub(crate) fn limited(text: &str, limit: usize) -> String {
    text.chars().take(limit).collect()
}

fn text_field<'b>(body: &'b Map<String, Value>, key: &str) -> Option<&'b str> {
    body.get(key).and_then(Value::as_str)
}

pub(crate) fn optional_account(body: &Map<String, Value>) -> Result<Option<String>, HttpError> {
    match body.get("accountId") {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(account)) if is_account_id(account) => Ok(Some(account.clone())),
        _ => Err(HttpError::new(400, "Invalid provider account.".to_string())),
    }
}

fn required_account(body: &Map<String, Value>) -> Result<String, HttpError> {
    optional_account(body)?.ok_or_else(|| invalid("accountId"))
}

fn account_rows(status: &Value) -> Vec<(String, Vec<Value>)> {
    status
        .get("providers")
        .and_then(Value::as_array)
        .map(|rows| {
            rows.iter()
                .filter_map(|row| {
                    let provider = row.get("id").and_then(Value::as_str)?;
                    let accounts = row.get("accounts").and_then(Value::as_array)?;
                    Some((provider.to_string(), accounts.clone()))
                })
                .collect()
        })
        .unwrap_or_default()
}

fn require_fit(request: &RouteRequest<'_>, count: usize) -> Result<(), HttpError> {
    if count > FROZEN_ACCOUNTS_LIMIT && !request.has(PROVIDER_MANY_ACCOUNTS_CAPABILITY) {
        return Err(HttpError::new(
            409,
            crate::texts::text_with("error.team.providerAccountListNeedsUpdate", &[("limit", crate::texts::Param::from(FROZEN_ACCOUNTS_LIMIT as i64))]),
        ));
    }
    Ok(())
}

async fn status_of(accounts: &Arc<dyn TeamProviderAccounts>) -> Result<Value, HttpError> {
    accounts.status().await.map_err(ServiceFailure::into_http)
}

pub(crate) async fn require_room(
    request: &RouteRequest<'_>,
    accounts: &Arc<dyn TeamProviderAccounts>,
    provider: &str,
    account_id: Option<&str>,
) -> Result<(), HttpError> {
    if account_id.is_some() || request.has(PROVIDER_MANY_ACCOUNTS_CAPABILITY) {
        return Ok(());
    }
    let status = status_of(accounts).await?;
    let held = account_rows(&status).into_iter().find(|(row, _)| row == provider).map(|(_, rows)| rows.len()).unwrap_or(0);
    require_fit(request, held + 1)
}

async fn require_all_fit(request: &RouteRequest<'_>, accounts: &Arc<dyn TeamProviderAccounts>) -> Result<(), HttpError> {
    if request.has(PROVIDER_MANY_ACCOUNTS_CAPABILITY) {
        return Ok(());
    }
    let status = status_of(accounts).await?;
    let most = account_rows(&status).iter().map(|(_, rows)| rows.len()).max().unwrap_or(0);
    require_fit(request, most)
}

fn provider_of(body: &Map<String, Value>, accounts: &Arc<dyn TeamProviderAccounts>) -> Result<String, HttpError> {
    match text_field(body, "provider") {
        Some(provider) if provider.chars().count() <= PROVIDER_LIMIT && accounts.is_provider(provider) => Ok(provider.to_string()),
        _ => Err(HttpError::new(400, "Invalid provider.".to_string())),
    }
}

fn wire_account(account: &Value) -> Value {
    let message = account.get("message").and_then(Value::as_str).map(|message| limited(message, MESSAGE_LIMIT));
    json!({
        "id": account.get("id").cloned().unwrap_or(Value::Null),
        "label": account.get("label").cloned().unwrap_or(Value::Null),
        "email": account.get("email").cloned().unwrap_or(Value::Null),
        "state": account.get("state").cloned().unwrap_or(Value::Null),
        "message": message,
    })
}

fn account_models(status: &Value) -> Vec<Value> {
    let rows = status.get("providers").and_then(Value::as_array).cloned().unwrap_or_default();
    rows.iter()
        .filter_map(|row| {
            let provider = row.get("id")?;
            let accounts: Vec<Value> = row
                .get("accounts")
                .and_then(Value::as_array)?
                .iter()
                .filter_map(|account| {
                    let models = account.get("models").and_then(Value::as_array).filter(|models| !models.is_empty())?;
                    let models: Vec<Value> = models
                        .iter()
                        .take(MODELS_LIMIT)
                        .map(|model| {
                            let mut model = model.as_object().cloned().unwrap_or_default();
                            model.remove("provider");
                            model.remove("listing");
                            Value::Object(model)
                        })
                        .collect();
                    Some(json!({ "accountId": account.get("id").cloned().unwrap_or(Value::Null), "models": models }))
                })
                .collect();
            (!accounts.is_empty()).then(|| json!({ "provider": provider, "accounts": accounts }))
        })
        .collect()
}

fn live_voice_account(status: &Value) -> Value {
    status
        .get("providers")
        .and_then(Value::as_array)
        .and_then(|rows| rows.iter().find(|row| row.get("id").and_then(Value::as_str) == Some("codex")))
        .and_then(|row| row.get("liveVoiceAccount"))
        .filter(|account| account.is_string())
        .cloned()
        .unwrap_or(Value::Null)
}

pub async fn route_provider_accounts(
    request: &RouteRequest<'_>,
    accounts: Option<&Arc<dyn TeamProviderAccounts>>,
    browser: Option<&Arc<dyn TeamBrowser>>,
    pages: &Arc<HostSignInPages>,
) -> Result<Option<RouteAnswer>, HttpError> {
    let path = request.path;
    let (capability, known) = match path {
        LIST | USAGE | SIGN_IN_START | SIGN_IN_STATUS | SIGN_IN_CANCEL | RENAME | REMOVE | AGENT => (PROVIDER_ACCOUNTS_CAPABILITY, true),
        POOL_LIST | POOL_UPDATE => (PROVIDER_ACCOUNT_POOL_CAPABILITY, true),
        CODE_START | CODE_SUBMIT | CODE_STATUS | CODE_CANCEL => (PROVIDER_ACCOUNT_CODE_CAPABILITY, true),
        USE_LIST | USE_UPDATE => (PROVIDER_ACCOUNT_USE_CAPABILITY, true),
        MODELS => (PROVIDER_ACCOUNT_MODELS_CAPABILITY, true),
        KEY_CONNECT => (PROVIDER_ACCOUNT_KEYS_CAPABILITY, true),
        LIVE_VOICE | LIVE_VOICE_UPDATE => (LIVE_VOICE_ACCOUNT_CAPABILITY, true),
        _ => ("", false),
    };
    if request.method != "POST" || !known {
        return Ok(None);
    }
    let Some(accounts) = accounts.filter(|_| request.has(capability)) else {
        return Err(HttpError::new(400, text("error.team.providersUnsupported")));
    };
    require_admin(request)?;
    let body = request.body()?;
    let ok = || Ok(Some(RouteAnswer::Json(200, json!({}))));
    match path {
        LIST => {
            let status = status_of(accounts).await?;
            let rows = account_rows(&status);
            require_fit(request, rows.iter().map(|(_, rows)| rows.len()).max().unwrap_or(0))?;
            let providers: Vec<Value> = rows
                .iter()
                .map(|(provider, rows)| json!({ "provider": provider, "accounts": rows.iter().map(wire_account).collect::<Vec<_>>() }))
                .collect();
            let agents: Vec<Value> = accounts
                .agents()
                .await
                .map_err(ServiceFailure::into_http)?
                .iter()
                .filter_map(|agent| {
                    let agent_id = agent.get("id").and_then(Value::as_str)?;
                    let account = agent.get("providerAccountId").and_then(Value::as_str).filter(|account| *account != "default")?;
                    Some(json!({ "agentId": agent_id, "accountId": account }))
                })
                .collect();
            Ok(Some(RouteAnswer::Json(200, json!({ "providers": providers, "agents": agents }))))
        }
        USAGE => {
            let detailed = request.has(PROVIDER_ACCOUNT_USAGE_DETAILS_CAPABILITY);
            let usage = if detailed { accounts.usage_details().await } else { accounts.usage().await };
            let usage = usage.map_err(ServiceFailure::into_http)?;
            Ok(Some(RouteAnswer::Json(200, usage)))
        }
        SIGN_IN_START => {
            let provider = provider_of(&body, accounts)?;
            let account_id = optional_account(&body)?;
            require_room(request, accounts, &provider, account_id.as_deref()).await?;
            let key = format!("provider-account:{provider}");
            let port = Arc::clone(accounts);
            pages.start(key, browser.cloned(), move |open| {
                Box::pin(async move {
                    let Some(open) = open else { return json!({ "error": port.ended_text(&provider) }) };
                    match port.sign_in(&provider, account_id.as_deref(), open).await {
                        Ok(()) => json!({ "error": null }),
                        Err(error) => json!({ "error": limited(&error, MESSAGE_LIMIT) }),
                    }
                })
            });
            ok()
        }
        SIGN_IN_STATUS => {
            let provider = provider_of(&body, accounts)?;
            let key = format!("provider-account:{provider}");
            let ended = json!({ "error": limited(&accounts.ended_text(&provider), MESSAGE_LIMIT) });
            let status = pages.status(&key, browser).await.unwrap_or_else(|| json!({ "tabId": null, "result": ended }));
            Ok(Some(RouteAnswer::Json(200, status)))
        }
        SIGN_IN_CANCEL => {
            let provider = provider_of(&body, accounts)?;
            let key = format!("provider-account:{provider}");
            let ended = json!({ "error": limited(&accounts.ended_text(&provider), MESSAGE_LIMIT) });
            pages.interrupt(&key, ended, browser);
            accounts.cancel_sign_in(&provider).await.map_err(ServiceFailure::into_http)?;
            ok()
        }
        RENAME => {
            let provider = provider_of(&body, accounts)?;
            let account_id = required_account(&body)?;
            let label = match body.get("label") {
                None | Some(Value::Null) => None,
                Some(Value::String(label)) if label.chars().count() <= LABEL_LIMIT => Some(label.clone()),
                _ => return Err(invalid("label")),
            };
            accounts.rename(&provider, &account_id, label.as_deref()).await.map_err(ServiceFailure::into_http)?;
            ok()
        }
        REMOVE => {
            let provider = provider_of(&body, accounts)?;
            let account_id = required_account(&body)?;
            accounts.remove(&provider, &account_id).await.map_err(ServiceFailure::into_http)?;
            ok()
        }
        AGENT => {
            let Some(agent_id) = text_field(&body, "agentId").filter(|agent| !agent.is_empty()) else { return Err(invalid("agentId")) };
            let account_id = optional_account(&body)?;
            accounts.set_agent_account(agent_id, account_id.as_deref()).await.map_err(ServiceFailure::into_http)?;
            ok()
        }
        POOL_LIST => {
            require_all_fit(request, accounts).await?;
            let status = status_of(accounts).await?;
            let pools: Vec<Value> = status
                .get("providers")
                .and_then(Value::as_array)
                .map(|rows| {
                    rows.iter()
                        .filter(|row| row.get("accounts").is_some())
                        .filter_map(|row| {
                            let pool = row.get("accountPool")?;
                            let mut wire = json!({
                                "provider": row.get("id").cloned().unwrap_or(Value::Null),
                                "leftOut": pool.get("leftOut").cloned().unwrap_or(json!([])),
                                "inUse": pool.get("inUse").cloned().unwrap_or(Value::Null),
                            });
                            for key in ["order", "ask", "payPerUse"] {
                                if let Some(value) = pool.get(key) {
                                    wire[key] = value.clone();
                                }
                            }
                            Some(wire)
                        })
                        .collect()
                })
                .unwrap_or_default();
            Ok(Some(RouteAnswer::Json(200, json!({ "pools": pools }))))
        }
        POOL_UPDATE => {
            require_all_fit(request, accounts).await?;
            let provider = provider_of(&body, accounts)?;
            let left_out: Vec<String> = body
                .get("leftOut")
                .and_then(Value::as_array)
                .map(|ids| ids.iter().filter_map(Value::as_str).map(str::to_string).collect())
                .unwrap_or_default();
            let enabled = body.get("enabled") == Some(&Value::Bool(true));
            let order: Option<Vec<String>> = body
                .get("order")
                .and_then(Value::as_array)
                .map(|ids| ids.iter().filter_map(Value::as_str).map(str::to_string).collect());
            accounts.set_pool(&provider, enabled, left_out, order).await.map_err(ServiceFailure::into_http)?;
            ok()
        }
        USE_LIST => {
            let status = status_of(accounts).await?;
            let uses: Vec<Value> = status
                .get("providers")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(|row| {
                    let mut wire = row.get("accountUse")?.clone();
                    wire["provider"] = row.get("id")?.clone();
                    Some(wire)
                })
                .collect();
            Ok(Some(RouteAnswer::Json(200, json!({ "uses": uses }))))
        }
        USE_UPDATE => {
            let provider = provider_of(&body, accounts)?;
            let account_id = required_account(&body)?;
            let accept_cost = body.get("acceptCost") == Some(&Value::Bool(true));
            accounts.use_account(&provider, &account_id, accept_cost).await.map_err(ServiceFailure::into_http)?;
            ok()
        }
        CODE_START => {
            let provider = provider_of(&body, accounts)?;
            let account_id = optional_account(&body)?;
            require_room(request, accounts, &provider, account_id.as_deref()).await?;
            let started = accounts.start_code(&provider, account_id.as_deref()).await.map_err(ServiceFailure::into_http)?;
            Ok(Some(RouteAnswer::Json(200, started)))
        }
        CODE_SUBMIT => {
            let provider = provider_of(&body, accounts)?;
            let account_id = required_account(&body)?;
            let code = text_field(&body, "code").filter(|code| code.chars().count() <= CODE_LIMIT).unwrap_or_default();
            accounts.submit_code(&provider, &account_id, code).await.map_err(ServiceFailure::into_http)?;
            ok()
        }
        MODELS => {
            require_all_fit(request, accounts).await?;
            let status = status_of(accounts).await?;
            Ok(Some(RouteAnswer::Json(200, json!({ "providers": account_models(&status) }))))
        }
        KEY_CONNECT => {
            let key = text_field(&body, "key").map(str::trim).unwrap_or_default();
            if key.is_empty() || key.chars().count() > KEY_LIMIT {
                return Err(invalid("key"));
            }
            let provider = provider_of(&body, accounts)?;
            let account_id = optional_account(&body)?;
            require_room(request, accounts, &provider, account_id.as_deref()).await?;
            accounts.connect_key(&provider, account_id.as_deref(), key).await.map_err(ServiceFailure::into_http)?;
            ok()
        }
        LIVE_VOICE => {
            let status = status_of(accounts).await?;
            Ok(Some(RouteAnswer::Json(200, json!({ "accountId": live_voice_account(&status) }))))
        }
        LIVE_VOICE_UPDATE => {
            let account_id = match body.get("accountId") {
                Some(Value::Null) => None,
                Some(Value::String(account)) if is_account_id(account) => Some(account.clone()),
                _ => return Err(HttpError::new(400, text("error.team.requestFailed"))),
            };
            accounts.set_live_voice_account(account_id.as_deref()).await.map_err(ServiceFailure::into_http)?;
            ok()
        }
        CODE_STATUS => {
            let provider = provider_of(&body, accounts)?;
            let account_id = required_account(&body)?;
            let status = accounts.code_status(&provider, &account_id).await.map_err(ServiceFailure::into_http)?;
            let result = status.get("result").filter(|result| !result.is_null()).map(|result| {
                let error = result.get("error").and_then(Value::as_str).map(|error| limited(error, MESSAGE_LIMIT));
                json!({ "error": error })
            });
            Ok(Some(RouteAnswer::Json(200, json!({ "result": result }))))
        }
        _ => {
            let provider = provider_of(&body, accounts)?;
            let account_id = required_account(&body)?;
            accounts.cancel_code(&provider, &account_id).await.map_err(ServiceFailure::into_http)?;
            ok()
        }
    }
}
