//! The `remote` branch of each `providerAdmin` channel (`providerAdminIpcHandlers` in
//! src/main/ipc/provider-admin-handlers.ts): the request goes to another server through `RemoteServers`, on the
//! newest route that the server supports, and its answer is checked as the TypeScript decoders check it.
use crate::admin::ProviderAdmin;
use crate::contract::{
    PROVIDER_HOST_SIGN_IN_ERROR_LIMIT, accept_empty, decode_custom_provider_result, decode_custom_provider_summaries,
    decode_host_default_provider_from_host, decode_host_provider_account_models, decode_host_provider_account_pools, decode_host_provider_account_uses,
    decode_host_provider_account_usage, decode_host_provider_accounts, decode_live_voice_account,
    decode_provider_account_code_login_start, decode_provider_account_code_login_status, decode_provider_api_key_status,
    decode_provider_code_login_start, decode_provider_host_sign_in_status, decode_provider_runtime_snapshot,
    decode_provider_runtime_snapshot_v8, decode_provider_usage_reset_outcome_from_host,
    decode_provider_usage_resets_from_host, decode_provider_use_from_host, decode_sign_in_relay_flow,
    with_host_provider_account_models,
};
use crate::failure::{Failure, Result};
use crate::handlers::Input;
use crate::relay::{RelayPost, RelayRemote, SignInRelayClient};
use crate::remote_status::read_remote_agent_status;
use crate::texts::text;
use codebot_app_services::{Decoder, RemoteRequestInit, RemoteServers};
use serde_json::{Map, Value, json};
use std::collections::HashMap;
use std::sync::{Arc, Mutex, PoisonError};
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

/// The routes of one version of the provider admin API (`PROVIDERS_*_ROUTES`); a version without a route has `""`.
pub struct ProviderRoutes {
    pub code_login_start: &'static str,
    pub code_login_submit: &'static str,
    pub code_login_cancel: &'static str,
    pub api_key_state: &'static str,
    pub api_key_set: &'static str,
    pub api_key_clear: &'static str,
    pub runtimes_status: &'static str,
    pub runtimes_download: &'static str,
    pub runtimes_cancel: &'static str,
    pub runtimes_check: &'static str,
}

const NO_ROUTES: ProviderRoutes = ProviderRoutes {
    code_login_start: "",
    code_login_submit: "",
    code_login_cancel: "",
    api_key_state: "",
    api_key_set: "",
    api_key_clear: "",
    runtimes_status: "",
    runtimes_download: "",
    runtimes_cancel: "",
    runtimes_check: "",
};

/// `PROVIDERS_ADMIN_CAPABILITY`.
pub const PROVIDERS_ADMIN_CAPABILITY: &str = "providers-v1";
pub const PROVIDERS_RUNTIMES_V2_CAPABILITY: &str = "providers-v2";
pub const PROVIDERS_SIGN_IN_V3_CAPABILITY: &str = "providers-v3";
pub const PROVIDERS_V4_CAPABILITY: &str = "providers-v4";
pub const PROVIDERS_V5_CAPABILITY: &str = "providers-v5";
pub const PROVIDERS_V8_CAPABILITY: &str = "providers-v8";

/// `PROVIDERS_ADMIN_ROUTES`.
pub const PROVIDERS_ADMIN_ROUTES: ProviderRoutes = ProviderRoutes {
    code_login_start: "/v1/admin/providers/code-login/start",
    code_login_cancel: "/v1/admin/providers/code-login/cancel",
    api_key_state: "/v1/admin/providers/api-key/state",
    api_key_set: "/v1/admin/providers/api-key/set",
    api_key_clear: "/v1/admin/providers/api-key/clear",
    runtimes_status: "/v1/admin/providers/runtimes/status",
    runtimes_download: "/v1/admin/providers/runtimes/download",
    runtimes_cancel: "/v1/admin/providers/runtimes/cancel",
    runtimes_check: "/v1/admin/providers/runtimes/check-updates",
    ..NO_ROUTES
};

/// `PROVIDERS_RUNTIMES_V2_ROUTES`.
pub const PROVIDERS_RUNTIMES_V2_ROUTES: ProviderRoutes = ProviderRoutes {
    runtimes_status: "/v1/admin/providers/v2/runtimes/status",
    runtimes_download: "/v1/admin/providers/v2/runtimes/download",
    runtimes_cancel: "/v1/admin/providers/v2/runtimes/cancel",
    runtimes_check: "/v1/admin/providers/v2/runtimes/check-updates",
    ..NO_ROUTES
};

/// `PROVIDERS_SIGN_IN_V3_ROUTES`.
pub const PROVIDERS_SIGN_IN_V3_ROUTES: ProviderRoutes = ProviderRoutes {
    code_login_start: "/v1/admin/providers/v3/code-login/start",
    code_login_submit: "/v1/admin/providers/v3/code-login/submit",
    code_login_cancel: "/v1/admin/providers/v3/code-login/cancel",
    ..NO_ROUTES
};

/// `PROVIDERS_V4_ROUTES`.
pub const PROVIDERS_V4_ROUTES: ProviderRoutes = ProviderRoutes {
    code_login_start: "/v1/admin/providers/v4/code-login/start",
    code_login_submit: "/v1/admin/providers/v4/code-login/submit",
    code_login_cancel: "/v1/admin/providers/v4/code-login/cancel",
    runtimes_status: "/v1/admin/providers/v4/runtimes/status",
    runtimes_download: "/v1/admin/providers/v4/runtimes/download",
    runtimes_cancel: "/v1/admin/providers/v4/runtimes/cancel",
    runtimes_check: "/v1/admin/providers/v4/runtimes/check-updates",
    ..NO_ROUTES
};

/// `PROVIDERS_V5_ROUTES`.
pub const PROVIDERS_V5_ROUTES: ProviderRoutes = ProviderRoutes {
    code_login_start: "/v1/admin/providers/v5/code-login/start",
    code_login_submit: "/v1/admin/providers/v5/code-login/submit",
    code_login_cancel: "/v1/admin/providers/v5/code-login/cancel",
    api_key_state: "/v1/admin/providers/v5/api-key/state",
    api_key_set: "/v1/admin/providers/v5/api-key/set",
    api_key_clear: "/v1/admin/providers/v5/api-key/clear",
    runtimes_status: "/v1/admin/providers/v5/runtimes/status",
    runtimes_download: "/v1/admin/providers/v5/runtimes/download",
    runtimes_cancel: "/v1/admin/providers/v5/runtimes/cancel",
    runtimes_check: "/v1/admin/providers/v5/runtimes/check-updates",
};

