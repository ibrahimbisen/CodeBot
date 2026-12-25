//! `providers` (`IPC_ENDPOINTS.providers`), owner CLIENT. Electron: `src/main/ipc/provider-handlers.ts` (the
//! `providers` part; `providerRuntimes` is in `provider_runtimes.rs`).
//!
//! The parsers are the ones of `codebot_provider_admin::handlers` (the same functions of provider-handlers.ts that
//! `providerAdmin` uses). The work is the agent service's (`context.services.agents()`, RT-WIRE3) and the provider
//! admin's (runtimes, provider keys, sign-in pages: [`provider_admin`]). The OpenCode server setting
//! (`opencode-server-store.ts`) is here, with its logic in `codebot_providers::opencode_server`.
//!
//! A payload the renderer leaves out (`undefined`) arrives as `null`: `app:refresh-agent-providers` reads it as
//! `undefined` (TS `optionalPayload`).
//!
//! How to add a channel: `crates/tauri-shell/tools/tauri-ipc.md`, "How to add a channel".
use super::provider_admin::provider_admin;
use super::{Context, Group};
use codebot_app_services::{OpenExternal, ServiceError};
use codebot_bridge::protocol::RpcError;
use codebot_bridge::server::Registry;
use codebot_provider_admin::admin::ProviderAdmin;
use codebot_provider_admin::failure::Failure;
use codebot_provider_admin::handlers::{
    parse_account, parse_account_pool, parse_api_key, parse_connect_account, parse_connect_account_key,
    parse_live_voice_account, parse_managed_provider_id, parse_provider_id, parse_provider_use, parse_rename_account, parse_use_account,
    parse_reset_usage,
};
use codebot_provider_admin::providers::display_name;
use codebot_provider_admin::texts;
use codebot_providers::opencode_server::{self, FetchServer, Stored};
use serde_json::{Value, json};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, PoisonError};

pub const GROUP: Group = Group {
    name: "providers",
    requests: &[
        "app:set-provider-on",
        "app:connect-provider",
        "app:connect-provider-mainland-china",
        "app:cancel-provider-sign-in",
        "app:refresh-agent-providers",
        "app:restart-provider",
        "app:cancel-provider-restart",
        "app:choose-installed-cli",
        "app:update-provider-cli",
        "app:set-provider-api-key",
        "app:clear-provider-api-key",
        "app:get-provider-api-key-state",
        "app:start-provider-code-login",
        "app:cancel-provider-code-login",
        "app:connect-provider-account",
        "app:connect-provider-account-key",
        "app:cancel-provider-account-sign-in",
        "app:rename-provider-account",
        "app:remove-provider-account",
        "app:set-provider-account-pool",
        "app:use-provider-account",
        "app:set-live-voice-account",
        "app:sign-out-provider",
        "app:provider-usage-resets",
        "app:reset-provider-usage",
        "app:get-opencode-server",
        "app:set-opencode-server",
        "app:check-opencode-server",
    ],
    remote: &[],
    events: &[],
    register,
};

/// `mainlandChinaSignInSite` of the provider descriptors: only Kimi has one.
fn has_mainland_china_sign_in(provider: &str) -> bool {
    provider == "kimi"
}

fn register(registry: &mut Registry, context: &Context) {
    for channel in GROUP.requests {
        let context = context.clone();
        registry.register(channel, move |call| {
            let context = context.clone();
            async move { handle(&context, channel, &call.params).await }
        });
    }
}

fn service(error: ServiceError) -> RpcError {
    error.into()
}

fn failure(error: Failure) -> RpcError {
    error.into()
}

fn plain(message: impl Into<String>) -> RpcError {
    failure(Failure::message(message))
}

/// The link check of `connect` and `connectProviderAccount`: `new URL(value)`, then only `https:`.
fn sign_in_link(value: &str) -> Result<String, ServiceError> {
    let url = url::Url::parse(value).map_err(|_| ServiceError::new("Invalid URL"))?;
    if url.scheme() != "https" {
        return Err(ServiceError::new(texts::text("error.provider.httpsSignInLinkOnly")));
    }
    Ok(url.to_string())
}

/// `openLink` of a provider sign-in: the link is checked, `signInPages.opened` notes it (only `connect`), then the
/// browser opens it.
fn opener(context: &Context, admin: Option<(Arc<ProviderAdmin>, String)>) -> OpenExternal {
    let services = context.services.clone();
    Arc::new(move |value: String| {
        let shell = services.shell();
        let admin = admin.clone();
        Box::pin(async move {
            let link = sign_in_link(&value)?;
            if let Some((admin, provider)) = &admin {
                admin.sign_in_pages().opened(provider, &link);
            }
            shell.open_link(&link).await
        })
    })
}

