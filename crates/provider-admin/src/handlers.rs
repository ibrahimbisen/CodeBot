//! The channel handlers of `providerAdmin` (`src/main/ipc/provider-admin-handlers.ts`), `providerRuntimes`
//! (`provider-handlers.ts`) and `customProviders` (`custom-provider-handlers.ts`): the input checks and texts of
//! Electron, then the local branch here and the branch of another server in [`crate::remote`].
use crate::admin::ProviderAdmin;
use crate::custom::{is_agent_model, parse_delete, parse_save, parse_update};
use crate::failure::{Failure, Result};
use crate::providers::{is_agent_provider, is_downloadable_provider, is_managed_runtime_provider};
use crate::versions::js_trim;
use codebot_app_services::agents::CredentialChange;
use serde_json::{Map, Value, json};
use std::sync::Arc;

/// `LOCAL_SERVER_ID`.
pub const LOCAL_SERVER_ID: &str = "local";
/// `INPUT_LIMITS.identifier`.
pub const IDENTIFIER_LIMIT: usize = 128;
/// `INPUT_LIMITS.signInRelayAddress`.
pub const SIGN_IN_RELAY_ADDRESS_LIMIT: usize = 8_192;
/// `MAX_API_KEY_LENGTH` of provider-handlers.ts.
pub const MAX_API_KEY_LENGTH: usize = 512;
/// `MAX_CODE_LENGTH` of cli-code-login.ts.
pub const MAX_CODE_LENGTH: usize = 2048;
/// `MAX_PROVIDER_ACCOUNTS`.
pub const MAX_PROVIDER_ACCOUNTS: usize = 20;
/// `PROVIDER_ACCOUNT_LABEL_MAX_LENGTH`.
pub const PROVIDER_ACCOUNT_LABEL_MAX_LENGTH: usize = 60;

/// The `providerAdmin` channels (`IPC_ENDPOINTS.providerAdmin`), all scoped.
pub const PROVIDER_ADMIN_CHANNELS: [&str; 46] = [
    "provider-admin:start-code-login",
    "provider-admin:submit-code-login",
    "provider-admin:cancel-code-login",
    "provider-admin:start-host-sign-in",
    "provider-admin:host-sign-in-status",
    "provider-admin:cancel-host-sign-in",
    "provider-admin:accounts",
    "provider-admin:account-usage",
    "provider-admin:start-account-sign-in",
    "provider-admin:account-sign-in-status",
    "provider-admin:cancel-account-sign-in",
    "provider-admin:connect-account-key",
    "provider-admin:start-account-code-login",
    "provider-admin:submit-account-code-login",
    "provider-admin:account-code-login-status",
    "provider-admin:cancel-account-code-login",
    "provider-admin:host-default-provider",
    "provider-admin:set-host-default-provider",
    "provider-admin:rename-account",
    "provider-admin:remove-account",
    "provider-admin:set-account-pool",
    "provider-admin:use-account",
    "provider-admin:set-live-voice-account",
    "provider-admin:usage-resets",
    "provider-admin:reset-usage",
    "provider-admin:sign-out",
    "provider-admin:start-relay-sign-in",
    "provider-admin:start-own-account-relay-sign-in",
    "provider-admin:start-account-relay-sign-in",
    "provider-admin:relay-sign-in-status",
    "provider-admin:open-relay-sign-in",
    "provider-admin:paste-relay-sign-in",
    "provider-admin:cancel-relay-sign-in",
    "provider-admin:get-api-key-state",
    "provider-admin:set-api-key",
    "provider-admin:clear-api-key",
    "provider-admin:get-runtimes",
    "provider-admin:download-runtime",
    "provider-admin:cancel-runtime",
    "provider-admin:check-runtime-updates",
    "provider-admin:list-custom-providers",
    "provider-admin:save-custom-provider",
    "provider-admin:update-custom-provider",
    "provider-admin:delete-custom-provider",
    "provider-admin:provider-use",
    "provider-admin:set-provider-use",
];