/// `PROVIDERS_V8_ROUTES`.
pub const PROVIDERS_V8_ROUTES: ProviderRoutes = ProviderRoutes {
    code_login_start: "/v1/admin/providers/v8/code-login/start",
    code_login_submit: "/v1/admin/providers/v8/code-login/submit",
    code_login_cancel: "/v1/admin/providers/v8/code-login/cancel",
    api_key_state: "/v1/admin/providers/v8/api-key/state",
    api_key_set: "/v1/admin/providers/v8/api-key/set",
    api_key_clear: "/v1/admin/providers/v8/api-key/clear",
    runtimes_status: "/v1/admin/providers/v8/runtimes/status",
    runtimes_download: "/v1/admin/providers/v8/runtimes/download",
    runtimes_cancel: "/v1/admin/providers/v8/runtimes/cancel",
    runtimes_check: "/v1/admin/providers/v8/runtimes/check-updates",
};

/// The custom provider routes of one version (`CUSTOM_PROVIDER_*_ROUTES`); `update` is `""` where there is none.
pub struct CustomRoutes {
    pub list: &'static str,
    pub save: &'static str,
    pub delete: &'static str,
    pub update: &'static str,
    /// The harness-choice routes: a saved provider always names its harness.
    pub harness_choice: bool,
}

pub const CUSTOM_PROVIDER_HARNESS_CHOICE_CAPABILITY: &str = "custom-provider-harness-choice-v1";
pub const CUSTOM_PROVIDER_EDIT_CAPABILITY: &str = "custom-provider-edit-v1";
pub const CUSTOM_PROVIDER_HARNESS_CAPABILITY: &str = "custom-provider-harness-v1";

pub const CUSTOM_PROVIDER_HARNESS_CHOICE_ROUTES: CustomRoutes = CustomRoutes {
    list: "/v1/admin/providers/custom-harness-choice/list",
    save: "/v1/admin/providers/custom-harness-choice/save",
    delete: "/v1/admin/providers/custom-harness-choice/delete",
    update: "/v1/admin/providers/custom-harness-choice/update",
    harness_choice: true,
};
pub const CUSTOM_PROVIDER_EDIT_ROUTES: CustomRoutes = CustomRoutes {
    list: "/v1/admin/providers/custom-edit/list",
    save: "/v1/admin/providers/custom-edit/save",
    delete: "/v1/admin/providers/custom-edit/delete",
    update: "/v1/admin/providers/custom-edit/update",
    harness_choice: false,
};
pub const CUSTOM_PROVIDER_HARNESS_ROUTES: CustomRoutes = CustomRoutes {
    list: "/v1/admin/providers/custom-harness/list",
    save: "/v1/admin/providers/custom-harness/save",
    delete: "/v1/admin/providers/custom-harness/delete",
    update: "",
    harness_choice: false,
};
/// The custom provider routes of `PROVIDERS_ADMIN_ROUTES`.
pub const CUSTOM_PROVIDER_ADMIN_ROUTES: CustomRoutes = CustomRoutes {
    list: "/v1/admin/providers/custom/list",
    save: "/v1/admin/providers/custom/save",
    delete: "/v1/admin/providers/custom/delete",
    update: "",
    harness_choice: false,
};
/// `DEFAULT_CUSTOM_PROVIDER_HARNESS`.
const DEFAULT_CUSTOM_PROVIDER_HARNESS: &str = "opencode";

pub const PROVIDER_HOST_SIGN_IN_CAPABILITY: &str = "provider-host-sign-in-v1";
pub const PROVIDER_HOST_SIGN_IN_START: &str = "/v1/admin/providers/host-sign-in/start";
pub const PROVIDER_HOST_SIGN_IN_STATUS: &str = "/v1/admin/providers/host-sign-in/status";
pub const PROVIDER_HOST_SIGN_IN_CANCEL: &str = "/v1/admin/providers/host-sign-in/cancel";

pub const PROVIDER_ACCOUNTS_CAPABILITY: &str = "provider-accounts-v1";
pub const PROVIDER_ACCOUNTS_LIST: &str = "/v1/admin/providers/accounts/list";
pub const PROVIDER_ACCOUNTS_USAGE: &str = "/v1/admin/providers/accounts/usage";
pub const PROVIDER_ACCOUNTS_SIGN_IN_START: &str = "/v1/admin/providers/accounts/sign-in/start";
pub const PROVIDER_ACCOUNTS_SIGN_IN_STATUS: &str = "/v1/admin/providers/accounts/sign-in/status";
pub const PROVIDER_ACCOUNTS_SIGN_IN_CANCEL: &str = "/v1/admin/providers/accounts/sign-in/cancel";
pub const PROVIDER_ACCOUNTS_RENAME: &str = "/v1/admin/providers/accounts/rename";
pub const PROVIDER_ACCOUNTS_REMOVE: &str = "/v1/admin/providers/accounts/remove";

pub const PROVIDER_ACCOUNT_MODELS_CAPABILITY: &str = "provider-account-models-v1";
pub const PROVIDER_ACCOUNT_MODELS_LIST: &str = "/v1/admin/providers/accounts/models";
pub const PROVIDER_ACCOUNT_POOL_CAPABILITY: &str = "provider-account-pool-v1";
pub const PROVIDER_ACCOUNT_USE_CAPABILITY: &str = "provider-account-use-v1";
pub const PROVIDER_ACCOUNT_USE_LIST: &str = "/v1/admin/providers/accounts/use";
pub const PROVIDER_ACCOUNT_USE_UPDATE: &str = "/v1/admin/providers/accounts/use/update";
/// The pool routes also take and give the order of the accounts.
pub const PROVIDER_ACCOUNT_ORDER_CAPABILITY: &str = "provider-account-order-v1";
pub const PROVIDER_ACCOUNT_POOL_LIST: &str = "/v1/admin/providers/accounts/pool";
pub const PROVIDER_ACCOUNT_POOL_UPDATE: &str = "/v1/admin/providers/accounts/pool/update";
pub const LIVE_VOICE_ACCOUNT_CAPABILITY: &str = "live-voice-account-v1";
pub const LIVE_VOICE_ACCOUNT_SETTINGS: &str = "/v1/admin/providers/accounts/live-voice";
pub const LIVE_VOICE_ACCOUNT_UPDATE: &str = "/v1/admin/providers/accounts/live-voice/update";
pub const PROVIDER_ACCOUNT_KEYS_CAPABILITY: &str = "provider-account-keys-v1";
pub const PROVIDER_ACCOUNT_KEYS_CONNECT: &str = "/v1/admin/providers/accounts/key/connect";
/// `ACCOUNT_KEY_CONNECT_TIMEOUT_MS`.
const ACCOUNT_KEY_CONNECT_TIMEOUT_MS: u64 = 4 * 60_000;
pub const PROVIDER_ACCOUNT_CODE_CAPABILITY: &str = "provider-account-code-v1";
pub const PROVIDER_ACCOUNT_CODE_START: &str = "/v1/admin/providers/accounts/code/start";
pub const PROVIDER_ACCOUNT_CODE_SUBMIT: &str = "/v1/admin/providers/accounts/code/submit";
pub const PROVIDER_ACCOUNT_CODE_STATUS: &str = "/v1/admin/providers/accounts/code/status";
pub const PROVIDER_ACCOUNT_CODE_CANCEL: &str = "/v1/admin/providers/accounts/code/cancel";

