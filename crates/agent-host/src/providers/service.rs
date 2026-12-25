//! The provider methods of `AgentService` (`src/backend/agent-service.ts`) that other channel groups call through
//! `codebot_app_services::AgentService` (`crate::service` forwards to these). Each one runs on the agent thread.
use super::ProviderError;
use crate::error::{AgentError, AgentResult};
use crate::host::AgentHost;
use super::failover::CLAUDE_API_KEY_ACCOUNT_ID;
use futures_util::future::BoxFuture;
use serde_json::Value;
use std::future::Future;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

/// Runs `work` on the agent thread of `host`.
pub(crate) async fn on_agent_thread<T, F, Fut>(host: &AgentHost, work: F) -> AgentResult<T>
where
    T: Send + 'static,
    F: FnOnce(Arc<AgentHost>) -> Fut + Send + 'static,
    Fut: Future<Output = AgentResult<T>> + 'static,
{
    let host = host.arc().ok_or_else(|| AgentError::text("error.app.notReady"))?;
    host.run(work).await?
}

/// `listModels()`.
pub async fn list_models(host: &AgentHost) -> AgentResult<Vec<Value>> {
    on_agent_thread(host, |host| async move { Ok(crate::status::list_models(&host)) }).await
}

/// `getStatus()`.
pub async fn get_status(host: &AgentHost) -> AgentResult<Value> {
    on_agent_thread(host, |host| async move { Ok(crate::status::get_status(&host)) }).await
}

/// `refreshProvider(provider)`.
pub async fn refresh_provider(host: &AgentHost, provider: &str) -> AgentResult<Value> {
    let provider = provider.to_string();
    on_agent_thread(host, move |host| async move { Ok(host.providers().refresh_provider(&provider).await?) }).await
}

pub async fn restart_provider(host: &AgentHost, provider: &str) -> AgentResult<Value> {
    let provider = provider.to_string();
    on_agent_thread(host, move |host| async move { Ok(host.providers().restart_provider(&provider).await?) }).await
}

pub async fn choose_installed_cli(host: &AgentHost, provider: &str, installed: bool) -> AgentResult<Value> {
    let provider = provider.to_string();
    on_agent_thread(host, move |host| async move {
        Ok(host.providers().choose_installed_cli(&provider, installed).await?)
    })
    .await
}

/// `projectProvidersOn()`.
pub async fn project_providers_on(host: &AgentHost) -> AgentResult<Vec<String>> {
    on_agent_thread(host, |host| async move { Ok(host.providers().project_providers_on()) }).await
}

/// `providerGloballyOn(provider)`.
pub async fn provider_globally_on(host: &AgentHost, provider: &str) -> AgentResult<bool> {
    let provider = provider.to_string();
    on_agent_thread(host, move |host| async move { Ok(host.providers().provider_setting_on(&provider)) }).await
}

/// `reloadCustomProviderConfig(harness)`: `"restarted"`, `"deferred"` or `"unchanged"` (`CustomProviderRestart`).
pub async fn reload_custom_provider_config(host: &AgentHost, harness: &str) -> AgentResult<String> {
    let harness = harness.to_string();
    on_agent_thread(host, move |host| async move {
        Ok(host.providers().reload_custom_provider_config(&harness).await.to_string())
    })
    .await
}

/// A credential write of the caller, as the runtime runs it (`change: () => Effect<void>`).
pub type CredentialWrite = BoxFuture<'static, Result<(), String>>;

