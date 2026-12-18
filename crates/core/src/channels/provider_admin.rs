//! `providerAdmin` (`IPC_ENDPOINTS.providerAdmin`), owner PROV-ADMIN (agreed with CLIENT). Electron:
//! `src/main/ipc/provider-admin-handlers.ts`. The logic is in `codebot_provider_admin` (`handlers`, `remote`).
//!
//! The one [`ProviderAdmin`] of the app (runtimes, provider keys, custom endpoints, sign-in pages) is made here for
//! the three groups `providerAdmin`, `providerRuntimes` and `customProviders`, and for the other groups that need it
//! ([`provider_admin`]).
//!
//! How to add a channel: `crates/tauri-shell/tools/tauri-ipc.md`, "How to add a channel".
use super::{Context, Group, SECRET_STORAGE_UNAVAILABLE};
use crate::app_prefs::read_setup_state;
use codebot_bridge::protocol::RpcError;
use codebot_bridge::server::Registry;
use codebot_host_admin::fail::Failure as HostFailure;
use codebot_host_admin::ports::{ProviderSecrets, SecretsFailure};
use codebot_provider_admin::admin::{ProviderAdmin, ProviderAdminOptions};
use codebot_provider_admin::credentials::ProviderCredentialStore;
use codebot_provider_admin::handlers::{self, PROVIDER_RUNTIME_EVENT};
use codebot_provider_admin::http::HttpClient;
use codebot_provider_admin::relay::SignInRelayClient;
use std::sync::Arc;

/// `TEARDOWN_ORDER.providerRuntimes` (`src/main/application-services.ts`).
const TEARDOWN_ORDER: f64 = 50.0;

/// Every channel is scoped to a server, and its handler sends a call for another server there itself (`remote`).
pub const GROUP: Group = Group {
    name: "providerAdmin",
    requests: &[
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
    ],
    remote: &[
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
    ],
    events: &[],
    register,
};

/// The provider administration of the app, made once (`context.shared`). The first caller also wires it: the stop
/// step, the provider keys of the host settings, and (in the app, which has a version) the background work of the app
/// start: the tool runtime downloads of a new setup (`setupState.completed`, `readSetupState`), the update checks, the
/// system CLI tracker, the reasoning probe and `provider-runtimes:event`. A core without an app version (the unit
/// tests) starts no background work.
pub fn provider_admin(context: &Context) -> Arc<ProviderAdmin> {
    let admin = context.shared(|context| {
        ProviderAdmin::new(
            ProviderAdminOptions {
                user_data: context.user_data.clone(),
                resources: context.resources.clone(),
                packaged: context.packaged,
                services: context.services.clone(),
                server: false,
                runtime_root: None,
                http: HttpClient::new(None),
            },
            context.cipher(SECRET_STORAGE_UNAVAILABLE),
        )
    });
    if admin.first_wiring() {
        let stopping = Arc::clone(&admin);
        context.on_shutdown(TEARDOWN_ORDER, "the provider runtimes", move || async move { stopping.stop().await });
        super::host_admin::host_admin(context).set_secrets(Arc::new(Secrets(Arc::clone(admin.credentials()))));
        if context.app_version.is_some() {
            let events = context.clone();
            let folder = context.user_data.clone();
            admin.start(
                move || read_setup_state(&folder).is_ok_and(|state| state["completed"] == true),
                move |snapshot| events.emit(PROVIDER_RUNTIME_EVENT, snapshot.clone()),
            );
        }
    }
    admin
}

/// `signInRelayClient`: the one relay client of the app, for the MCP sign-ins of other servers too.
pub fn sign_in_relay(context: &Context) -> SignInRelayClient {
    provider_admin(context).relay_client().clone()
}

fn register(registry: &mut Registry, context: &Context) {
    let admin = provider_admin(context);
    for channel in GROUP.requests {
        let admin = Arc::clone(&admin);
        registry.register(channel, move |call| {
            let admin = Arc::clone(&admin);
            async move { handlers::provider_admin(&admin, channel, &call.params).await.map_err(RpcError::from) }
        });
    }
}

/// The provider credential store as the host settings use it (`Pick<ProviderCredentialStore, "secret" |
/// "setSecrets">`).
struct Secrets(Arc<ProviderCredentialStore>);

impl ProviderSecrets for Secrets {
    fn installed(&self) -> bool {
        true
    }

    fn secret(&self, name: &str) -> Option<String> {
        self.0.secret(name).ok().flatten()
    }

    fn set_secrets(&self, changes: &[(String, Option<String>)]) -> Result<(), SecretsFailure> {
        self.0.set_secrets(changes).map_err(|failure| {
            if failure.reference.as_deref() == Some("error/CredentialFileTooLarge") {
                return SecretsFailure::TooLarge;
            }
            SecretsFailure::Failed(match failure.reference {
                Some(reference) => HostFailure::with_reference(failure.message, reference),
                None => HostFailure::text(failure.message),
            })
        })
    }
}
