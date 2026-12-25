//! The host events: `host-events-api.ts`, `host-events-service.ts` ([`service`]), `host-events-runtime.ts`
//! ([`runtime`]), `webhook-relay.ts` ([`relay`]), the event channels of `events-handlers.ts` ([`rpc`], with the
//! remote branch in [`remote`]), and the wiring of `application-services.ts` and `index.ts` ([`EventsApp`]).
pub mod ports;
pub mod relay;
pub mod remote;
pub mod rpc;
pub mod runtime;
pub mod service;

use std::collections::HashSet;
use std::sync::{Arc, Mutex, PoisonError};

use codebot_app_services::AppServices;
use serde_json::Value;

use self::ports::{SecretCipher, WebhookIngress, WebhookRoutes, WorkflowWebhooks};
use self::relay::WebhookRelay;
use self::runtime::HostEventsRuntime;
use self::service::{EventsConfig, HostEventsService, PrincipalSource};
use crate::service::HostService;

/// `webhookPrincipal()` of `application-services.ts` in the desktop app: the signed-in user's id.
pub fn account_principal(services: &AppServices) -> PrincipalSource {
    let services = services.clone();
    Arc::new(move || {
        let services = services.clone();
        Box::pin(async move {
            let state = services.account().get_state().await.ok()?;
            if state.get("status").and_then(Value::as_str) != Some("signed_in") {
                return None;
            }
            state.get("user").and_then(|user| user.get("id")).and_then(Value::as_str).map(str::to_string)
        })
    })
}

/// `webhookPrincipal()` in a server on this computer: it has no signed-in user, its machine token stands for the account.
pub fn server_principal(services: &AppServices) -> PrincipalSource {
    let services = services.clone();
    Arc::new(move || {
        let services = services.clone();
        Box::pin(async move {
            let server_id = services.host().team_server_id().await?;
            services.account().host_site_credential(&server_id).await.map(|_| server_id)
        })
    })
}

/// What the app gives the host events.
pub struct EventsParts {
    pub services: AppServices,
    pub host: Arc<HostService>,
    pub routes: Arc<dyn WebhookRoutes>,
    pub cipher: Arc<dyn SecretCipher>,
    pub ingress: Arc<dyn WebhookIngress>,
    pub workflows: Option<Arc<dyn WorkflowWebhooks>>,
    pub principal: PrincipalSource,
}

/// The host events of the app: the service, its runtime and its relay, hung on the agent events (routine changes),
/// the account (the webhook principal) and the host (a new identity), as Electron's main process hangs them.
pub struct EventsApp {
    pub service: Arc<HostEventsService>,
    pub runtime: Arc<HostEventsRuntime>,
    relay: Arc<WebhookRelay>,
    services: AppServices,
    principal: PrincipalSource,
    /// `webhookPrincipalId` of `index.ts`.
    known_principal: Mutex<Option<String>>,
    /// `webhookAgentIds` of `index.ts`.
    agent_ids: Mutex<HashSet<String>>,
    /// `webhookHostId` of `index.ts`.
    host_id: Mutex<Option<String>>,
}

impl EventsApp {
    pub fn new(parts: EventsParts) -> Arc<Self> {
        let relay = Arc::new(WebhookRelay::new(parts.services.clone(), parts.host.clone(), parts.ingress.clone()));
        let service = HostEventsService::new(EventsConfig {
            services: parts.services.clone(),
            routes: parts.routes,
            cipher: parts.cipher,
            relay: relay.clone(),
            principal: parts.principal.clone(),
            initial_principal: None,
            workflows: parts.workflows,
            on_delivery: None,
        });
        let runtime = HostEventsRuntime::new(Arc::clone(&service));
        let handler_service = Arc::clone(&service);
        parts.ingress.handle_webhooks(Some(Arc::new(move |delivery| {
            let service = Arc::clone(&handler_service);
            Box::pin(async move { service.receive(&delivery).await.unwrap_or(503) })
        })));
        let host_id = parts.host.store().lock().identity().map(|identity| identity.server_id);
        Arc::new(Self {
            service,
            runtime,
            relay,
            services: parts.services,
            principal: parts.principal,
            known_principal: Mutex::new(None),
            agent_ids: Mutex::new(HashSet::new()),
            host_id: Mutex::new(host_id),
        })
    }

    /// The start: the principal of the account, the first sync of every route, and the listeners of `index.ts`.
    /// The listeners do their synchronous part at once, in the order of the events (as Electron's listeners do), and
    /// spawn only the parts that wait, on the runtime of the start (a hub can publish from any thread).
    pub fn bind(self: &Arc<Self>) {
        let runtime = tokio::runtime::Handle::current();
        let this = Arc::clone(self);
        let spawner = runtime.clone();
        self.services
            .agent_events()
            .subscribe(move |name, args| {
                if name == "event" {
                    let event = args.get(0).cloned().unwrap_or(Value::Null);
                    this.routine_event(&event, &spawner);
                }
            })
            .keep();
        let this = Arc::clone(self);
        let spawner = runtime.clone();
        self.services
            .account_events()
            .subscribe(move |name, _| {
                if name == "changed" {
                    let this = Arc::clone(&this);
                    spawner.spawn(async move { this.refresh_principal().await });
                }
            })
            .keep();
        let this = Arc::clone(self);
        let spawner = runtime.clone();
        self.services
            .host_events()
            .subscribe(move |name, args| {
                if name == "changed" {
                    let status = args.get(0).cloned().unwrap_or(Value::Null);
                    this.host_changed(&status, &spawner);
                }
            })
            .keep();
        let this = Arc::clone(self);
        runtime.spawn(async move {
            let agents = this.services.agents().list_agents().await.unwrap_or_default();
            *this.agent_ids.lock().unwrap_or_else(PoisonError::into_inner) = service::agent_ids(&Value::Array(agents));
            let principal = (this.principal)().await;
            *this.known_principal.lock().unwrap_or_else(PoisonError::into_inner) = principal.clone();
            this.runtime.set_account_principal(principal);
            this.runtime.start();
        });
    }