/// The `providerRuntimes` requests.
pub const PROVIDER_RUNTIME_CHANNELS: [&str; 6] = [
    "provider-runtimes:get-status",
    "provider-runtimes:download",
    "provider-runtimes:cancel",
    "provider-runtimes:measure-download",
    "provider-runtimes:remove-download",
    "provider-runtimes:check-for-updates",
];

/// `IPC_ENDPOINTS.providerRuntimes.event`: the runtime snapshot after each change.
pub const PROVIDER_RUNTIME_EVENT: &str = "provider-runtimes:event";

/// The `customProviders` requests.
pub const CUSTOM_PROVIDER_CHANNELS: [&str; 4] =
    ["custom-providers:list", "custom-providers:save", "custom-providers:delete", "custom-providers:update"];

fn js_len(text: &str) -> usize {
    text.encode_utf16().count()
}

fn record(value: &Value) -> Option<&Map<String, Value>> {
    value.as_object()
}

/// `requireString(value, field, maxLength)` of validation.ts.
pub fn require_string(value: Option<&Value>, field: &str, max_length: usize) -> Result<String> {
    let Some(text) = value.and_then(Value::as_str).filter(|text| !js_trim(text).is_empty()) else {
        return Err(Failure::message(format!("{field} is required.")));
    };
    if js_len(text) > max_length {
        return Err(Failure::message(format!("{field} is too long.")));
    }
    Ok(text.to_owned())
}

/// `parseAgentRequest`: the server and the payload (`undefined` is null).
pub fn envelope(params: &Value) -> Result<(String, Value)> {
    let Some(object) = record(params) else { return Err(Failure::message("Invalid agent request.")) };
    let server = require_string(object.get("serverId"), "serverId", IDENTIFIER_LIMIT)?;
    Ok((server, object.get("payload").cloned().unwrap_or(Value::Null)))
}

/// `parseProviderId`.
pub fn parse_provider_id(value: &Value) -> Result<String> {
    value
        .as_str()
        .filter(|provider| is_agent_provider(provider))
        .map(str::to_owned)
        .ok_or_else(|| Failure::message("Unknown provider."))
}

/// `parseDownloadableProviderId`.
pub fn parse_downloadable_provider_id(value: &Value) -> Result<String> {
    let provider = parse_provider_id(value)?;
    if !is_downloadable_provider(&provider) {
        return Err(Failure::message("CodeBot does not manage this provider's CLI."));
    }
    Ok(provider)
}

/// `parseManagedProviderId`.
pub fn parse_managed_provider_id(value: &Value) -> Result<String> {
    let provider = parse_provider_id(value)?;
    if !is_managed_runtime_provider(&provider) {
        return Err(Failure::message("CodeBot does not manage this provider's CLI."));
    }
    Ok(provider)
}

/// `isProviderAccountId`: `^(?:default|a[0-9a-f]{16})$`.
pub fn is_provider_account_id(value: &Value) -> bool {
    value.as_str().is_some_and(|id| {
        id == "default"
            || (id.len() == 17
                && id.starts_with('a')
                && id[1..].bytes().all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte)))
    })
}

/// `normalizePastedCode(code)`.
pub fn normalize_pasted_code(code: &str) -> Result<String> {
    let value = js_trim(code);
    if value.is_empty() || js_len(value) > MAX_CODE_LENGTH || value.chars().any(|c| (c as u32) < 0x20 || c as u32 == 0x7f) {
        return Err(Failure::text("error.provider.codeLoginBadCode"));
    }
    Ok(value.to_owned())
}

/// `parseSubmitCodeLoginInput`: `(provider, code)`.
pub fn parse_submit_code_login(value: &Value) -> Result<(String, String)> {
    let Some(code) = record(value).and_then(|input| input.get("code")).and_then(Value::as_str) else {
        return Err(Failure::text("error.provider.codeLoginBadCode"));
    };
    let provider = parse_provider_id(value.get("provider").unwrap_or(&Value::Null))?;
    Ok((provider, normalize_pasted_code(code)?))
}