/// `connect(provider, region)`.
async fn connect(context: &Context, provider: String, region: &str) -> Result<Value, RpcError> {
    let admin = provider_admin(context);
    admin.ready().await;
    admin.runtimes().ensure_key_provider_cli(&provider).await.map_err(failure)?;
    admin.runtimes().download_again_when_gone(&provider).await.map_err(failure)?;
    admin.sign_in_pages().forget(&provider);
    let open = opener(context, Some((Arc::clone(&admin), provider.clone())));
    context.services.agents().connect_provider(&provider, open, region).await.map_err(service)
}

fn credential_work(
    work: impl FnOnce() -> Result<(), Failure> + Send + 'static,
) -> codebot_app_services::agents::CredentialChange {
    Box::pin(async move {
        match tokio::task::spawn_blocking(work).await {
            Ok(result) => result.map_err(ServiceError::from),
            Err(error) => Err(ServiceError::new(error.to_string())),
        }
    })
}

async fn handle(context: &Context, channel: &str, params: &Value) -> Result<Value, RpcError> {
    let agents = context.services.agents();
    match channel {
        "app:set-provider-on" => {
            let input = parse_provider_use(params).map_err(failure)?;
            let provider = input["provider"].as_str().unwrap_or_default();
            agents.set_provider_on(provider, input["on"] == json!(true)).await.map_err(service)
        }
        "app:connect-provider" => connect(context, parse_provider_id(params).map_err(failure)?, "global").await,
        "app:connect-provider-mainland-china" => {
            let provider = parse_provider_id(params).map_err(failure)?;
            if !has_mainland_china_sign_in(&provider) {
                return Err(failure(Failure::text_with(
                    "error.provider.noMainlandChinaSignIn",
                    &[("provider", display_name(&provider).to_owned())],
                )));
            }
            connect(context, provider, "mainland-cn").await
        }
        "app:cancel-provider-sign-in" => {
            let provider = parse_provider_id(params).map_err(failure)?;
            provider_admin(context).sign_in_pages().forget(&provider);
            agents.cancel_provider_sign_in(&provider).await.map_err(service)
        }
        "app:update-provider-cli" => {
            let provider = parse_managed_provider_id(params).map_err(failure)?;
            let admin = provider_admin(context);
            admin.ready().await;
            admin.runtimes().download_and_wait(&provider).await.map_err(failure)?;
            agents.get_status().await.map_err(service)
        }
        "app:refresh-agent-providers" => {
            let automatic = match params {
                Value::Null => false,
                Value::Object(input) => match input.get("automatic") {
                    Some(Value::Bool(automatic)) => *automatic,
                    _ => return Err(plain("Invalid provider refresh.")),
                },
                _ => return Err(plain("Invalid provider refresh.")),
            };
            agents.refresh_providers(automatic).await.map_err(service)
        }
        "app:restart-provider" => {
            agents.restart_provider(&parse_provider_id(params).map_err(failure)?).await.map_err(service)
        }
        "app:cancel-provider-restart" => {
            agents.cancel_provider_restart(&parse_provider_id(params).map_err(failure)?).await.map_err(service)
        }
        "app:choose-installed-cli" => {
            let Some(installed) = params.as_object().and_then(|input| input.get("installed")).and_then(Value::as_bool)
            else {
                return Err(plain("Invalid provider CLI choice."));
            };
            let provider = parse_managed_provider_id(params.get("provider").unwrap_or(&Value::Null)).map_err(failure)?;
            agents.choose_installed_cli(&provider, installed).await.map_err(service)
        }
        "app:start-provider-code-login" => {
            let provider = parse_provider_id(params).map_err(failure)?;
            let admin = provider_admin(context);
            admin.ready().await;
            admin.runtimes().download_again_when_gone(&provider).await.map_err(failure)?;
            agents.start_provider_code_login(&provider, true).await.map_err(service)
        }
        "app:cancel-provider-code-login" => {
            agents.cancel_provider_code_login(&parse_provider_id(params).map_err(failure)?).await.map_err(service)
        }
        "app:set-provider-api-key" => {
            let (provider, key) = parse_api_key(params).map_err(failure)?;
            if provider == "codex" {
                codebot_provider_admin::secrets::register(&key);
                return agents.sign_in_codex_with_api_key(&key).await.map_err(service);
            }
            let admin = provider_admin(context);
            admin.ready().await;
            admin.runtimes().ensure_key_provider_cli(&provider).await.map_err(failure)?;
            let store = Arc::clone(admin.credentials());
            let target = provider.clone();
            let change = credential_work(move || store.set(&target, &key));
            agents.change_provider_credential(&provider, change).await.map_err(service)
        }
        "app:clear-provider-api-key" => {
            let provider = parse_provider_id(params).map_err(failure)?;
            let admin = provider_admin(context);
            admin.ready().await;
            let store = Arc::clone(admin.credentials());
            let target = provider.clone();
            let clear = credential_work(move || store.clear(&target));
            agents.clear_provider_credential(&provider, clear).await.map_err(service)
        }
        "app:get-provider-api-key-state" => {
            let provider = parse_provider_id(params).map_err(failure)?;
            let admin = provider_admin(context);
            admin.ready().await;
            let status = admin.credentials().status(&provider).map_err(failure)?;
            Ok(json!({ "provider": provider, "status": status.as_str() }))
        }
        "app:connect-provider-account" => {
            let (provider, account) = parse_connect_account(params).map_err(failure)?;
            let open = opener(context, None);
            agents.connect_provider_account(&provider, account.as_deref(), open).await.map_err(service)
        }
        "app:connect-provider-account-key" => {
            let input = parse_connect_account_key(params).map_err(failure)?;
            agents
                .connect_provider_account_key(
                    input["provider"].as_str().unwrap_or_default(),
                    input["accountId"].as_str(),
                    input["key"].as_str().unwrap_or_default(),
                )
                .await
                .map_err(service)
        }
        "app:cancel-provider-account-sign-in" => {
            let (provider, account) = parse_account(params).map_err(failure)?;
            agents.cancel_provider_account_sign_in(&provider, &account).await.map_err(service)
        }
        "app:rename-provider-account" => {
            let input = parse_rename_account(params).map_err(failure)?;
            agents
                .rename_provider_account(
                    input["provider"].as_str().unwrap_or_default(),
                    input["accountId"].as_str().unwrap_or_default(),
                    input["label"].as_str(),
                )
                .await
                .map_err(service)
        }
        "app:remove-provider-account" => {
            let (provider, account) = parse_account(params).map_err(failure)?;
            agents.remove_provider_account(&provider, &account).await.map_err(service)
        }
        "app:set-provider-account-pool" => {
            let input = parse_account_pool(params).map_err(failure)?;
            let left_out = input["leftOut"]
                .as_array()
                .map(|ids| ids.iter().filter_map(Value::as_str).map(str::to_owned).collect())
                .unwrap_or_default();
            agents
                .set_provider_account_pool(
                    input["provider"].as_str().unwrap_or_default(),
                    input["enabled"] == json!(true),
                    left_out,
                    input["order"]
                        .as_array()
                        .map(|ids| ids.iter().filter_map(Value::as_str).map(str::to_owned).collect()),
                )
                .await
                .map_err(service)
        }
        "app:use-provider-account" => {
            let input = parse_use_account(params).map_err(failure)?;
            agents
                .use_provider_account(
                    input["provider"].as_str().unwrap_or_default(),
                    input["accountId"].as_str().unwrap_or_default(),
                    input["acceptCost"] == json!(true),
                )
                .await
                .map_err(service)
        }
        "app:set-live-voice-account" => {
            let input = parse_live_voice_account(params).map_err(failure)?;
            agents.set_live_voice_account(input["accountId"].as_str()).await.map_err(service)
        }
        "app:sign-out-provider" => {
            agents.sign_out_provider(&parse_provider_id(params).map_err(failure)?).await.map_err(service)
        }
        "app:provider-usage-resets" => {
            agents.provider_usage_resets(&parse_provider_id(params).map_err(failure)?).await.map_err(service)
        }
        "app:reset-provider-usage" => {
            let input = parse_reset_usage(params).map_err(failure)?;
            agents
                .reset_provider_usage(
                    input["provider"].as_str().unwrap_or_default(),
                    input["accountId"].as_str().unwrap_or_default(),
                )
                .await
                .map_err(service)
        }
        "app:get-opencode-server" => {
            let setting = open_code_server(context);
            let password = setting.password(context).await;
            Ok(setting.stored().settings(password.is_some()))
        }
        "app:set-opencode-server" => {
            let update = opencode_server::parse_update(params).map_err(plain)?;
            open_code_server(context).set(context, update).await
        }
        "app:check-opencode-server" => {
            let input = opencode_server::parse_check(params).map_err(plain)?;
            let setting = open_code_server(context);
            let username = opencode_server::js_trim(&input.username);
            let username = if username.is_empty() { opencode_server::DEFAULT_USERNAME } else { username }.to_owned();
            let password = match input.password {
                Some(password) => Some(password),
                None => setting.password(context).await,
            };
            let input = opencode_server::CheckInput { url: input.url, username, password };
            tokio::task::spawn_blocking(move || opencode_server::check(&input, &FetchServer))
                .await
                .map_err(|error| plain(error.to_string()))
        }
        _ => Err(plain(format!("No handler registered for '{channel}'"))),
    }
}