/// `changeProviderCredential(provider, change)`: the runtime holds the provider, runs the write and checks the
/// provider again. A key that the own sign-in used resets the usage limits of the account; the credential change goes
/// to the usage-limit gate.
pub async fn change_provider_credential(host: &AgentHost, provider: &str, change: CredentialWrite) -> AgentResult<Value> {
    let provider = provider.to_string();
    on_agent_thread(host, move |host| async move {
        let runtime = Arc::clone(host.providers());
        let used_key = Arc::new(AtomicBool::new(provider != "claude"));
        let flag = Arc::clone(&used_key);
        let watched = Arc::clone(&runtime);
        let key = provider.clone();
        let write: BoxFuture<'static, Result<(), ProviderError>> = Box::pin(async move {
            if watched.own_sign_in_uses_key(&key) {
                flag.store(true, Ordering::SeqCst);
            }
            change.await.map_err(ProviderError::Other)
        });
        let status = runtime.change_provider_credential(&provider, write).await?;
        let limits = host.usage_limits();
        if used_key.load(Ordering::SeqCst) || runtime.own_sign_in_uses_key(&provider) {
            limits.account_reset(&provider, None);
        }
        limits.credential_changed(&provider, None);
        if provider == "claude" {
            return claude_key_changed(&host).await;
        }
        Ok(status)
    })
    .await
}

/// `clearProviderCredential(provider, clear)`: the Claude API key account goes first, then the credential changes.
pub async fn clear_provider_credential(host: &AgentHost, provider: &str, clear: CredentialWrite) -> AgentResult<Value> {
    if provider == "claude" {
        let busy_check = {
            let provider = provider.to_string();
            on_agent_thread(host, move |host| async move {
                let runtime = host.providers();
                if !runtime.has_provider_account(&provider, CLAUDE_API_KEY_ACCOUNT_ID) {
                    return Ok(false);
                }
                if runtime.provider_busy(&provider) {
                    return Err(AgentError::new(super::runtime::with_provider("error.provider.cliBusyRetry", &provider)));
                }
                Ok(true)
            })
            .await?
        };
        if busy_check {
            remove_provider_account(host, provider, CLAUDE_API_KEY_ACCOUNT_ID).await?;
        }
    }
    change_provider_credential(host, provider, clear).await
}

/// `#claudeKeyChanged()`: the Claude key or its account changed.
async fn claude_key_changed(host: &Arc<AgentHost>) -> AgentResult<Value> {
    let runtime = host.providers();
    let status = if runtime.has_provider_key("claude") {
        runtime.provider_key_changed("claude").await
    } else if runtime.has_provider_account("claude", CLAUDE_API_KEY_ACCOUNT_ID) {
        // `removeProviderAccount("claude", CLAUDE_API_KEY_ACCOUNT_ID)` (already on the agent thread).
        runtime.remove_provider_account("claude", CLAUDE_API_KEY_ACCOUNT_ID).await?;
        runtime.status()
    } else {
        runtime.status()
    };
    let limits = host.usage_limits();
    limits.account_reset("claude", Some(CLAUDE_API_KEY_ACCOUNT_ID));
    limits.credential_changed("claude", Some(CLAUDE_API_KEY_ACCOUNT_ID));
    Ok(status)
}

/// `openExternal` of the caller as the runtime's page opener.
fn page_opener(open: codebot_app_services::OpenExternal) -> super::runtime::OpenPage {
    Arc::new(move |url: String| {
        let open = Arc::clone(&open);
        Box::pin(async move { open(url).await.map_err(|error| error.message) })
    })
}

/// `setProviderOn(provider, on)`.
pub async fn set_provider_on(host: &AgentHost, provider: &str, on: bool) -> AgentResult<Value> {
    let provider = provider.to_string();
    on_agent_thread(host, move |host| async move { Ok(host.providers().set_provider_on(&provider, on).await?) }).await
}

/// `signOutProvider(provider)`: the provider's own sign-out (Muse: `muse logout`).
pub async fn sign_out_provider(host: &AgentHost, provider: &str) -> AgentResult<Value> {
    let provider = provider.to_string();
    on_agent_thread(host, move |host| async move { Ok(host.providers().sign_out_provider(&provider).await?) }).await
}

/// `refreshProviders({ automatic })`.
pub async fn refresh_providers(host: &AgentHost, automatic: bool) -> AgentResult<Value> {
    on_agent_thread(host, move |host| async move { Ok(host.providers().refresh_providers(automatic).await?) }).await
}

/// `connectProvider(provider, openExternal, region)`.
pub async fn connect_provider(
    host: &AgentHost,
    provider: &str,
    open: codebot_app_services::OpenExternal,
    region: &str,
) -> AgentResult<Value> {
    let (provider, region) = (provider.to_string(), region.to_string());
    let open = page_opener(open);
    on_agent_thread(host, move |host| async move {
        Ok(host.providers().connect_provider(&provider, open, &region).await?)
    })
    .await
}