pub const PROVIDER_DEFAULT_CAPABILITY: &str = "provider-default-v1";
pub const PROVIDER_DEFAULT_SETTINGS: &str = "/v1/admin/host/default-provider";
pub const PROVIDER_DEFAULT_UPDATE: &str = "/v1/admin/host/default-provider/update";
pub const PROVIDER_USE_CAPABILITY: &str = "provider-use-v1";
pub const PROVIDER_USE_LIST: &str = "/v1/admin/provider-use/list";
pub const PROVIDER_USE_SET: &str = "/v1/admin/provider-use/set";
pub const PROVIDER_USAGE_RESET_CAPABILITY: &str = "provider-usage-reset-v1";
pub const PROVIDER_USAGE_RESET_LIST: &str = "/v1/admin/providers/usage-reset/list";
pub const PROVIDER_USAGE_RESET_CONSUME: &str = "/v1/admin/providers/usage-reset/consume";
pub const PROVIDER_SIGN_OUT_CAPABILITY: &str = "provider-sign-out-v1";
pub const PROVIDER_SIGN_OUT: &str = "/v1/admin/providers/sign-out";

pub const SIGN_IN_RELAY_CAPABILITY: &str = "sign-in-relay-v1";
pub const SIGN_IN_RELAY_PROVIDER_START: &str = "/v1/admin/sign-in-relay/provider/start";
/// `SIGN_IN_RELAY_PROVIDERS`.
pub const SIGN_IN_RELAY_PROVIDERS: [&str; 4] = ["codex", "claude", "antigravity", "muse"];
pub const PROVIDER_SIGN_IN_RELAY_V2_CAPABILITY: &str = "provider-sign-in-relay-v2";
pub const PROVIDER_SIGN_IN_RELAY_V2_START: &str = "/v1/admin/sign-in-relay/provider/v2/start";
pub const PROVIDER_SIGN_IN_RELAY_V2_PROVIDERS: [&str; 1] = ["devin"];
pub const PROVIDER_ACCOUNT_RELAY_CAPABILITY: &str = "provider-account-relay-v1";
pub const PROVIDER_ACCOUNT_RELAY_START: &str = "/v1/admin/sign-in-relay/provider-account/start";
pub const PROVIDER_ACCOUNT_RELAY_PROVIDERS: [&str; 2] = ["codex", "claude"];
pub const PROVIDER_ACCOUNT_RELAY_V2_CAPABILITY: &str = "provider-account-relay-v2";
pub const PROVIDER_ACCOUNT_RELAY_V2_START: &str = "/v1/admin/sign-in-relay/provider-account/v2/start";
pub const PROVIDER_ACCOUNT_RELAY_V2_PROVIDERS: [&str; 3] = ["codex", "claude", "antigravity"];
pub const HOST_BORROW_CAPABILITY: &str = "host-borrow-v1";
pub const HOST_BORROW_SIGN_IN: &str = "/v1/host/borrow/accounts/sign-in";

/// One relay of a list: `(capability, start route, providers)`.
pub type RelayRoute = (&'static str, &'static str, &'static [&'static str]);

/// `PROVIDER_SIGN_IN_RELAYS`, in the order of the TypeScript list.
pub const PROVIDER_SIGN_IN_RELAYS: [RelayRoute; 2] = [
    (SIGN_IN_RELAY_CAPABILITY, SIGN_IN_RELAY_PROVIDER_START, &SIGN_IN_RELAY_PROVIDERS),
    (PROVIDER_SIGN_IN_RELAY_V2_CAPABILITY, PROVIDER_SIGN_IN_RELAY_V2_START, &PROVIDER_SIGN_IN_RELAY_V2_PROVIDERS),
];

/// `PROVIDER_ACCOUNT_RELAYS`, newest first.
pub const PROVIDER_ACCOUNT_RELAYS: [RelayRoute; 2] = [
    (PROVIDER_ACCOUNT_RELAY_V2_CAPABILITY, PROVIDER_ACCOUNT_RELAY_V2_START, &PROVIDER_ACCOUNT_RELAY_V2_PROVIDERS),
    (PROVIDER_ACCOUNT_RELAY_CAPABILITY, PROVIDER_ACCOUNT_RELAY_START, &PROVIDER_ACCOUNT_RELAY_PROVIDERS),
];

struct Relayed {
    stop: CancellationToken,
    task: Mutex<Option<JoinHandle<()>>>,
    result: Arc<Mutex<Option<Value>>>,
}

/// The relayed sign-ins of the providers of other servers (`relayed` of the TypeScript handlers), with the relay
/// client that they share with the MCP sign-ins.
pub struct Relays {
    client: SignInRelayClient,
    running: Mutex<HashMap<String, Arc<Relayed>>>,
}

impl Relays {
    pub fn new(client: SignInRelayClient) -> Self {
        Self { client, running: Mutex::default() }
    }

    pub fn client(&self) -> &SignInRelayClient {
        &self.client
    }

    fn running(&self) -> std::sync::MutexGuard<'_, HashMap<String, Arc<Relayed>>> {
        self.running.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// `stopRelay(key)`: the relay leaves the list, then it is stopped and its end is awaited.
    pub async fn stop(&self, key: &str) {
        let Some(running) = self.running().remove(key) else { return };
        running.stop.cancel();
        let task = running.task.lock().unwrap_or_else(PoisonError::into_inner).take();
        if let Some(task) = task {
            let _ = task.await;
        }
    }

    /// Stops every relay (the app closes).
    pub async fn stop_all(&self) {
        let keys: Vec<String> = self.running().keys().cloned().collect();
        for key in keys {
            self.stop(&key).await;
        }
    }