/// `parseConnectProviderAccountInput`: `{ provider, accountId: string | null }`.
pub fn parse_connect_account(value: &Value) -> Result<(String, Option<String>)> {
    let Some(input) = record(value) else { return Err(Failure::message("Invalid provider account.")) };
    let provider = parse_provider_id(input.get("provider").unwrap_or(&Value::Null))?;
    let account = match input.get("accountId") {
        Some(Value::Null) => None,
        other => Some(require_string(other, "accountId", IDENTIFIER_LIMIT)?),
    };
    Ok((provider, account))
}

/// `parseRemoveProviderAccountInput`: `{ provider, accountId }`.
pub fn parse_account(value: &Value) -> Result<(String, String)> {
    let Some(input) = record(value) else { return Err(Failure::message("Invalid provider account.")) };
    let provider = parse_provider_id(input.get("provider").unwrap_or(&Value::Null))?;
    Ok((provider, require_string(input.get("accountId"), "accountId", IDENTIFIER_LIMIT)?))
}

/// `parseSubmitAccountCodeLoginInput`: `(provider, accountId, code)`.
pub fn parse_submit_account_code_login(value: &Value) -> Result<(String, String, String)> {
    let (provider, code) = parse_submit_code_login(value)?;
    let account = value.get("accountId").cloned().unwrap_or(Value::Null);
    let (provider, account) = parse_account(&json!({ "provider": provider, "accountId": account }))?;
    Ok((provider, account, code))
}

/// `parseProviderApiKeyInput`: `(provider, key)` with the key trimmed.
pub fn parse_api_key(value: &Value) -> Result<(String, String)> {
    let Some(input) = record(value) else { return Err(Failure::text("error.provider.keyRequired")) };
    let provider = parse_provider_id(input.get("provider").unwrap_or(&Value::Null))?;
    let Some(key) = input.get("key").and_then(Value::as_str).filter(|key| !js_trim(key).is_empty()) else {
        return Err(Failure::text("error.provider.keyRequired"));
    };
    if js_len(key) > MAX_API_KEY_LENGTH {
        return Err(Failure::text("error.provider.keyTooLong"));
    }
    Ok((provider, js_trim(key).to_owned()))
}

/// `parseConnectProviderAccountKeyInput`.
pub fn parse_connect_account_key(value: &Value) -> Result<Value> {
    let (provider, account) = parse_connect_account(value)?;
    let (_, key) = parse_api_key(value)?;
    Ok(json!({ "provider": provider, "accountId": account, "key": key }))
}

/// `parseRenameProviderAccountInput`.
pub fn parse_rename_account(value: &Value) -> Result<Value> {
    let invalid = || Failure::message("Invalid provider account.");
    let Some(input) = record(value) else { return Err(invalid()) };
    let label = match input.get("label") {
        Some(Value::Null) => None,
        Some(Value::String(label)) => Some(label.as_str()),
        _ => return Err(invalid()),
    };
    let label = label.map(js_trim).filter(|label| !label.is_empty());
    if label.is_some_and(|label| js_len(label) > PROVIDER_ACCOUNT_LABEL_MAX_LENGTH) {
        return Err(invalid());
    }
    let (provider, account) = parse_account(value)?;
    Ok(json!({ "provider": provider, "accountId": account, "label": label }))
}

/// `parseSetProviderAccountPoolInput`.
pub fn parse_account_pool(value: &Value) -> Result<Value> {
    let valid = record(value).is_some_and(|input| {
        input.get("enabled").is_some_and(Value::is_boolean)
            && input.get("leftOut").and_then(Value::as_array).is_some_and(|left| {
                left.len() <= MAX_PROVIDER_ACCOUNTS && left.iter().all(is_provider_account_id)
            })
    });
    let order = value.get("order");
    let order_valid = order.is_none_or(|order| {
        order.as_array().is_some_and(|order| order.len() <= MAX_PROVIDER_ACCOUNTS && order.iter().all(is_provider_account_id))
    });
    if !valid || !order_valid {
        return Err(Failure::message("Invalid provider account pool."));
    }
    let provider = parse_provider_id(value.get("provider").unwrap_or(&Value::Null))?;
    let mut parsed = json!({ "provider": provider, "enabled": value["enabled"], "leftOut": value["leftOut"] });
    if let Some(order) = order {
        parsed["order"] = order.clone();
    }
    Ok(parsed)
}