/// `signInProviderOnHost(provider, openPage)`.
pub async fn sign_in_provider_on_host(
    host: &AgentHost,
    provider: &str,
    open: codebot_app_services::OpenExternal,
) -> AgentResult<()> {
    let provider = provider.to_string();
    let open = page_opener(open);
    on_agent_thread(host, move |host| async move {
        Ok(host.providers().sign_in_provider_on_host(&provider, open).await?)
    })
    .await
}

/// `cancelProviderSignIn(provider)`.
pub async fn cancel_provider_sign_in(host: &AgentHost, provider: &str) -> AgentResult<Value> {
    let provider = provider.to_string();
    on_agent_thread(host, move |host| async move { Ok(host.providers().cancel_provider_sign_in(&provider).await?) })
        .await
}

/// `startProviderCodeLogin(provider, onThisComputer)`.
pub async fn start_provider_code_login(host: &AgentHost, provider: &str, on_this_computer: bool) -> AgentResult<Value> {
    let provider = provider.to_string();
    on_agent_thread(host, move |host| async move {
        Ok(host.providers().start_provider_code_login(&provider, on_this_computer).await?)
    })
    .await
}

/// `submitProviderCodeLogin(provider, code)`.
pub async fn submit_provider_code_login(host: &AgentHost, provider: &str, code: &str) -> AgentResult<Value> {
    let (provider, code) = (provider.to_string(), code.to_string());
    on_agent_thread(host, move |host| async move { Ok(host.providers().submit_provider_code_login(&provider, &code)?) })
        .await
}

/// `cancelProviderCodeLogin(provider)`.
pub async fn cancel_provider_code_login(host: &AgentHost, provider: &str) -> AgentResult<Value> {
    let provider = provider.to_string();
    on_agent_thread(host, move |host| async move {
        Ok(host.providers().cancel_provider_code_login(&provider).await?)
    })
    .await
}

/// `signInCodexWithApiKey(apiKey)`: `changeProviderCredential("codex", () => saveCodexApiKey(apiKey))`.
pub async fn sign_in_codex_with_api_key(host: &AgentHost, api_key: &str) -> AgentResult<Value> {
    let runtime = Arc::clone(host.providers());
    let key = api_key.to_string();
    let write: CredentialWrite = Box::pin(async move { runtime.save_codex_api_key(&key).await.map_err(|error| error.message()) });
    change_provider_credential(host, "codex", write).await
}

pub async fn connect_provider_account(
    host: &AgentHost,
    provider: &str,
    account_id: Option<&str>,
    open: codebot_app_services::OpenExternal,
) -> AgentResult<Value> {
    let (provider, account_id) = (provider.to_string(), account_id.map(str::to_string));
    let open = page_opener(open);
    on_agent_thread(host, move |host| async move {
        Ok(host.providers().connect_provider_account_now(&provider, account_id.as_deref(), open).await?)
    })
    .await
}

pub async fn sign_in_provider_account_on_host(
    host: &AgentHost,
    provider: &str,
    account_id: Option<&str>,
    open: codebot_app_services::OpenExternal,
) -> AgentResult<()> {
    let (provider, account_id) = (provider.to_string(), account_id.map(str::to_string));
    let open = page_opener(open);
    on_agent_thread(host, move |host| async move {
        Ok(host.providers().sign_in_provider_account_on_host(&provider, account_id.as_deref(), open).await?)
    })
    .await
}

pub async fn start_provider_account_code_login(host: &AgentHost, provider: &str, account_id: Option<&str>) -> AgentResult<Value> {
    let (provider, account_id) = (provider.to_string(), account_id.map(str::to_string));
    on_agent_thread(host, move |host| async move {
        Ok(host.providers().start_provider_account_code_login(&provider, account_id.as_deref()).await?)
    })
    .await
}