    /// `startRelay(serverId, provider, path, body)`.
    pub async fn start(&self, servers: Arc<dyn RemoteServers>, server: &str, provider: &str, path: &'static str, body: Value) {
        let key = relay_key(server, provider);
        self.stop(&key).await;
        while self.running().contains_key(&key) {
            self.stop(&key).await;
        }
        let target = server.to_owned();
        let post: RelayPost = Arc::new(move |path, decode, body| {
            let (servers, target) = (Arc::clone(&servers), target.clone());
            Box::pin(async move { Ok(servers.request_decoded(&target, path, RemoteRequestInit::post(body), decode).await?) })
        });
        let start = post(path, decode_sign_in_relay_flow, body);
        let running = Arc::new(Relayed { stop: CancellationToken::new(), task: Mutex::default(), result: Arc::default() });
        let (client, stop, result, relay) = (self.client.clone(), running.stop.clone(), Arc::clone(&running.result), key.clone());
        let task = tokio::spawn(async move {
            let outcome = client.run(&relay, RelayRemote::new(post, start), None, stop).await;
            *result.lock().unwrap_or_else(PoisonError::into_inner) = Some(relay_ending(outcome));
        });
        *running.task.lock().unwrap_or_else(PoisonError::into_inner) = Some(task);
        self.running().insert(key, running);
    }

    /// `relaySignInStatus`: the page that waits, or how the relay ended.
    pub fn status(&self, server: &str, provider: &str) -> Value {
        let key = relay_key(server, provider);
        let Some(running) = self.running().get(&key).cloned() else {
            return json!({ "page": null, "result": { "error": text("error.mcp.relayEnded") } });
        };
        let result = running.result.lock().unwrap_or_else(PoisonError::into_inner).clone();
        match result {
            Some(result) => json!({ "page": null, "result": result }),
            None => json!({ "page": self.client.page(&key), "result": null }),
        }
    }
}

/// `relayKey(serverId, provider)`.
pub fn relay_key(server: &str, provider: &str) -> String {
    format!("provider\n{server}\n{provider}")
}

/// The first `limit` UTF-16 units of a text (`text.slice(0, limit)`); a pair that the cut splits becomes U+FFFD.
fn js_slice(text: &str, limit: usize) -> String {
    let units: Vec<u16> = text.encode_utf16().take(limit).collect();
    String::from_utf16_lossy(&units)
}

/// `relayEnding(exit)`: the error of the result, or the message of the failure.
fn relay_ending(outcome: Result<Value>) -> Value {
    let error = match outcome {
        Ok(result) => result["error"].as_str().map(|error| js_slice(error, PROVIDER_HOST_SIGN_IN_ERROR_LIMIT)),
        Err(failure) => {
            let message = if failure.message.is_empty() { text("error.mcp.relayEnded") } else { failure.message };
            Some(js_slice(&message, PROVIDER_HOST_SIGN_IN_ERROR_LIMIT))
        }
    };
    json!({ "error": error })
}

/// `providerSignInRelay(provider, supports)`: the start route of the first relay that has the provider and that the
/// server supports.
pub async fn provider_sign_in_relay(servers: &dyn RemoteServers, server: &str, provider: &str) -> Option<&'static str> {
    for (capability, start, providers) in PROVIDER_SIGN_IN_RELAYS {
        if providers.contains(&provider) && servers.supports_capability(server, capability).await {
            return Some(start);
        }
    }
    None
}

/// `providerAccountRelay(supports)`: the newest account relay that the server supports.
pub async fn provider_account_relay(servers: &dyn RemoteServers, server: &str) -> Option<RelayRoute> {
    for relay in PROVIDER_ACCOUNT_RELAYS {
        if servers.supports_capability(server, relay.0).await {
            return Some(relay);
        }
    }
    None
}

struct Remote<'a> {
    servers: Arc<dyn RemoteServers>,
    server: &'a str,
}

impl Remote<'_> {
    async fn supports(&self, capability: &str) -> bool {
        self.servers.supports_capability(self.server, capability).await
    }

    async fn require(&self, capability: &str, refusal: &str) -> Result<()> {
        if self.supports(capability).await { Ok(()) } else { Err(Failure::text(refusal)) }
    }

    async fn post(&self, path: &str, body: Value, decode: Decoder) -> Result<Value> {
        Ok(self.servers.request_decoded(self.server, path, RemoteRequestInit::post(body), decode).await?)
    }

    /// `remote(serverId, path, body, decoder)`: the server must have the provider admin API.
    async fn admin(&self, path: &str, body: Value, decode: Decoder) -> Result<Value> {
        self.require(PROVIDERS_ADMIN_CAPABILITY, "error.provider.localOnly").await?;
        self.post(path, body, decode).await
    }

    /// `remoteChange(serverId, path, body)`: the change, then the server's agent status.
    async fn change(&self, path: &str, body: Value) -> Result<Value> {
        self.admin(path, body, accept_empty).await?;
        self.status().await
    }

    async fn status(&self) -> Result<Value> {
        Ok(read_remote_agent_status(self.servers.as_ref(), self.server).await?)
    }

    /// A request that needs one capability of the server, refused with the text of the TypeScript handler.
    async fn needs(&self, capability: &str, refusal: &str, path: &str, body: Value, decode: Decoder) -> Result<Value> {
        self.require(capability, refusal).await?;
        self.post(path, body, decode).await
    }

    async fn key_routes(&self) -> &'static ProviderRoutes {
        if self.supports(PROVIDERS_V8_CAPABILITY).await {
            return &PROVIDERS_V8_ROUTES;
        }
        if self.supports(PROVIDERS_V5_CAPABILITY).await { &PROVIDERS_V5_ROUTES } else { &PROVIDERS_ADMIN_ROUTES }
    }

    async fn runtime_routes(&self) -> &'static ProviderRoutes {
        for (capability, routes) in [
            (PROVIDERS_V8_CAPABILITY, &PROVIDERS_V8_ROUTES),
            (PROVIDERS_V5_CAPABILITY, &PROVIDERS_V5_ROUTES),
            (PROVIDERS_V4_CAPABILITY, &PROVIDERS_V4_ROUTES),
            (PROVIDERS_RUNTIMES_V2_CAPABILITY, &PROVIDERS_RUNTIMES_V2_ROUTES),
        ] {
            if self.supports(capability).await {
                return routes;
            }
        }
        &PROVIDERS_ADMIN_ROUTES
    }

    async fn sign_in_routes(&self, provider: &str) -> Result<&'static ProviderRoutes> {
        for (capability, routes) in [
            (PROVIDERS_V8_CAPABILITY, &PROVIDERS_V8_ROUTES),
            (PROVIDERS_V4_CAPABILITY, &PROVIDERS_V4_ROUTES),
            (PROVIDERS_SIGN_IN_V3_CAPABILITY, &PROVIDERS_SIGN_IN_V3_ROUTES),
        ] {
            if self.supports(capability).await {
                return Ok(routes);
            }
        }
        if provider != "codex" {
            return Err(Failure::text("error.provider.localOnly"));
        }
        Ok(&PROVIDERS_ADMIN_ROUTES)
    }

    async fn custom_routes(&self) -> &'static CustomRoutes {
        for (capability, routes) in [
            (CUSTOM_PROVIDER_HARNESS_CHOICE_CAPABILITY, &CUSTOM_PROVIDER_HARNESS_CHOICE_ROUTES),
            (CUSTOM_PROVIDER_EDIT_CAPABILITY, &CUSTOM_PROVIDER_EDIT_ROUTES),
            (CUSTOM_PROVIDER_HARNESS_CAPABILITY, &CUSTOM_PROVIDER_HARNESS_ROUTES),
        ] {
            if self.supports(capability).await {
                return routes;
            }
        }
        &CUSTOM_PROVIDER_ADMIN_ROUTES
    }

    /// `remote(serverId, runtimeRoutes(serverId)[route], body, runtimeDecoder(serverId))`.
    async fn runtimes(&self, route: fn(&ProviderRoutes) -> &'static str, body: Value) -> Result<Value> {
        let path = route(self.runtime_routes().await);
        let decode: Decoder = if self.supports(PROVIDERS_V8_CAPABILITY).await {
            decode_provider_runtime_snapshot_v8
        } else {
            decode_provider_runtime_snapshot
        };
        self.admin(path, body, decode).await
    }

    async fn optional(&self, capability: &str, path: &str, decode: Decoder) -> Option<Value> {
        if !self.supports(capability).await {
            return None;
        }
        self.post(path, json!({}), decode).await.ok()
    }

    /// `accounts`: the list, with the models, pools and live voice account of the servers that report them; a
    /// failed optional read leaves its part out.
    async fn accounts(&self) -> Result<Value> {
        self.require(PROVIDER_ACCOUNTS_CAPABILITY, "error.team.providersUnsupported").await?;
        let (list, models, pools, voice, uses) = tokio::join!(
            self.post(PROVIDER_ACCOUNTS_LIST, json!({}), decode_host_provider_accounts),
            self.optional(PROVIDER_ACCOUNT_MODELS_CAPABILITY, PROVIDER_ACCOUNT_MODELS_LIST, decode_host_provider_account_models),
            self.optional(PROVIDER_ACCOUNT_POOL_CAPABILITY, PROVIDER_ACCOUNT_POOL_LIST, decode_host_provider_account_pools),
            self.optional(LIVE_VOICE_ACCOUNT_CAPABILITY, LIVE_VOICE_ACCOUNT_SETTINGS, decode_live_voice_account),
            self.optional(PROVIDER_ACCOUNT_USE_CAPABILITY, PROVIDER_ACCOUNT_USE_LIST, decode_host_provider_account_uses),
        );
        let accounts = list?;
        let mut accounts = match models {
            Some(models) => with_host_provider_account_models(accounts, &models),
            None => accounts,
        };
        if let Value::Object(fields) = &mut accounts {
            if let Some(pools) = pools {
                fields.insert("pools".into(), pools);
            }
            if let Some(voice) = voice {
                fields.insert("liveVoiceAccount".into(), voice);
            }
            if let Some(uses) = uses {
                fields.insert("uses".into(), uses);
            }
        }
        Ok(accounts)
    }
}