pub fn parse_use_account(value: &Value) -> Result<Value> {
    let account = value.get("accountId").filter(|id| is_provider_account_id(id));
    let accept_cost = value.get("acceptCost");
    let (Some(account), true) = (account, accept_cost.is_none_or(Value::is_boolean)) else {
        return Err(Failure::message("Invalid provider account."));
    };
    let provider = parse_provider_id(value.get("provider").unwrap_or(&Value::Null))?;
    Ok(json!({ "provider": provider, "accountId": account, "acceptCost": accept_cost == Some(&Value::Bool(true)) }))
}

/// `parseSetLiveVoiceAccountInput` (`decodeLiveVoiceAccount`).
pub fn parse_live_voice_account(value: &Value) -> Result<Value> {
    let account = record(value).and_then(|input| input.get("accountId"));
    match account {
        Some(Value::Null) => Ok(json!({ "accountId": null })),
        Some(id) if is_provider_account_id(id) => Ok(json!({ "accountId": id })),
        _ => Err(Failure::message("Invalid live voice account.")),
    }
}

/// `parseResetProviderUsageInput`.
pub fn parse_reset_usage(value: &Value) -> Result<Value> {
    let Some(account) = record(value).and_then(|input| input.get("accountId")).filter(|id| is_provider_account_id(id)) else {
        return Err(Failure::message("Invalid provider account."));
    };
    let provider = parse_provider_id(value.get("provider").unwrap_or(&Value::Null))?;
    Ok(json!({ "provider": provider, "accountId": account }))
}

/// `parseSetup` (app-inputs.ts): `{ preferredProvider, preferredModel }`.
pub fn parse_setup(value: &Value) -> Result<Value> {
    let Some(input) = record(value) else { return Err(Failure::message("Setup input is required.")) };
    let provider = input
        .get("preferredProvider")
        .and_then(Value::as_str)
        .filter(|provider| is_agent_provider(provider))
        .ok_or_else(|| Failure::message("Unknown provider."))?;
    let model = input.get("preferredModel").unwrap_or(&Value::Null);
    if !model.is_null() && !model.as_str().is_some_and(is_agent_model) {
        return Err(Failure::message("Unknown model."));
    }
    Ok(json!({ "preferredProvider": provider, "preferredModel": model }))
}

/// `parseProviderUseInput`.
pub fn parse_provider_use(value: &Value) -> Result<Value> {
    let Some(on) = record(value).and_then(|input| input.get("on")).and_then(Value::as_bool) else {
        return Err(Failure::message("Invalid provider switch."));
    };
    let provider = parse_provider_id(value.get("provider").unwrap_or(&Value::Null))?;
    if provider == "acp" {
        return Err(Failure::message("Custom agents do not have a built-in provider switch."));
    }
    Ok(json!({ "provider": provider, "on": on }))
}

/// `parsePasteRelaySignInInput`: `(provider, address)`.
pub fn parse_paste_relay_sign_in(value: &Value) -> Result<(String, String)> {
    let Some(input) = record(value) else { return Err(Failure::text("error.mcp.relayAddressInvalid")) };
    let provider = parse_provider_id(input.get("provider").unwrap_or(&Value::Null))?;
    Ok((provider, require_string(input.get("address"), "Address", SIGN_IN_RELAY_ADDRESS_LIMIT)?))
}

/// A parsed `providerAdmin` payload: what each channel decodes before it chooses the server.
#[derive(Debug, Clone)]
pub enum Input {
    None,
    Provider(String),
    CodeLogin(String, String),
    Connect(String, Option<String>),
    Account(String, String),
    AccountCode(String, String, String),
    Paste(String, String),
    ApiKey(String, String),
    Custom(Value),
    /// A payload that only another server uses, as Electron sends it on.
    Body(Value),
}