pub async fn submit_provider_account_code_login(host: &AgentHost, provider: &str, account_id: &str, code: &str) -> AgentResult<()> {
    let (provider, account_id, code) = (provider.to_string(), account_id.to_string(), code.to_string());
    on_agent_thread(host, move |host| async move {
        Ok(host.providers().submit_provider_account_code_login(&provider, &account_id, &code)?)
    })
    .await
}

pub async fn provider_account_code_login_status(host: &AgentHost, provider: &str, account_id: &str) -> AgentResult<Value> {
    let (provider, account_id) = (provider.to_string(), account_id.to_string());
    on_agent_thread(host, move |host| async move { Ok(host.providers().provider_account_code_login_status(&provider, &account_id)) })
        .await
}

pub async fn cancel_provider_account_sign_in(host: &AgentHost, provider: &str, account_id: &str) -> AgentResult<Value> {
    let (provider, account_id) = (provider.to_string(), account_id.to_string());
    on_agent_thread(host, move |host| async move {
        let runtime = host.providers();
        runtime.cancel_provider_account_sign_in(&provider, &account_id).await;
        Ok(runtime.status())
    })
    .await
}

pub async fn rename_provider_account(host: &AgentHost, provider: &str, account_id: &str, label: Option<&str>) -> AgentResult<Value> {
    let (provider, account_id, label) = (provider.to_string(), account_id.to_string(), label.map(str::to_string));
    on_agent_thread(host, move |host| async move {
        let runtime = host.providers();
        runtime.rename_provider_account(&provider, &account_id, label.as_deref())?;
        Ok(runtime.status())
    })
    .await
}

/// `connectProviderAccountKey(provider, accountId, key)`.
pub async fn connect_provider_account_key(host: &AgentHost, provider: &str, account_id: Option<&str>, key: &str) -> AgentResult<Value> {
    let (provider, account_id, key) = (provider.to_string(), account_id.map(str::to_string), key.to_string());
    on_agent_thread(host, move |host| async move {
        let runtime = Arc::clone(host.providers());
        let account_id = runtime.connect_provider_account_key(&provider, account_id.as_deref(), &key).await?;
        let limits = host.usage_limits();
        limits.account_reset(&provider, Some(&account_id));
        limits.credential_changed(&provider, Some(&account_id));
        Ok(runtime.status())
    })
    .await
}

/// `removeProviderAccount(provider, accountId)`: in `endpoints.runExclusive`, the agents and the queued runtimes on the
/// account move to the default account first.
pub async fn remove_provider_account(host: &AgentHost, provider: &str, account_id: &str) -> AgentResult<Value> {
    let (provider, account_id) = (provider.to_string(), account_id.to_string());
    let _endpoints = host.endpoints_exclusive().await;
    on_agent_thread(host, move |host| async move {
        move_agents_off_account(&host, &provider, &account_id).await?;
        let runtime = Arc::clone(host.providers());
        runtime.remove_provider_account(&provider, &account_id).await?;
        let limits = host.usage_limits();
        limits.account_reset(&provider, Some(&account_id));
        limits.credential_changed(&provider, Some(&account_id));
        Ok(runtime.status())
    })
    .await
}

pub async fn set_provider_account_pool(
    host: &AgentHost,
    provider: &str,
    enabled: bool,
    left_out: Vec<String>,
    order: Option<Vec<String>>,
) -> AgentResult<Value> {
    let provider = provider.to_string();
    on_agent_thread(host, move |host| async move {
        let runtime = host.providers();
        runtime.set_provider_account_pool(&provider, enabled, &left_out, order.as_deref())?;
        super::failover::pool_changed(&host, &provider, enabled);
        Ok(runtime.status())
    })
    .await
}

pub async fn set_live_voice_account(host: &AgentHost, account_id: Option<&str>) -> AgentResult<Value> {
    let account_id = account_id.map(str::to_string);
    on_agent_thread(host, move |host| async move {
        let runtime = host.providers();
        runtime.set_live_voice_account(account_id.as_deref())?;
        Ok(runtime.status())
    })
    .await
}