fn provider_body(provider: &str) -> Value {
    json!({ "provider": provider })
}

fn connect_body(provider: &str, account: Option<&str>) -> Value {
    json!({ "provider": provider, "accountId": account })
}

fn account_body(provider: &str, account: &str) -> Value {
    json!({ "provider": provider, "accountId": account })
}

/// `{ ...input, harness: input.harness ?? DEFAULT_CUSTOM_PROVIDER_HARNESS }`.
fn with_harness(input: Value) -> Value {
    let mut input = input;
    if let Value::Object(fields) = &mut input
        && !fields.contains_key("harness")
    {
        fields.insert("harness".into(), Value::from(DEFAULT_CUSTOM_PROVIDER_HARNESS));
    }
    input
}

/// The body of `updateCustomProvider` on another server: the models with their id and name only, and no harness.
fn update_body(input: &Value) -> Value {
    let mut body = Map::new();
    for key in ["id", "name", "baseUrl"] {
        body.insert(key.into(), input[key].clone());
    }
    let models = input["models"].as_array().into_iter().flatten().map(|model| json!({ "id": model["id"], "name": model["name"] }));
    body.insert("models".into(), Value::Array(models.collect()));
    for key in ["apiKey", "headers"] {
        if let Some(value) = input.get(key) {
            body.insert(key.into(), value.clone());
        }
    }
    Value::Object(body)
}

/// The `remote` branch of a `providerAdmin` channel for the server `server`.
pub async fn provider_admin(admin: &Arc<ProviderAdmin>, channel: &str, input: Input, server: &str) -> Result<Value> {
    remote_call(admin.services().servers(), admin.relays(), channel, input, server).await
}