/// The decoder of each `providerAdmin` channel (`scopedHandler(decode, ...)`; `scopedQueryHandler` reads no payload).
pub fn decode_payload(channel: &str, payload: &Value) -> Result<Input> {
    let provider = || parse_provider_id(payload).map(Input::Provider);
    Ok(match channel {
        "provider-admin:accounts"
        | "provider-admin:account-usage"
        | "provider-admin:host-default-provider"
        | "provider-admin:provider-use"
        | "provider-admin:get-runtimes"
        | "provider-admin:check-runtime-updates"
        | "provider-admin:list-custom-providers" => Input::None,
        "provider-admin:start-code-login"
        | "provider-admin:cancel-code-login"
        | "provider-admin:start-host-sign-in"
        | "provider-admin:host-sign-in-status"
        | "provider-admin:cancel-host-sign-in"
        | "provider-admin:account-sign-in-status"
        | "provider-admin:cancel-account-sign-in"
        | "provider-admin:usage-resets"
        | "provider-admin:sign-out"
        | "provider-admin:start-relay-sign-in"
        | "provider-admin:start-own-account-relay-sign-in"
        | "provider-admin:relay-sign-in-status"
        | "provider-admin:open-relay-sign-in"
        | "provider-admin:cancel-relay-sign-in"
        | "provider-admin:get-api-key-state"
        | "provider-admin:clear-api-key" => provider()?,
        "provider-admin:submit-code-login" => {
            let (provider, code) = parse_submit_code_login(payload)?;
            Input::CodeLogin(provider, code)
        }
        "provider-admin:start-account-sign-in"
        | "provider-admin:start-account-code-login"
        | "provider-admin:start-account-relay-sign-in" => {
            let (provider, account) = parse_connect_account(payload)?;
            Input::Connect(provider, account)
        }
        "provider-admin:account-code-login-status"
        | "provider-admin:cancel-account-code-login"
        | "provider-admin:remove-account" => {
            let (provider, account) = parse_account(payload)?;
            Input::Account(provider, account)
        }
        "provider-admin:submit-account-code-login" => {
            let (provider, account, code) = parse_submit_account_code_login(payload)?;
            Input::AccountCode(provider, account, code)
        }
        "provider-admin:connect-account-key" => Input::Body(parse_connect_account_key(payload)?),
        "provider-admin:rename-account" => Input::Body(parse_rename_account(payload)?),
        "provider-admin:set-account-pool" => Input::Body(parse_account_pool(payload)?),
        "provider-admin:use-account" => Input::Body(parse_use_account(payload)?),
        "provider-admin:set-live-voice-account" => Input::Body(parse_live_voice_account(payload)?),
        "provider-admin:reset-usage" => Input::Body(parse_reset_usage(payload)?),
        "provider-admin:set-host-default-provider" => Input::Body(parse_setup(payload)?),
        "provider-admin:set-provider-use" => Input::Body(parse_provider_use(payload)?),
        "provider-admin:paste-relay-sign-in" => {
            let (provider, address) = parse_paste_relay_sign_in(payload)?;
            Input::Paste(provider, address)
        }
        "provider-admin:set-api-key" => {
            let (provider, key) = parse_api_key(payload)?;
            Input::ApiKey(provider, key)
        }
        "provider-admin:download-runtime" | "provider-admin:cancel-runtime" => {
            Input::Provider(parse_downloadable_provider_id(payload)?)
        }
        "provider-admin:save-custom-provider" => Input::Custom(parse_save(payload)?.to_json()),
        "provider-admin:update-custom-provider" => Input::Custom(parse_update(payload)?.to_json()),
        "provider-admin:delete-custom-provider" => Input::Custom(json!({ "id": parse_delete(payload)? })),
        _ => return Err(Failure::message(format!("No handler registered for '{channel}'"))),
    })
}