/// The OpenCode server setting of the app (`openCodeServerControl` over `codebot-opencode-server-v1.json` and the
/// provider credential store).
struct OpenCodeServerSetting {
    path: PathBuf,
    stored: Mutex<Stored>,
    changes: tokio::sync::Mutex<()>,
}

fn open_code_server(context: &Context) -> Arc<OpenCodeServerSetting> {
    context.shared(|context| {
        let path = context.user_data.join(opencode_server::PREFERENCE_FILE);
        let stored = match crate::prefs::files::read_text(&path) {
            crate::prefs::files::Text::Read(text) => {
                serde_json::from_str::<Value>(&text).ok().and_then(|parsed| Stored::decode(&parsed)).unwrap_or_default()
            }
            _ => Stored::default(),
        };
        OpenCodeServerSetting { path, stored: Mutex::new(stored), changes: tokio::sync::Mutex::new(()) }
    })
}

/// `credentials.openCodeServer()` (`openCodeServerControl.resolve`): the saved OpenCode server with the saved
/// password, `None` when OpenCode starts on this computer.
pub(crate) fn opencode_connection(context: &Context) -> Option<codebot_providers::opencode_remote::Connection> {
    let stored = open_code_server(context).stored();
    if stored.mode != "remote" || stored.url.is_empty() {
        return None;
    }
    let password = provider_admin(context).credentials().secret(opencode_server::PASSWORD_SECRET).ok().flatten();
    Some(codebot_providers::opencode_remote::Connection {
        url: stored.url.clone(),
        username: if stored.username.is_empty() { opencode_server::DEFAULT_USERNAME.to_owned() } else { stored.username.clone() },
        password,
        folder: (!stored.folder.is_empty()).then(|| stored.folder.clone()),
    })
}