async fn remote_call(servers: Arc<dyn RemoteServers>, relays: &Relays, channel: &str, input: Input, server: &str) -> Result<Value> {
    let remote = Remote { servers: Arc::clone(&servers), server };
    let unsupported = "error.team.providersUnsupported";
    let default_refusal = "error.team.providerDefaultUnsupported";
    let use_refusal = "error.team.providerUseUnsupported";
    match (channel, input) {
        ("provider-admin:start-code-login", Input::Provider(provider)) => {
            let routes = remote.sign_in_routes(&provider).await?;
            remote.admin(routes.code_login_start, provider_body(&provider), decode_provider_code_login_start).await
        }
        ("provider-admin:submit-code-login", Input::CodeLogin(provider, code)) => {
            let body = json!({ "provider": provider, "code": code });
            if remote.supports(PROVIDERS_V8_CAPABILITY).await {
                return remote.change(PROVIDERS_V8_ROUTES.code_login_submit, body).await;
            }
            if remote.supports(PROVIDERS_V4_CAPABILITY).await {
                return remote.change(PROVIDERS_V4_ROUTES.code_login_submit, body).await;
            }
            remote.require(PROVIDERS_SIGN_IN_V3_CAPABILITY, "error.provider.localOnly").await?;
            remote.change(PROVIDERS_SIGN_IN_V3_ROUTES.code_login_submit, body).await
        }
        ("provider-admin:cancel-code-login", Input::Provider(provider)) => {
            let routes = remote.sign_in_routes(&provider).await?;
            remote.change(routes.code_login_cancel, provider_body(&provider)).await
        }
        ("provider-admin:start-host-sign-in", Input::Provider(provider)) => {
            remote.require(PROVIDER_HOST_SIGN_IN_CAPABILITY, unsupported).await?;
            remote.admin(PROVIDER_HOST_SIGN_IN_START, provider_body(&provider), accept_empty).await?;
            Ok(Value::Null)
        }
        ("provider-admin:host-sign-in-status", Input::Provider(provider)) => {
            remote.require(PROVIDER_HOST_SIGN_IN_CAPABILITY, unsupported).await?;
            remote.admin(PROVIDER_HOST_SIGN_IN_STATUS, provider_body(&provider), decode_provider_host_sign_in_status).await
        }
        ("provider-admin:cancel-host-sign-in", Input::Provider(provider)) => {
            remote.require(PROVIDER_HOST_SIGN_IN_CAPABILITY, unsupported).await?;
            remote.change(PROVIDER_HOST_SIGN_IN_CANCEL, provider_body(&provider)).await
        }
        ("provider-admin:accounts", Input::None) => remote.accounts().await,
        ("provider-admin:account-usage", Input::None) => {
            let decode = decode_host_provider_account_usage;
            remote.needs(PROVIDER_ACCOUNTS_CAPABILITY, unsupported, PROVIDER_ACCOUNTS_USAGE, json!({}), decode).await
        }
        ("provider-admin:start-account-sign-in", Input::Connect(provider, account)) => {
            let body = connect_body(&provider, account.as_deref());
            remote.needs(PROVIDER_ACCOUNTS_CAPABILITY, unsupported, PROVIDER_ACCOUNTS_SIGN_IN_START, body, accept_empty).await
        }
        ("provider-admin:account-sign-in-status", Input::Provider(provider)) => {
            let (body, decode) = (provider_body(&provider), decode_provider_host_sign_in_status);
            remote.needs(PROVIDER_ACCOUNTS_CAPABILITY, unsupported, PROVIDER_ACCOUNTS_SIGN_IN_STATUS, body, decode).await
        }
        ("provider-admin:cancel-account-sign-in", Input::Provider(provider)) => {
            let body = provider_body(&provider);
            remote.needs(PROVIDER_ACCOUNTS_CAPABILITY, unsupported, PROVIDER_ACCOUNTS_SIGN_IN_CANCEL, body, accept_empty).await
        }
        ("provider-admin:connect-account-key", Input::Body(body)) => {
            remote.require(PROVIDER_ACCOUNT_KEYS_CAPABILITY, unsupported).await?;
            let init = RemoteRequestInit { timeout_ms: Some(ACCOUNT_KEY_CONNECT_TIMEOUT_MS), ..RemoteRequestInit::post(body) };
            Ok(servers.request_decoded(server, PROVIDER_ACCOUNT_KEYS_CONNECT, init, accept_empty).await?)
        }
        ("provider-admin:start-account-code-login", Input::Connect(provider, account)) => {
            let (body, decode) = (connect_body(&provider, account.as_deref()), decode_provider_account_code_login_start);
            remote.needs(PROVIDER_ACCOUNT_CODE_CAPABILITY, unsupported, PROVIDER_ACCOUNT_CODE_START, body, decode).await
        }
        ("provider-admin:submit-account-code-login", Input::AccountCode(provider, account, code)) => {
            let body = json!({ "provider": provider, "accountId": account, "code": code });
            remote.needs(PROVIDER_ACCOUNT_CODE_CAPABILITY, unsupported, PROVIDER_ACCOUNT_CODE_SUBMIT, body, accept_empty).await
        }
        ("provider-admin:account-code-login-status", Input::Account(provider, account)) => {
            let (body, decode) = (account_body(&provider, &account), decode_provider_account_code_login_status);
            remote.needs(PROVIDER_ACCOUNT_CODE_CAPABILITY, unsupported, PROVIDER_ACCOUNT_CODE_STATUS, body, decode).await
        }
        ("provider-admin:cancel-account-code-login", Input::Account(provider, account)) => {
            let body = account_body(&provider, &account);
            remote.needs(PROVIDER_ACCOUNT_CODE_CAPABILITY, unsupported, PROVIDER_ACCOUNT_CODE_CANCEL, body, accept_empty).await
        }
        ("provider-admin:rename-account", Input::Body(body)) => {
            remote.needs(PROVIDER_ACCOUNTS_CAPABILITY, unsupported, PROVIDER_ACCOUNTS_RENAME, body, accept_empty).await
        }
        ("provider-admin:remove-account", Input::Account(provider, account)) => {
            let body = account_body(&provider, &account);
            remote.needs(PROVIDER_ACCOUNTS_CAPABILITY, unsupported, PROVIDER_ACCOUNTS_REMOVE, body, accept_empty).await
        }
        ("provider-admin:set-account-pool", Input::Body(body)) => {
            remote.needs(PROVIDER_ACCOUNT_POOL_CAPABILITY, unsupported, PROVIDER_ACCOUNT_POOL_UPDATE, body, accept_empty).await
        }
        ("provider-admin:use-account", Input::Body(body)) => {
            remote.needs(PROVIDER_ACCOUNT_USE_CAPABILITY, unsupported, PROVIDER_ACCOUNT_USE_UPDATE, body, accept_empty).await
        }
        ("provider-admin:set-live-voice-account", Input::Body(body)) => {
            remote.needs(LIVE_VOICE_ACCOUNT_CAPABILITY, unsupported, LIVE_VOICE_ACCOUNT_UPDATE, body, accept_empty).await
        }
        ("provider-admin:host-default-provider", Input::None) => {
            let decode = decode_host_default_provider_from_host;
            remote.needs(PROVIDER_DEFAULT_CAPABILITY, default_refusal, PROVIDER_DEFAULT_SETTINGS, json!({}), decode).await
        }
        ("provider-admin:set-host-default-provider", Input::Body(input)) => {
            let body = json!({ "provider": input["preferredProvider"], "model": input["preferredModel"] });
            let decode = decode_host_default_provider_from_host;
            remote.needs(PROVIDER_DEFAULT_CAPABILITY, default_refusal, PROVIDER_DEFAULT_UPDATE, body, decode).await
        }
        ("provider-admin:provider-use", Input::None) => {
            remote.needs(PROVIDER_USE_CAPABILITY, use_refusal, PROVIDER_USE_LIST, json!({}), decode_provider_use_from_host).await
        }
        ("provider-admin:set-provider-use", Input::Body(body)) => {
            remote.needs(PROVIDER_USE_CAPABILITY, use_refusal, PROVIDER_USE_SET, body, decode_provider_use_from_host).await
        }
        ("provider-admin:usage-resets", Input::Provider(provider)) => {
            let (body, decode) = (provider_body(&provider), decode_provider_usage_resets_from_host);
            remote.needs(PROVIDER_USAGE_RESET_CAPABILITY, unsupported, PROVIDER_USAGE_RESET_LIST, body, decode).await
        }
        ("provider-admin:reset-usage", Input::Body(body)) => {
            let decode = decode_provider_usage_reset_outcome_from_host;
            remote.needs(PROVIDER_USAGE_RESET_CAPABILITY, unsupported, PROVIDER_USAGE_RESET_CONSUME, body, decode).await
        }
        ("provider-admin:sign-out", Input::Provider(provider)) => {
            let body = provider_body(&provider);
            remote.needs(PROVIDER_SIGN_OUT_CAPABILITY, unsupported, PROVIDER_SIGN_OUT, body, accept_empty).await
        }
        ("provider-admin:start-relay-sign-in", Input::Provider(provider)) => {
            let start = provider_sign_in_relay(servers.as_ref(), server, &provider).await;
            let start = start.ok_or_else(|| Failure::text(unsupported))?;
            relays.start(servers, server, &provider, start, provider_body(&provider)).await;
            Ok(Value::Null)
        }
        ("provider-admin:start-own-account-relay-sign-in", Input::Provider(provider)) => {
            remote.require(HOST_BORROW_CAPABILITY, "error.host.borrowUnsupported").await?;
            relays.start(servers, server, &provider, HOST_BORROW_SIGN_IN, provider_body(&provider)).await;
            Ok(Value::Null)
        }
        ("provider-admin:start-account-relay-sign-in", Input::Connect(provider, account)) => {
            let relay = provider_account_relay(servers.as_ref(), server).await;
            let Some((_, start, _)) = relay.filter(|(_, _, providers)| providers.contains(&provider.as_str())) else {
                return Err(Failure::text(unsupported));
            };
            relays.start(servers, server, &provider, start, connect_body(&provider, account.as_deref())).await;
            Ok(Value::Null)
        }
        ("provider-admin:relay-sign-in-status", Input::Provider(provider)) => Ok(relays.status(server, &provider)),
        ("provider-admin:open-relay-sign-in", Input::Provider(provider)) => {
            relays.client.open(&relay_key(server, &provider)).await?;
            Ok(Value::Null)
        }
        ("provider-admin:paste-relay-sign-in", Input::Paste(provider, address)) => {
            relays.client.paste(&relay_key(server, &provider), &address)?;
            Ok(Value::Null)
        }
        ("provider-admin:cancel-relay-sign-in", Input::Provider(provider)) => {
            relays.stop(&relay_key(server, &provider)).await;
            remote.status().await
        }
        ("provider-admin:get-api-key-state", Input::Provider(provider)) => {
            let routes = remote.key_routes().await;
            let status = remote.admin(routes.api_key_state, provider_body(&provider), decode_provider_api_key_status).await?;
            Ok(json!({ "provider": provider, "status": status }))
        }
        ("provider-admin:set-api-key", Input::ApiKey(provider, key)) => {
            let routes = remote.key_routes().await;
            remote.change(routes.api_key_set, json!({ "provider": provider, "key": key })).await
        }
        ("provider-admin:clear-api-key", Input::Provider(provider)) => {
            let routes = remote.key_routes().await;
            remote.change(routes.api_key_clear, provider_body(&provider)).await
        }
        ("provider-admin:get-runtimes", Input::None) => remote.runtimes(|routes| routes.runtimes_status, json!({})).await,
        ("provider-admin:download-runtime", Input::Provider(provider)) => {
            remote.runtimes(|routes| routes.runtimes_download, provider_body(&provider)).await
        }
        ("provider-admin:cancel-runtime", Input::Provider(provider)) => {
            remote.runtimes(|routes| routes.runtimes_cancel, provider_body(&provider)).await
        }
        ("provider-admin:check-runtime-updates", Input::None) => remote.runtimes(|routes| routes.runtimes_check, json!({})).await,
        ("provider-admin:list-custom-providers", Input::None) => {
            let routes = remote.custom_routes().await;
            remote.admin(routes.list, json!({}), decode_custom_provider_summaries).await
        }
        ("provider-admin:save-custom-provider", Input::Custom(input)) => {
            let routes = remote.custom_routes().await;
            let body = if routes.harness_choice { with_harness(input) } else { input };
            remote.admin(routes.save, body, decode_custom_provider_result).await
        }
        ("provider-admin:update-custom-provider", Input::Custom(input)) => {
            remote.require(CUSTOM_PROVIDER_EDIT_CAPABILITY, "error.provider.localOnly").await?;
            let mut body = update_body(&input);
            if let Some(harness) = input.get("harness")
                && remote.supports(CUSTOM_PROVIDER_HARNESS_CHOICE_CAPABILITY).await
            {
                if let Value::Object(fields) = &mut body {
                    fields.insert("harness".into(), harness.clone());
                }
                return remote.admin(CUSTOM_PROVIDER_HARNESS_CHOICE_ROUTES.update, body, decode_custom_provider_result).await;
            }
            remote.admin(CUSTOM_PROVIDER_EDIT_ROUTES.update, body, decode_custom_provider_result).await
        }
        ("provider-admin:delete-custom-provider", Input::Custom(input)) => {
            let routes = remote.custom_routes().await;
            remote.admin(routes.delete, input, decode_custom_provider_result).await
        }
        _ => Err(Failure::message(format!("No handler registered for '{channel}'"))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::relay::RelayDependencies;
    use async_trait::async_trait;
    use codebot_app_services::ServiceError;

    #[derive(Default)]
    struct FakeServers {
        capabilities: Vec<&'static str>,
        answers: HashMap<&'static str, Value>,
        seen: Mutex<Vec<(String, RemoteRequestInit)>>,
    }

    #[async_trait]
    impl RemoteServers for FakeServers {
        async fn supports_capability(&self, _: &str, capability: &str) -> bool {
            self.capabilities.contains(&capability)
        }

        async fn request(&self, _: &str, path: &str, init: RemoteRequestInit) -> std::result::Result<Value, ServiceError> {
            self.seen.lock().unwrap().push((path.to_owned(), init));
            self.answers.get(path).cloned().ok_or_else(|| ServiceError::new("offline"))
        }
    }

    fn agent_status() -> Value {
        json!({
            "phase": "ready", "cliVersion": null, "auth": { "kind": "unknown" },
            "capabilities": { "chat": "ready", "browser": "ready", "computerUse": "unavailable" },
            "providers": [{ "id": "codex", "state": "available", "version": null, "message": null }],
            "message": null, "fullAccess": true
        })
    }

    fn relays() -> Relays {
        Relays::new(SignInRelayClient::new(RelayDependencies::new(Arc::new(|_| Box::pin(async { Ok(()) })))))
    }

    async fn call(servers: FakeServers, channel: &str, payload: Value) -> (Result<Value>, Vec<(String, RemoteRequestInit)>) {
        let servers = Arc::new(servers);
        let input = crate::handlers::decode_payload(channel, &payload).unwrap();
        let outcome = remote_call(Arc::clone(&servers) as Arc<dyn RemoteServers>, &relays(), channel, input, "s1").await;
        let seen = servers.seen.lock().unwrap().clone();
        (outcome, seen)
    }

    #[tokio::test]
    async fn changes_use_the_newest_route_and_read_the_status() {
        let servers = FakeServers {
            capabilities: vec![PROVIDERS_ADMIN_CAPABILITY, PROVIDERS_V5_CAPABILITY],
            answers: HashMap::from([("/v1/admin/providers/v5/api-key/clear", Value::Null), ("/v1/agents/status", agent_status())]),
            ..FakeServers::default()
        };
        let (outcome, seen) = call(servers, "provider-admin:clear-api-key", json!("claude")).await;
        assert_eq!(outcome.unwrap(), agent_status());
        assert_eq!(seen[0], ("/v1/admin/providers/v5/api-key/clear".to_owned(), RemoteRequestInit::post(json!({ "provider": "claude" }))));
        assert_eq!(seen[1], ("/v1/agents/status".to_owned(), RemoteRequestInit::default()));
    }

    #[tokio::test]
    async fn servers_without_the_route_are_refused_before_a_request() {
        let (outcome, seen) = call(FakeServers::default(), "provider-admin:clear-api-key", json!("claude")).await;
        assert_eq!(outcome.unwrap_err().message, text("error.provider.localOnly"));
        assert!(seen.is_empty());
        let servers = FakeServers { capabilities: vec![PROVIDERS_ADMIN_CAPABILITY], ..FakeServers::default() };
        let (outcome, _) = call(servers, "provider-admin:start-code-login", json!("claude")).await;
        assert_eq!(outcome.unwrap_err().message, text("error.provider.localOnly"));
        let (outcome, _) = call(FakeServers::default(), "provider-admin:provider-use", Value::Null).await;
        assert_eq!(outcome.unwrap_err().message, text("error.team.providerUseUnsupported"));
        let (outcome, _) = call(FakeServers::default(), "provider-admin:start-own-account-relay-sign-in", json!("codex")).await;
        assert_eq!(outcome.unwrap_err().message, text("error.host.borrowUnsupported"));
    }

    #[tokio::test]
    async fn refused_answers_are_unsafe_data() {
        let servers = FakeServers {
            capabilities: vec![PROVIDERS_ADMIN_CAPABILITY],
            answers: HashMap::from([("/v1/admin/providers/api-key/state", json!({ "status": "lost" }))]),
            ..FakeServers::default()
        };
        let (outcome, _) = call(servers, "provider-admin:get-api-key-state", json!("claude")).await;
        let failure = outcome.unwrap_err();
        assert_eq!(failure.reference.as_deref(), Some("code/protocol_error"));
    }

    #[tokio::test]
    async fn accounts_leave_out_the_parts_that_fail() {
        let account = json!({ "id": "default", "label": null, "email": null, "state": "connected", "message": null });
        let servers = FakeServers {
            capabilities: vec![PROVIDER_ACCOUNTS_CAPABILITY, PROVIDER_ACCOUNT_POOL_CAPABILITY, LIVE_VOICE_ACCOUNT_CAPABILITY],
            answers: HashMap::from([
                (PROVIDER_ACCOUNTS_LIST, json!({ "providers": [{ "provider": "codex", "accounts": [account] }], "agents": [] })),
                (LIVE_VOICE_ACCOUNT_SETTINGS, json!({ "accountId": "default" })),
            ]),
            ..FakeServers::default()
        };
        let (outcome, seen) = call(servers, "provider-admin:accounts", Value::Null).await;
        let accounts = outcome.unwrap();
        assert!(accounts.get("pools").is_none());
        assert_eq!(accounts["liveVoiceAccount"], "default");
        assert_eq!(seen.len(), 3);
    }

    #[tokio::test]
    async fn relays_report_how_they_ended() {
        let relays = relays();
        assert_eq!(relays.status("s1", "codex")["result"]["error"], text("error.mcp.relayEnded"));
        let servers = Arc::new(FakeServers {
            capabilities: vec![SIGN_IN_RELAY_CAPABILITY],
            answers: HashMap::from([
                (SIGN_IN_RELAY_PROVIDER_START, json!({ "flowId": "f1" })),
                ("/v1/admin/sign-in-relay/status", json!({ "authorizeUrl": null, "callback": null, "result": { "toolCount": 0, "error": "denied" } })),
            ]),
            ..FakeServers::default()
        });
        let input = Input::Provider("codex".into());
        let dyn_servers = Arc::clone(&servers) as Arc<dyn RemoteServers>;
        remote_call(dyn_servers, &relays, "provider-admin:start-relay-sign-in", input, "s1").await.unwrap();
        let mut status = relays.status("s1", "codex");
        while status["result"].is_null() {
            tokio::task::yield_now().await;
            status = relays.status("s1", "codex");
        }
        assert_eq!(status, json!({ "page": null, "result": { "error": "denied" } }));
        let seen = servers.seen.lock().unwrap().clone();
        assert_eq!(seen[0], (SIGN_IN_RELAY_PROVIDER_START.to_owned(), RemoteRequestInit::post(json!({ "provider": "codex" }))));
        assert_eq!(seen[1].1, RemoteRequestInit::post(json!({ "flowId": "f1" })));
    }

    #[test]
    fn relay_endings_are_cut_to_the_limit() {
        let long = "é".repeat(3000);
        let ended = relay_ending(Ok(json!({ "toolCount": 0, "error": long })));
        assert_eq!(ended["error"].as_str().unwrap().encode_utf16().count(), PROVIDER_HOST_SIGN_IN_ERROR_LIMIT);
        assert_eq!(relay_ending(Ok(json!({ "toolCount": 1, "error": null }))), json!({ "error": null }));
        assert_eq!(relay_ending(Err(Failure::message(""))), json!({ "error": text("error.mcp.relayEnded") }));
    }

    #[test]
    fn custom_bodies_follow_the_routes() {
        assert_eq!(with_harness(json!({ "id": "a" })), json!({ "id": "a", "harness": "opencode" }));
        assert_eq!(with_harness(json!({ "id": "a", "harness": "pi" })), json!({ "id": "a", "harness": "pi" }));
        let input = json!({ "id": "a", "name": "A", "baseUrl": "https://x.test", "models": [{ "id": "m", "name": "M", "maxOutput": 9 }], "harness": "pi" });
        let body = json!({ "id": "a", "name": "A", "baseUrl": "https://x.test", "models": [{ "id": "m", "name": "M" }] });
        assert_eq!(update_body(&input), body);
    }
}