/// The text of the local branch of a channel that only another server answers.
fn local_refusal(channel: &str) -> Option<&'static str> {
    match channel {
        "provider-admin:host-default-provider" | "provider-admin:set-host-default-provider" => {
            Some("error.team.providerDefaultUnsupported")
        }
        "provider-admin:provider-use" | "provider-admin:set-provider-use" => Some("error.team.providerUseUnsupported"),
        "provider-admin:start-host-sign-in"
        | "provider-admin:host-sign-in-status"
        | "provider-admin:cancel-host-sign-in"
        | "provider-admin:accounts"
        | "provider-admin:account-usage"
        | "provider-admin:start-account-sign-in"
        | "provider-admin:account-sign-in-status"
        | "provider-admin:cancel-account-sign-in"
        | "provider-admin:connect-account-key"
        | "provider-admin:rename-account"
        | "provider-admin:remove-account"
        | "provider-admin:set-account-pool"
        | "provider-admin:use-account"
        | "provider-admin:set-live-voice-account"
        | "provider-admin:usage-resets"
        | "provider-admin:reset-usage"
        | "provider-admin:sign-out"
        | "provider-admin:start-relay-sign-in"
        | "provider-admin:start-own-account-relay-sign-in"
        | "provider-admin:start-account-relay-sign-in"
        | "provider-admin:relay-sign-in-status"
        | "provider-admin:open-relay-sign-in"
        | "provider-admin:cancel-relay-sign-in" => Some("error.team.providersUnsupported"),
        _ => None,
    }
}

/// A `providerAdmin` call: the envelope, the payload, then the branch of the server.
pub async fn provider_admin(admin: &Arc<ProviderAdmin>, channel: &str, params: &Value) -> Result<Value> {
    let (server, payload) = envelope(params)?;
    let input = decode_payload(channel, &payload)?;
    if server != LOCAL_SERVER_ID {
        return crate::remote::provider_admin(admin, channel, input, &server).await;
    }
    if let Some(text) = local_refusal(channel) {
        return Err(Failure::text(text));
    }
    admin.ready().await;
    local(admin, channel, input).await
}

fn credential_change(work: impl FnOnce() -> Result<()> + Send + 'static) -> CredentialChange {
    Box::pin(async move { crate::archive::blocking(work).await.map_err(Into::into) })
}

/// `signInCodexWithApiKey(service, key)`: the key is a secret of the logs first.
async fn sign_in_codex_with_api_key(admin: &ProviderAdmin, key: &str) -> Result<Value> {
    crate::secrets::register(key);
    Ok(admin.services().agents().sign_in_codex_with_api_key(key).await?)
}

