//! `events` (`IPC_ENDPOINTS.events`), owner SRV2. Electron: `src/main/ipc/events-handlers.ts` over
//! `src/main/host-events-service.ts`; the Rust host events are `codebot_host::events` (`crates/host`).
//!
//! `register` makes the host events of the app (`codebot_host::events::EventsApp`) with the host of the `host` group
//! (`host::app_host`), the webhook routes of the app database, the app's secret cipher, and the account's principal;
//! hangs them on the agent events, the account and the host (as Electron's `index.ts`); and stops them at the
//! shutdown (`TEARDOWN_ORDER.hostEvents`, 85.5). The channels are scoped: `"local"` is this host, any other server
//! is asked through the shared remote servers (`GROUP.remote`).
//!
//! How to add a channel: `crates/tauri-shell/tools/tauri-ipc.md`, "How to add a channel".
use super::{Context, Group, SECRET_STORAGE_UNAVAILABLE};
use async_trait::async_trait;
use serde_json::Value;
use codebot_bridge::server::{Call, Registry};
use codebot_host::error::HostError;
use codebot_host::events::ports::{DbWebhookRoutes, SecretCipher, WorkflowWebhooks};
use codebot_host::events::{EventsApp, EventsParts, account_principal, server_principal};
use codebot_services::Cipher;
use codebot_services::secret_cipher::AppCipher;
use std::sync::{Arc, Mutex, PoisonError};

pub const GROUP: Group = Group {
    name: "events",
    requests: &[
        "events:get-status",
        "events:list-routines",
        "events:save-routine",
        "events:delete-routine",
        "events:test-routine",
        "events:rotate-secret",
        "events:set-secret",
        "events:give-secret-to-agent",
        "events:send-test-event",
        "events:list-activity",
        "events:list-routine-runs",
    ],
    remote: &[
        "events:get-status",
        "events:list-routines",
        "events:save-routine",
        "events:delete-routine",
        "events:test-routine",
        "events:rotate-secret",
        "events:set-secret",
        "events:give-secret-to-agent",
        "events:send-test-event",
        "events:list-activity",
        "events:list-routine-runs",
    ],
    events: &[],
    register,
};

/// `TEARDOWN_ORDER.hostEvents` of `src/main/application-services.ts`.
const TEARDOWN_ORDER: f64 = 85.5;

/// The app's secret cipher (`safeStorageCipher("error.app.secretStorageUnavailable")`).
struct AppSecretCipher(Mutex<AppCipher>);

impl SecretCipher for AppSecretCipher {
    fn encrypt(&self, plain: &str) -> Result<Vec<u8>, HostError> {
        let cipher = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        cipher.encrypt(plain).map_err(|error| HostError::plain(error.message))
    }

    fn decrypt(&self, sealed: &[u8]) -> Result<String, HostError> {
        let cipher = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        cipher.decrypt(sealed).map_err(|error| HostError::plain(error.message))
    }

    /// `registerSecretValue(secret)` (RP-017): the webhook signing secrets are hidden in every log line.
    fn register_secret(&self, secret: &str) {
        codebot_runtime::redaction::register_secret_value(secret, false);
    }
}

/// `HostWorkflowWebhooks`: a verified request of a webhook starts its workflow.
struct HostWorkflows(Context);

#[async_trait]
impl WorkflowWebhooks for HostWorkflows {
    async fn receive(&self, delivery: Value) -> Result<Value, HostError> {
        let workflows = super::workflows::shared(&self.0);
        workflows.receive_webhook(&delivery).await.map_err(|failure| HostError::plain(failure.message))
    }

    fn changed(&self, workflow_id: &str) {
        super::workflows::shared(&self.0).changed(workflow_id, None);
    }
}

/// The host events of the app, made once.
pub(super) struct AppEvents(pub(super) Arc<EventsApp>);

pub(super) fn app_events(context: &Context) -> Arc<EventsApp> {
    let shared = context.shared(|context| {
        let host = super::host::app_host(context);
        let events = EventsApp::new(EventsParts {
            services: context.services.clone(),
            host: Arc::clone(&host.service),
            routes: Arc::new(DbWebhookRoutes::new(Arc::clone(&context.db))),
            cipher: Arc::new(AppSecretCipher(Mutex::new(context.cipher(SECRET_STORAGE_UNAVAILABLE)))),
            ingress: super::messaging::webhook_ingress(context),
            workflows: Some(Arc::new(HostWorkflows(context.clone()))),
            principal: match context.local_server_child {
                Some(_) => server_principal(&context.services),
                None => account_principal(&context.services),
            },
        });
        events.bind();
        host.attach_events(Arc::clone(&events));
        let stopping = Arc::clone(&events);
        context.on_shutdown(TEARDOWN_ORDER, "the event service", move || async move { stopping.shutdown() });
        AppEvents(events)
    });
    Arc::clone(&shared.0)
}

fn register(registry: &mut Registry, context: &Context) {
    let events = app_events(context);
    let services = context.services.clone();
    for channel in GROUP.requests {
        let service = Arc::clone(&events.service);
        let services = services.clone();
        registry.register(channel, move |call: Call| {
            let service = Arc::clone(&service);
            let services = services.clone();
            async move {
                codebot_host::events::rpc::handle(&service, &services, &call.method, &call.params)
                    .await
                    .map_err(|error| error.to_rpc())
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_requests_are_those_of_the_host_crate_and_all_route_to_other_servers() {
        assert_eq!(GROUP.requests, codebot_host::events::rpc::REQUESTS);
        assert_eq!(GROUP.remote, GROUP.requests);
    }
}