impl OpenCodeServerSetting {
    fn stored(&self) -> Stored {
        self.stored.lock().unwrap_or_else(PoisonError::into_inner).clone()
    }

    async fn password(&self, context: &Context) -> Option<String> {
        let admin = provider_admin(context);
        admin.ready().await;
        admin.credentials().secret(opencode_server::PASSWORD_SECRET).ok().flatten()
    }

    /// `set(update)`: check, save the password change, save the file, then restart OpenCode when the connection
    /// changed (`providerSpawnSettingsChanged("opencode")`; a failure there is only logged).
    async fn set(&self, context: &Context, update: opencode_server::Update) -> Result<Value, RpcError> {
        let _permit = self.changes.lock().await;
        let before = self.stored().connection(self.password(context).await.as_deref());
        let next = opencode_server::checked_update(&update).map_err(plain)?;
        if let Some(change) = opencode_server::password_change(&update) {
            let admin = provider_admin(context);
            let store = Arc::clone(admin.credentials());
            let changes = vec![(opencode_server::PASSWORD_SECRET.to_owned(), change)];
            tokio::task::spawn_blocking(move || store.set_secrets(&changes))
                .await
                .map_err(|error| plain(error.to_string()))?
                .map_err(failure)?;
        }
        let path = self.path.clone();
        let file = next.file();
        tokio::task::spawn_blocking(move || crate::prefs::files::write_json_atomically(&path, &file))
            .await
            .map_err(|error| plain(error.to_string()))?
            .map_err(|error| plain(error.to_string()))?;
        *self.stored.lock().unwrap_or_else(PoisonError::into_inner) = next;
        let password = self.password(context).await;
        if self.stored().connection(password.as_deref()) != before
            && let Err(error) = context.services.agents().provider_spawn_settings_changed("opencode").await
        {
            tracing::warn!(%error, "OpenCode did not restart after its server setting changed.");
        }
        Ok(self.stored().settings(password.is_some()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sign_in_links_must_be_https() {
        assert_eq!(sign_in_link("https://kimi.com/a b").unwrap(), "https://kimi.com/a%20b");
        assert_eq!(sign_in_link("not a link").unwrap_err().message, "Invalid URL");
        assert_eq!(
            sign_in_link("http://kimi.com").unwrap_err().message,
            "Only HTTPS sign-in links can open in the browser."
        );
    }
}