async fn local(admin: &Arc<ProviderAdmin>, channel: &str, input: Input) -> Result<Value> {
    let agents = admin.services().agents();
    match (channel, input) {
        ("provider-admin:start-code-login", Input::Provider(provider)) => {
            Ok(agents.start_provider_code_login(&provider, true).await?)
        }
        ("provider-admin:submit-code-login", Input::CodeLogin(provider, code)) => {
            // `submit(code)` of `cli-code-login.ts:101`: the pasted code is registered before it goes to the CLI.
            crate::secrets::register(&code);
            Ok(agents.submit_provider_code_login(&provider, &code).await?)
        }
        ("provider-admin:cancel-code-login", Input::Provider(provider)) => {
            Ok(agents.cancel_provider_code_login(&provider).await?)
        }
        ("provider-admin:start-account-code-login", Input::Connect(provider, account)) => {
            Ok(agents.start_provider_account_code_login(&provider, account.as_deref()).await?)
        }
        ("provider-admin:submit-account-code-login", Input::AccountCode(provider, account, code)) => {
            agents.submit_provider_account_code_login(&provider, &account, &code).await?;
            Ok(Value::Null)
        }
        ("provider-admin:account-code-login-status", Input::Account(provider, account)) => {
            Ok(agents.provider_account_code_login_status(&provider, &account).await?)
        }
        ("provider-admin:cancel-account-code-login", Input::Account(provider, account)) => {
            agents.cancel_provider_account_sign_in(&provider, &account).await?;
            Ok(Value::Null)
        }
        ("provider-admin:paste-relay-sign-in", Input::Paste(provider, address)) => {
            admin.sign_in_pages().paste(&provider, &address).await?;
            Ok(Value::Null)
        }
        ("provider-admin:get-api-key-state", Input::Provider(provider)) => {
            let status = admin.credentials().status(&provider)?;
            Ok(json!({ "provider": provider, "status": status.as_str() }))
        }
        ("provider-admin:set-api-key", Input::ApiKey(provider, key)) => {
            if provider == "codex" {
                return sign_in_codex_with_api_key(admin, &key).await;
            }
            admin.runtimes().ensure_key_provider_cli(&provider).await?;
            let store = Arc::clone(admin.credentials());
            let target = provider.clone();
            let change = credential_change(move || store.set(&target, &key));
            Ok(agents.change_provider_credential(&provider, change).await?)
        }
        ("provider-admin:clear-api-key", Input::Provider(provider)) => {
            let store = Arc::clone(admin.credentials());
            let target = provider.clone();
            let clear = credential_change(move || store.clear(&target));
            Ok(agents.clear_provider_credential(&provider, clear).await?)
        }
        ("provider-admin:get-runtimes", _) => Ok(admin.runtimes().get_status()),
        ("provider-admin:download-runtime", Input::Provider(provider)) => admin.runtimes().download(&provider).await,
        ("provider-admin:cancel-runtime", Input::Provider(provider)) => admin.runtimes().cancel(&provider).await,
        ("provider-admin:check-runtime-updates", _) => admin.runtimes().check_for_updates().await,
        ("provider-admin:list-custom-providers", _) => Ok(admin.custom_provider_changes().list()),
        ("provider-admin:save-custom-provider", Input::Custom(input)) => {
            admin.custom_provider_changes().save(parse_save(&input)?).await
        }
        ("provider-admin:update-custom-provider", Input::Custom(input)) => {
            admin.custom_provider_changes().update(parse_update(&input)?).await
        }
        ("provider-admin:delete-custom-provider", Input::Custom(input)) => {
            admin.custom_provider_changes().remove(parse_delete(&input)?).await
        }
        _ => Err(Failure::message(format!("No handler registered for '{channel}'"))),
    }
}

/// A `providerRuntimes` call.
pub async fn provider_runtimes(admin: &Arc<ProviderAdmin>, channel: &str, params: &Value) -> Result<Value> {
    let runtimes = admin.runtimes();
    match channel {
        "provider-runtimes:get-status" => {
            admin.ready().await;
            Ok(runtimes.get_status())
        }
        "provider-runtimes:download" => {
            let provider = parse_downloadable_provider_id(params)?;
            admin.ready().await;
            runtimes.download(&provider).await
        }
        "provider-runtimes:cancel" => {
            let provider = parse_downloadable_provider_id(params)?;
            admin.ready().await;
            runtimes.cancel(&provider).await
        }
        "provider-runtimes:measure-download" => {
            let provider = parse_managed_provider_id(params)?;
            admin.ready().await;
            let Some(provider) = crate::manager::static_runtime(&provider) else { return Ok(Value::Null) };
            Ok(runtimes.measure_download(provider).await)
        }
        "provider-runtimes:remove-download" => {
            let provider = parse_managed_provider_id(params)?;
            admin.ready().await;
            let Some(provider) = crate::manager::static_runtime(&provider) else { return Ok(Value::Null) };
            runtimes.remove_download(provider).await
        }
        "provider-runtimes:check-for-updates" => {
            admin.ready().await;
            runtimes.check_for_updates().await
        }
        _ => Err(Failure::message(format!("No handler registered for '{channel}'"))),
    }
}