    /// `onRoutineEvent(event)` of `index.ts`.
    fn routine_event(self: &Arc<Self>, event: &Value, spawner: &tokio::runtime::Handle) {
        match event.get("type").and_then(Value::as_str).unwrap_or_default() {
            "routines-changed" | "channel-routines-changed" | "workflows-changed" => self.runtime.sync_routes(false),
            "agents-changed" => {
                let next = service::agent_ids(&event["agents"]);
                let previous =
                    std::mem::replace(&mut *self.agent_ids.lock().unwrap_or_else(PoisonError::into_inner), next.clone());
                if previous.iter().any(|id| !next.contains(id)) {
                    self.runtime.sync_routes(false);
                }
            }
            "channels-changed" => {
                let owner = serde_json::json!({ "kind": "channel", "id": event["channelId"] });
                let this = Arc::clone(self);
                spawner.spawn(async move {
                    if !this.service.owner_exists(&owner).await {
                        this.runtime.sync_routes(false);
                    }
                });
            }
            _ => {}
        }
    }

    /// `refreshWebhookRoutes()` of `index.ts`: a new principal syncs every route.
    async fn refresh_principal(&self) {
        let principal = (self.principal)().await;
        {
            let mut known = self.known_principal.lock().unwrap_or_else(PoisonError::into_inner);
            if *known == principal {
                return;
            }
            *known = principal.clone();
        }
        let signed_in = principal.is_some();
        self.runtime.set_account_principal(principal);
        if signed_in {
            self.runtime.sync_routes(true);
        }
    }

    /// `onHostChanged(status)` of `index.ts`: a new host identity syncs every route.
    fn host_changed(self: &Arc<Self>, status: &Value, spawner: &tokio::runtime::Handle) {
        let server_id = status.get("serverId").and_then(Value::as_str).map(str::to_string);
        let changed = {
            let mut known = self.host_id.lock().unwrap_or_else(PoisonError::into_inner);
            let changed = *known != server_id;
            known.clone_from(&server_id);
            changed
        };
        if changed && server_id.is_some() {
            let this = Arc::clone(self);
            spawner.spawn(async move {
                if (this.principal)().await.is_some() {
                    this.runtime.sync_routes(true);
                }
            });
        }
    }

    /// The local server child after its host credential changed: `eventsRuntime.setAccountPrincipal(
    /// webhookPrincipal())`, then, when `sync_all`, `eventsRuntime.syncRoutes({ all: true })`.
    pub async fn refresh_webhook_principal(&self, sync_all: bool) {
        let principal = (self.principal)().await;
        *self.known_principal.lock().unwrap_or_else(PoisonError::into_inner) = principal.clone();
        self.runtime.set_account_principal(principal);
        if sync_all {
            self.runtime.sync_routes(true);
        }
    }

    /// `signalIngress.reconnect()`.
    pub fn reconnect_signal_ingress(&self) {
        self.relay.reconnect_ingress();
    }

    /// The stop (`TEARDOWN_ORDER.hostEvents`): the relay lets the webhook route go, the runtime stops.
    pub fn shutdown(&self) {
        self.relay.stop();
        self.runtime.stop();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use codebot_app_services::{CentralAuth, HostService as SharedHost, HostSiteCredential};

    #[derive(Default)]
    struct Fake(Mutex<Option<String>>);

    #[async_trait::async_trait]
    impl SharedHost for Fake {
        async fn team_server_id(&self) -> Option<String> {
            Some("server-1".to_string())
        }
    }

    #[async_trait::async_trait]
    impl CentralAuth for Fake {
        async fn host_site_credential(&self, host_id: &str) -> Option<HostSiteCredential> {
            let machine_token = self.0.lock().unwrap().clone()?;
            Some(HostSiteCredential { host_id: host_id.to_string(), machine_token })
        }

        async fn use_host_credential(&self, _host_id: &str, machine_token: Option<String>) {
            *self.0.lock().unwrap() = machine_token;
        }
    }

    #[tokio::test]
    async fn a_server_on_this_computer_has_an_account_while_it_has_a_machine_token() {
        let services = AppServices::default();
        let fake = Arc::new(Fake::default());
        services.install_host(Arc::clone(&fake) as Arc<dyn SharedHost>);
        services.install_account(Arc::clone(&fake) as Arc<dyn CentralAuth>);
        let principal = server_principal(&services);
        assert_eq!(principal().await, None);
        services.account().use_host_credential("server-1", Some("token".into())).await;
        assert_eq!(principal().await.as_deref(), Some("server-1"));
        assert_eq!(account_principal(&services)().await, None);
        services.account().use_host_credential("server-1", None).await;
        assert_eq!(principal().await, None);
    }
}