pub async fn provider_account_usage(host: &AgentHost) -> AgentResult<Value> {
    on_agent_thread(host, move |host| async move {
        let limits: Vec<Value> = host
            .providers()
            .account_usage_limits_of_all()
            .await
            .into_iter()
            // The rows go whole: the popover also reads `tertiary`, `groups`, `sharedQuotaWith`, `creditsAvailable`,
            // `readFailed` and `signInRequired` (`ipc-agent-status.ts`).
            .collect();
        Ok(serde_json::json!({ "limits": limits }))
    })
    .await
}

/// The usage of the host's own sign-ins (`signIns`) and added accounts (`limits`), without the accounts of members.
pub async fn provider_account_usage_details(host: &AgentHost) -> AgentResult<Value> {
    on_agent_thread(host, move |host| async move {
        let usage = host.providers().usage(None, None).await?;
        let rows = usage["limits"].as_array().cloned().unwrap_or_default();
        let (limits, sign_ins): (Vec<Value>, Vec<Value>) = rows
            .into_iter()
            .filter(|limit| !limit["accountId"].as_str().is_some_and(super::person_accounts::owned_by_person))
            .partition(|limit| limit["accountId"].is_string());
        Ok(serde_json::json!({ "limits": limits, "signIns": sign_ins }))
    })
    .await
}

pub async fn cancel_provider_account_host_sign_in(host: &AgentHost, provider: &str) -> AgentResult<()> {
    let provider = provider.to_string();
    on_agent_thread(host, move |host| async move {
        host.providers().cancel_provider_account_host_sign_in(&provider).await;
        Ok(())
    })
    .await
}

fn on_account(choice: &Value, provider: &str, account_id: &str) -> bool {
    choice.get("provider").and_then(Value::as_str).unwrap_or("codex") == provider
        && choice.get("providerAccountId").and_then(Value::as_str) == Some(account_id)
}

async fn move_agents_off_account(host: &Arc<AgentHost>, provider: &str, account_id: &str) -> AgentResult<()> {
    let store = host.store()?;
    let agents: Vec<crate::store::Agent> =
        store.list().into_iter().filter(|agent| on_account(&Value::Object(agent.clone()), provider, account_id)).collect();
    let busy = agents.iter().any(|agent| {
        let id = crate::store::agent::id(agent);
        crate::conversation::runs_turn(host, id).unwrap_or(false) || host.mailbox().with(|mailbox| mailbox.has_unfinished_delivery(id))
    });
    if busy {
        return Err(AgentError::text("error.provider.accountInUse"));
    }
    for agent in agents {
        let mut choice = agent.clone();
        choice.insert("provider".into(), Value::String(provider.to_owned()));
        let mut input = serde_json::Map::new();
        input.insert("agentId".into(), Value::String(crate::store::agent::id(&agent).to_owned()));
        input.insert("providerAccountId".into(), Value::Null);
        if let Some((model, effort)) = super::agent_update::model_for_account(host, &choice, None) {
            input.insert("model".into(), Value::String(model));
            input.insert("reasoningEffort".into(), Value::String(effort));
        }
        Box::pin(super::agent_update::apply_agent_update(host, input, None, None, false)).await?;
    }
    let queued: Vec<crate::store::Agent> = store
        .list()
        .into_iter()
        .filter(|agent| agent.get("pendingRuntime").is_some_and(|pending| on_account(pending, provider, account_id)))
        .collect();
    for agent in &queued {
        let Some(Value::Object(pending)) = agent.get("pendingRuntime") else { continue };
        let mut runtime = pending.clone();
        runtime.remove("providerAccountId");
        if let Some((model, effort)) = super::agent_update::model_for_account(host, pending, None) {
            runtime.insert("model".into(), Value::String(model));
            runtime.insert("reasoningEffort".into(), Value::String(effort));
        }
        let mut input = serde_json::Map::new();
        input.insert("agentId".into(), Value::String(crate::store::agent::id(agent).to_owned()));
        input.insert("pendingRuntime".into(), Value::Object(runtime));
        store.update_agent(&input, None)?;
    }
    if !queued.is_empty() {
        crate::lifecycle::emit_agents_changed(host)?;
    }
    Ok(())
}