/// A `customProviders` call.
pub async fn custom_providers(admin: &Arc<ProviderAdmin>, channel: &str, params: &Value) -> Result<Value> {
    let changes = admin.custom_provider_changes();
    match channel {
        "custom-providers:list" => Ok(changes.list()),
        "custom-providers:save" => {
            let input = parse_save(params)?;
            admin.ready().await;
            changes.save(input).await
        }
        "custom-providers:delete" => {
            let id = parse_delete(params)?;
            admin.ready().await;
            changes.remove(id).await
        }
        "custom-providers:update" => {
            let input = parse_update(params)?;
            admin.ready().await;
            changes.update(input).await
        }
        _ => Err(Failure::message(format!("No handler registered for '{channel}'"))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn inputs_follow_the_electron_checks() {
        assert_eq!(envelope(&json!(null)).unwrap_err().message, "Invalid agent request.");
        assert_eq!(envelope(&json!({ "serverId": " " })).unwrap_err().message, "serverId is required.");
        assert_eq!(envelope(&json!({ "serverId": "local" })).unwrap(), ("local".to_owned(), Value::Null));
        assert_eq!(parse_provider_id(&json!("nope")).unwrap_err().message, "Unknown provider.");
        assert_eq!(
            parse_downloadable_provider_id(&json!("acp")).unwrap_err().message,
            "CodeBot does not manage this provider's CLI."
        );
        let bad = crate::texts::text("error.provider.codeLoginBadCode");
        assert_eq!(parse_submit_code_login(&json!({ "provider": "codex" })).unwrap_err().message, bad);
        assert_eq!(parse_submit_code_login(&json!({ "provider": "codex", "code": " a\u{7}" })).unwrap_err().message, bad);
        assert_eq!(
            parse_submit_code_login(&json!({ "provider": "codex", "code": "  abc " })).unwrap(),
            ("codex".to_owned(), "abc".to_owned())
        );
        assert_eq!(
            parse_submit_account_code_login(&json!({ "provider": "codex", "code": "x" })).unwrap_err().message,
            "accountId is required."
        );
        assert_eq!(parse_api_key(&json!({ "provider": "codex", "key": " k " })).unwrap().1, "k");
        assert_eq!(
            parse_api_key(&json!({ "provider": "codex", "key": "x".repeat(513) })).unwrap_err().message,
            crate::texts::text("error.provider.keyTooLong")
        );
        assert_eq!(parse_connect_account(&json!({ "provider": "codex", "accountId": null })).unwrap().1, None);
        assert!(is_provider_account_id(&json!("a0123456789abcdef")));
        assert!(!is_provider_account_id(&json!("a0123456789ABCDEF")));
        assert_eq!(
            parse_rename_account(&json!({ "provider": "codex", "accountId": "default", "label": "  " })).unwrap()["label"],
            Value::Null
        );
        assert_eq!(parse_account_pool(&json!({ "enabled": true, "leftOut": ["x"] })).unwrap_err().message, "Invalid provider account pool.");
        assert_eq!(parse_live_voice_account(&json!({ "accountId": null })).unwrap(), json!({ "accountId": null }));
        assert_eq!(parse_setup(&json!({ "preferredProvider": "codex", "preferredModel": "bad model" })).unwrap_err().message, "Unknown model.");
        assert_eq!(
            parse_provider_use(&json!({ "provider": "acp", "on": true })).unwrap_err().message,
            "Custom agents do not have a built-in provider switch."
        );
        assert_eq!(
            parse_paste_relay_sign_in(&json!([])).unwrap_err().message,
            crate::texts::text("error.mcp.relayAddressInvalid")
        );
        assert_eq!(parse_paste_relay_sign_in(&json!({ "provider": "codex", "address": "" })).unwrap_err().message, "Address is required.");
    }

    #[test]
    fn remote_only_channels_refuse_this_computer_after_the_payload_check() {
        assert_eq!(local_refusal("provider-admin:accounts"), Some("error.team.providersUnsupported"));
        assert_eq!(local_refusal("provider-admin:provider-use"), Some("error.team.providerUseUnsupported"));
        assert_eq!(local_refusal("provider-admin:set-host-default-provider"), Some("error.team.providerDefaultUnsupported"));
        assert_eq!(local_refusal("provider-admin:get-runtimes"), None);
        assert!(decode_payload("provider-admin:sign-out", &json!("nope")).is_err());
        for channel in PROVIDER_ADMIN_CHANNELS {
            let refused = decode_payload(channel, &json!(null));
            assert!(refused.is_ok() || !refused.unwrap_err().message.starts_with("No handler"), "{channel}");
        }
    }
}
