//! `messaging` (`IPC_ENDPOINTS.messaging`), owner MSG3 (WhatsApp channels: MSG-B). Electron:
//! `src/main/ipc/messaging-handlers.ts` over `MessagingService` (`src/backend/messaging/messaging-service.ts`).
//!
//! One `codebot_messaging_app::MessagingApp` per app ([`app`]), on the app's database, the core's messaging and
//! WhatsApp hosts, the shared services and the app's secret cipher. It starts with the group (Electron's
//! `createMessagingServices` starts it at launch) and stops at `TEARDOWN_ORDER.messaging` (85); its relay socket closes
//! at `TEARDOWN_ORDER.signalIngress` (86). The `host-*` channels route another server themselves (`GROUP.remote`).
//!
//! The relay socket is the app's one signal ingress: the host events take its webhook part with [`webhook_ingress`].
//!
//! Only an app without a TypeScript main process (the Tauri shell) registers the channel groups (a core with a data
//! folder); the sidecar of the Electron app never starts this service, so the TypeScript `MessagingService` and this
//! one never run side by side.
//!
//! How to add a channel: `crates/tauri-shell/tools/tauri-ipc.md`, "How to add a channel".
use super::{Context, Group, SECRET_STORAGE_UNAVAILABLE};
use codebot_bridge::server::Registry;
use codebot_host::events::ports::{WebhookDelivery, WebhookHandler, WebhookIngress};
use codebot_messaging::ingress::Ingress;
use codebot_messaging::relay::ingress::{RelayIngress, WebhookDelivery as RelayWebhookDelivery};
use codebot_messaging::service::engine::PostOutcome;
use codebot_messaging::types::{MessageTarget, Platform};
use codebot_messaging_app::github::GitHubToken;
use codebot_messaging_app::{MessagingApp, MessagingAppConfig, RELAY_TEARDOWN_ORDER, TEARDOWN_ORDER};
use codebot_workflow_app::routine_results::Posted;
use codebot_workflow_app::routine_results::links::Outbound;
use codebot_workflow_app::workflows::WorkflowMessaging;
use serde_json::Value;
use std::sync::Arc;
use std::time::Duration;

pub const GROUP: Group = Group {
    name: "messaging",
    requests: &[
        "messaging:get-slack-overview",
        "messaging:connect-slack-workspace",
        "messaging:disconnect-slack-workspace",
        "messaging:reconnect-slack-workspace",
        "messaging:set-slack-enabled",
        "messaging:add-slack-orchestrator",
        "messaging:get-discord-overview",
        "messaging:connect-discord-guild",
        "messaging:disconnect-discord-guild",
        "messaging:reconnect-discord-guild",
        "messaging:set-discord-enabled",
        "messaging:add-discord-orchestrator",
        "messaging:get-discord-access",
        "messaging:list-discord-roles",
        "messaging:set-discord-access",
        "messaging:get-telegram-overview",
        "messaging:connect-telegram-chat",
        "messaging:disconnect-telegram-chat",
        "messaging:reconnect-telegram-chat",
        "messaging:set-telegram-enabled",
        "messaging:add-telegram-orchestrator",
        "messaging:get-direct-mode",
        "messaging:probe-direct",
        "messaging:connect-direct",
        "messaging:host-overview",
        "messaging:host-connect",
        "messaging:host-disconnect",
        "messaging:host-reconnect",
        "messaging:host-set-enabled",
        "messaging:host-add-orchestrator",
        "messaging:host-get-discord-access",
        "messaging:host-list-discord-roles",
        "messaging:host-set-discord-access",
        "messaging:get-whatsapp-overview",
        "messaging:start-whatsapp-link",
        "messaging:get-whatsapp-link-state",
        "messaging:cancel-whatsapp-link",
        "messaging:disconnect-whatsapp-number",
        "messaging:reconnect-whatsapp-number",
        "messaging:set-whatsapp-enabled",
        "messaging:add-whatsapp-orchestrator",
        "messaging:list-whatsapp-groups",
        "messaging:add-whatsapp-sender",
        "messaging:remove-whatsapp-sender",
        "messaging:answer-whatsapp-request",
        "messaging:set-whatsapp-own-number",
        "messaging:set-whatsapp-working-message",
        "messaging:set-whatsapp-status-reactions",
        "messaging:set-whatsapp-sender-read-only",
        "messaging:host-get-whatsapp-overview",
        "messaging:host-start-whatsapp-link",
        "messaging:host-get-whatsapp-link-state",
        "messaging:host-cancel-whatsapp-link",
        "messaging:host-disconnect-whatsapp-number",
        "messaging:host-reconnect-whatsapp-number",
        "messaging:host-set-whatsapp-enabled",
        "messaging:host-add-whatsapp-orchestrator",
        "messaging:host-list-whatsapp-groups",
        "messaging:host-add-whatsapp-sender",
        "messaging:host-remove-whatsapp-sender",
        "messaging:host-answer-whatsapp-request",
        "messaging:host-set-whatsapp-own-number",
        "messaging:host-set-whatsapp-working-message",
        "messaging:host-set-whatsapp-status-reactions",
        "messaging:host-set-whatsapp-sender-read-only",
    ],
    remote: &[
        "messaging:host-overview",
        "messaging:host-connect",
        "messaging:host-disconnect",
        "messaging:host-reconnect",
        "messaging:host-set-enabled",
        "messaging:host-add-orchestrator",
        "messaging:host-get-discord-access",
        "messaging:host-list-discord-roles",
        "messaging:host-set-discord-access",
        "messaging:host-get-whatsapp-overview",
        "messaging:host-start-whatsapp-link",
        "messaging:host-get-whatsapp-link-state",
        "messaging:host-cancel-whatsapp-link",
        "messaging:host-disconnect-whatsapp-number",
        "messaging:host-reconnect-whatsapp-number",
        "messaging:host-set-whatsapp-enabled",
        "messaging:host-add-whatsapp-orchestrator",
        "messaging:host-list-whatsapp-groups",
        "messaging:host-add-whatsapp-sender",
        "messaging:host-remove-whatsapp-sender",
        "messaging:host-answer-whatsapp-request",
        "messaging:host-set-whatsapp-own-number",
        "messaging:host-set-whatsapp-working-message",
        "messaging:host-set-whatsapp-status-reactions",
        "messaging:host-set-whatsapp-sender-read-only",
    ],
    events: &[],
    register,
};

/// `TEARDOWN_ORDER.hostEvents`: the webhook and GitHub relays stop there.
const HOST_EVENTS_TEARDOWN_ORDER: f64 = 85.5;

/// The computer woke up: the relay socket and every connection open again (Electron's `resume` listener).
pub const RESUME: &str = "messaging:connections.resume";

/// The key of the shared instance.
struct AppMessaging(Arc<MessagingApp>);

/// The one messaging service of the app (for this group and any other that needs it: the agent's messaging threads
/// read and post through `MessagingApp::engine()`, the host events take the relay socket).
pub fn app(context: &Context) -> Arc<MessagingApp> {
    let shared = context.shared(|context| {
        let app = MessagingApp::new(MessagingAppConfig {
            user_data: context.user_data.clone(),
            services: context.services.clone(),
            db: Arc::clone(&context.db),
            host: Arc::clone(&context.core.messaging),
            whatsapp: Some(Arc::clone(&context.core.whatsapp)),
            cipher: Arc::new(context.cipher(SECRET_STORAGE_UNAVAILABLE)),
        });
        let stopping = Arc::clone(&app);
        context.on_shutdown(TEARDOWN_ORDER, "messaging", move || async move { stopping.stop().await });
        let closing = Arc::clone(&app);
        context.on_shutdown(RELAY_TEARDOWN_ORDER, "the signal ingress", move || async move { closing.dispose_relay() });
        // `githubToken: () => githubConnector.accessToken()`.
        let connectors = context.clone();
        let token: GitHubToken = Arc::new(move || {
            let connectors = super::vault::connectors(&connectors);
            let token: std::pin::Pin<Box<dyn Future<Output = Result<Option<String>, String>> + Send>> =
                Box::pin(async move { Ok(connectors.github().access_token().await) });
            token
        });
        app.github_relay().set_token(Some(token));
        // `githubRelay.stop()` in the teardown step of the host events.
        let github = Arc::clone(app.github_relay());
        context.on_shutdown(HOST_EVENTS_TEARDOWN_ORDER, "the GitHub relay", move || async move { github.stop() });
        AppMessaging(app)
    });
    Arc::clone(&shared.0)
}

fn register(registry: &mut Registry, context: &Context) {
    let app = app(context);
    codebot_messaging_app::register(registry, &app);
    let woken = Arc::clone(&app);
    registry.register(RESUME, move |_| {
        let app = Arc::clone(&woken);
        async move {
            app.resume();
            Ok(Value::Null)
        }
    });
    // Stage "messaging" of `agent:delete` (`agent-removal.ts`): the agent's conversations go, the orchestrator role is
    // given back when a later stage fails.
    super::agent::host(context).lifecycle().set_messaging(Arc::new(AgentRemoval(Arc::clone(&app))));
    // The agents' messaging and Marketplace tools read and post through the running service.
    codebot_agent_host::tools::messaging::set_app_messaging(
        &super::agent::host(context),
        Some(Arc::new(AgentToolsMessaging {
            app: Arc::clone(&app),
            context: context.clone(),
            catalog: std::sync::OnceLock::new(),
        })),
    );
    super::workflows::shared(context).set_messaging(Arc::new(WorkflowChats(Arc::clone(&app))));
    // Electron's `createMessagingServices` starts the service at launch.
    if let Ok(runtime) = tokio::runtime::Handle::try_current() {
        // The routine results post through the running messaging (`messagingThreads.setOutbound(...)`).
        super::routine_results::results(context)
            .links
            .set_outbound(Some(Arc::new(RoutineOutbound { app: Arc::clone(&app), runtime: runtime.clone() })));
        runtime.spawn(async move { app.start().await });
    }
}

/// The agent host's messaging port of the agent removal, over the app (`codebot_messaging_app::agent_removal`).
struct AgentRemoval(Arc<MessagingApp>);

impl codebot_agent_host::lifecycle::removal::AgentMessaging for AgentRemoval {
    fn thread_ids_for_agent(&self, agent_id: &str) -> Vec<String> {
        self.0.agent_thread_ids(agent_id)
    }

    fn delete_for_agent(&self, agent_id: &str) -> Result<Vec<String>, String> {
        self.0.delete_agent(agent_id).map_err(|error| error.message)
    }

    fn restore_orchestrator(&self, agent_id: &str, connections: &[String]) -> Result<(), String> {
        self.0.restore_orchestrator(agent_id, connections);
        Ok(())
    }
}

/// The running messaging service as the agents' tools use it (`setOutbound` and `setHistorySource` of
/// messaging-service.ts, `githubConnected` and `passwordManagerConnected` of the router's options).
struct AgentToolsMessaging {
    app: Arc<MessagingApp>,
    context: Context,
    /// `catalogPluginServers`, read once.
    catalog: std::sync::OnceLock<Vec<codebot_catalog::plugins::CatalogPluginServer>>,
}

/// The folder of the plugin catalog: `<resources>/plugin-catalog` (Electron's `process.resourcesPath`), or the
/// repository's `resources/plugin-catalog` in a development run.
pub(super) fn plugin_catalog_root(context: &Context) -> Option<std::path::PathBuf> {
    let bundled = context.resources.as_ref().map(|resources| resources.join("plugin-catalog"));
    let development = (!context.packaged)
        .then(|| std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../resources/plugin-catalog"));
    bundled.into_iter().chain(development).find(|root| root.join("catalog.json").is_file())
}

type ToolFuture<T> = codebot_agent_host::providers::BoxFuture<T>;

impl codebot_agent_host::tools::messaging::AppMessaging for AgentToolsMessaging {
    fn keys_unreadable(&self, connection_id: &str) -> bool {
        self.app.keys_unreadable(connection_id)
    }

    fn places(&self, connection_id: &str) -> ToolFuture<Value> {
        let (app, connection_id) = (Arc::clone(&self.app), connection_id.to_owned());
        Box::pin(async move { app.engine().places(&connection_id).await })
    }

    fn history(&self, connection_id: &str, place_id: &str, limit: u64, filter: Value) -> ToolFuture<Value> {
        let (app, connection_id, place_id) = (Arc::clone(&self.app), connection_id.to_owned(), place_id.to_owned());
        Box::pin(async move {
            let filter: codebot_messaging::types::HistoryFilter = match serde_json::from_value(filter) {
                Ok(filter) => filter,
                Err(error) => return serde_json::json!({ "error": error.to_string() }),
            };
            app.engine().history(&connection_id, &place_id, limit as usize, &filter).await
        })
    }

    fn post(
        &self,
        connection_id: &str,
        place_id: &str,
        reply_to: Option<&str>,
        markdown: &str,
        files: Vec<Value>,
        embeds: Vec<Value>,
    ) -> ToolFuture<Value> {
        let app = Arc::clone(&self.app);
        let connection_id = connection_id.to_owned();
        let target = MessageTarget { platform_channel_id: place_id.to_owned(), reply_thread_id: reply_to.map(str::to_owned) };
        let markdown = markdown.to_owned();
        Box::pin(async move {
            let failed = |error: String| serde_json::json!({ "error": error, "failure": "unknown" });
            let files: Vec<codebot_messaging::types::AnswerFile> = match serde_json::from_value(Value::Array(files)) {
                Ok(files) => files,
                Err(error) => return failed(error.to_string()),
            };
            let embeds: Vec<codebot_messaging::discord::api::DiscordEmbed> = match serde_json::from_value(Value::Array(embeds)) {
                Ok(embeds) => embeds,
                Err(error) => return failed(error.to_string()),
            };
            match app.engine().post(&connection_id, &target, &markdown, &files, embeds).await {
                Ok(outcome) => serde_json::to_value(outcome).unwrap_or(Value::Null),
                Err(error) => failed(error.to_string()),
            }
        })
    }

    fn recent_messages(&self, link: Value, scope: &str, limit: u64, filter: Value) -> ToolFuture<Result<Option<Value>, String>> {
        let app = Arc::clone(&self.app);
        let scope = scope.to_owned();
        Box::pin(async move {
            let text = |error: serde_json::Error| error.to_string();
            let link: codebot_messaging::store::Link = serde_json::from_value(link).map_err(text)?;
            let scope: codebot_messaging::service::engine::HistoryScope =
                serde_json::from_value(Value::String(scope)).map_err(text)?;
            let filter: codebot_messaging::types::HistoryFilter = serde_json::from_value(filter).map_err(text)?;
            let history =
                app.engine().recent_messages(&link, scope, limit as usize, &filter).await.map_err(|error| error.to_string())?;
            Ok((!history.is_null()).then_some(history))
        })
    }

    fn prompt_context(&self, link: Value, origin: Value) -> ToolFuture<Result<Value, String>> {
        let app = Arc::clone(&self.app);
        Box::pin(async move {
            let link: codebot_messaging::store::Link = serde_json::from_value(link).map_err(|error| error.to_string())?;
            let origin: codebot_messaging::service::ports::Origin =
                serde_json::from_value(origin).map_err(|error| error.to_string())?;
            app.engine().prompt_context(&link, &origin).await.map_err(|error| error.to_string())
        })
    }

    fn posts_as_owner(&self, connection_id: &str, platform_channel_id: &str) -> bool {
        self.app.posts_as_owner(connection_id, platform_channel_id)
    }

    fn mention(&self, mention: Value) -> ToolFuture<String> {
        let workflows = super::workflows::shared(&self.context);
        Box::pin(async move {
            workflows.receive_mention(&mention).await.map(str::to_owned).unwrap_or_else(|error| {
                tracing::warn!(error = %error.message, "A chat app message could not reach the workflows.");
                "none".to_owned()
            })
        })
    }

    fn github_connected(&self) -> bool {
        super::vault::connectors(&self.context).github().mcp_server().is_some()
    }

    fn password_manager_connected(&self, manager: &str) -> bool {
        let connectors = super::vault::connectors(&self.context);
        match manager {
            "onepassword" => connectors.onepassword().connected(),
            "bitwarden" => connectors.bitwarden().connected(),
            _ => connectors.password_managers().list().as_array().is_some_and(|list| {
                list.iter().any(|status| status["manager"] == manager && status["state"] == "connected")
            }),
        }
    }

    fn catalog_plugin_servers(&self) -> Vec<codebot_catalog::plugins::CatalogPluginServer> {
        self.catalog
            .get_or_init(|| {
                plugin_catalog_root(&self.context)
                    .map(|root| codebot_catalog::plugins::load_catalog_plugin_servers(&root))
                    .unwrap_or_default()
            })
            .clone()
    }
}

struct WorkflowChats(Arc<MessagingApp>);

impl WorkflowChats {
    fn on(&self, connection_id: &str, platform: Option<Platform>) -> bool {
        self.0
            .connection(connection_id)
            .is_some_and(|record| record.enabled && platform.is_none_or(|platform| record.platform == platform))
    }

    async fn send(&self, platform: Platform, connection_id: &str, send: &Value) -> Value {
        if !self.on(connection_id, Some(platform)) {
            return failure("gone");
        }
        let sent = match serde_json::from_value(send.clone()) {
            Ok(send) => self.0.engine().send(platform, connection_id, send).await.map_err(|error| error.to_string()),
            Err(error) => Err(error.to_string()),
        };
        sent.unwrap_or_else(|error| {
            tracing::warn!(%error, "A workflow output could not be sent to the chat app.");
            failure("unknown")
        })
    }
}

fn failure(reason: &str) -> Value {
    serde_json::json!({ "failure": reason })
}

#[async_trait::async_trait]
impl WorkflowMessaging for WorkflowChats {
    fn connection_on(&self, connection_id: &str) -> bool {
        self.on(connection_id, None)
    }

    async fn post(&self, connection_id: &str, place_id: &str, markdown: &str) -> Value {
        if !self.connection_on(connection_id) {
            return failure("gone");
        }
        let target = MessageTarget { platform_channel_id: place_id.to_owned(), reply_thread_id: None };
        match self.0.engine().post(connection_id, &target, markdown, &[], Vec::new()).await {
            Ok(PostOutcome::Posted { .. }) => serde_json::json!({ "posted": true }),
            Ok(PostOutcome::Failed { failure: reason, .. }) => failure(&reason),
            Err(error) => {
                tracing::warn!(%error, "A workflow output could not be posted.");
                failure("unknown")
            }
        }
    }

    async fn discord_send(&self, connection_id: &str, send: &Value) -> Value {
        self.send(Platform::Discord, connection_id, send).await
    }

    async fn telegram_send(&self, connection_id: &str, send: &Value) -> Value {
        self.send(Platform::Telegram, connection_id, send).await
    }

    async fn slack_send(&self, connection_id: &str, send: &Value) -> Value {
        self.send(Platform::Slack, connection_id, send).await
    }
}

/// `HISTORY_TIMEOUT_MS` of `messaging-threads.ts`: the time limit of a place list.
const PLACES_TIMEOUT: Duration = Duration::from_secs(15);

/// `MessagingThreads.destinationOptions` and `.deliver` for the routine results, over the running loop's outbound.
/// The routine results call it from blocking threads (their `ResultLinks` are synchronous).
struct RoutineOutbound {
    app: Arc<MessagingApp>,
    runtime: tokio::runtime::Handle,
}

impl Outbound for RoutineOutbound {
    fn places(&self, connection_id: &str) -> Result<Vec<(String, String)>, String> {
        let engine = self.app.engine();
        let answer = self
            .runtime
            .block_on(async { tokio::time::timeout(PLACES_TIMEOUT, engine.places(connection_id)).await })
            .map_err(|_| codebot_messaging::service::texts::NOT_RUNNING.to_owned())?;
        if let Some(error) = answer.get("error") {
            return Err(error.as_str().unwrap_or_default().to_owned());
        }
        Ok(answer
            .get("places")
            .and_then(Value::as_array)
            .map(|places| {
                places
                    .iter()
                    .map(|place| {
                        let text = |key: &str| place.get(key).and_then(Value::as_str).unwrap_or_default().to_owned();
                        (text("id"), text("name"))
                    })
                    .collect()
            })
            .unwrap_or_default())
    }

    fn post(&self, connection_id: &str, place_id: &str, markdown: &str) -> Posted {
        let target = MessageTarget { platform_channel_id: place_id.to_owned(), reply_thread_id: None };
        let engine = self.app.engine();
        match self.runtime.block_on(engine.post(connection_id, &target, markdown, &[], Vec::new())) {
            Ok(PostOutcome::Posted { .. }) => Posted::Posted,
            Ok(PostOutcome::Failed { failure, .. }) => Posted::Failed(failure),
            Err(error) => {
                tracing::warn!(%error, "A routine result could not be posted.");
                Posted::Failed("unknown".to_owned())
            }
        }
    }
}

/// The webhook part of the app's relay socket, for the host events (the `signalIngress` of `WebhookRelay` and of
/// `signalIngress.handleWebhooks` in `application-services.ts`).
pub fn webhook_ingress(context: &Context) -> Arc<dyn WebhookIngress> {
    Arc::new(RelayWebhooks(app(context).relay_ingress().clone()))
}

/// [`WebhookIngress`] over the relay socket.
struct RelayWebhooks(RelayIngress);

impl WebhookIngress for RelayWebhooks {
    fn webhook_ready(&self) -> bool {
        self.0.webhook_ready()
    }

    fn acquire_webhooks(&self) -> Box<dyn FnOnce() + Send> {
        let release = self.0.acquire_webhooks();
        Box::new(move || drop(release))
    }

    fn reconnect(&self) {
        self.0.reconnect();
    }

    fn handle_webhooks(&self, handler: Option<WebhookHandler>) {
        self.0.handle_webhooks(handler.map(|handler| {
            Arc::new(move |delivery: RelayWebhookDelivery| {
                handler(WebhookDelivery {
                    route_id: delivery.route_id,
                    delivery_id: delivery.delivery_id,
                    timestamp: delivery.timestamp,
                    signature: delivery.signature,
                    body: delivery.body,
                    format: delivery.format,
                })
            }) as codebot_messaging::relay::ingress::WebhookHandler
        }));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use codebot_bridge::server::{ServerConfig, serve};
    use serde_json::json;
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

    /// The app's launch calls of the messaging pages, through the core's registry over the app's real database (a
    /// new data folder): every overview answers an empty list, direct mode is on, and the core stops.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn the_launch_calls_answer_over_the_app_database() {
        crate::channels::use_test_keys(None);
        let data = tempfile::tempdir().unwrap();
        let config = crate::ServicesConfig::with_shared_folders(vec![]).with_user_data(data.path().to_path_buf());
        let services = crate::Services::register_with(config);
        let background = services.background.clone();
        let (client, server_side) = tokio::io::duplex(1 << 16);
        let (read, write) = tokio::io::split(server_side);
        let cancel = tokio_util::sync::CancellationToken::new();
        tokio::spawn(serve(BufReader::new(read), write, services.registry, ServerConfig::default(), cancel));
        let (client_read, mut client_write) = tokio::io::split(client);
        let mut lines = BufReader::new(client_read).lines();
        let calls = [
            "messaging:get-slack-overview",
            "messaging:get-discord-overview",
            "messaging:get-telegram-overview",
            "messaging:get-whatsapp-overview",
            "messaging:get-direct-mode",
            RESUME,
        ];
        let mut answers = Vec::new();
        for (id, method) in calls.iter().enumerate() {
            let request = json!({ "id": id, "method": method, "params": null });
            client_write.write_all(format!("{request}\n").as_bytes()).await.unwrap();
            let answer = loop {
                let line = tokio::time::timeout(Duration::from_secs(10), lines.next_line())
                    .await
                    .unwrap_or_else(|_| panic!("{method} answers within 10 s"))
                    .unwrap()
                    .unwrap();
                let message: Value = serde_json::from_str(&line).unwrap();
                if message["id"] == json!(id) {
                    break message;
                }
            };
            answers.push(answer);
        }
        tokio::time::timeout(Duration::from_secs(15), background.shutdown()).await.expect("the background stops");
        for answer in &answers[..3] {
            assert_eq!(answer["result"], json!({ "connections": [] }), "{answer}");
        }
        assert!(answers[3].get("result").is_some(), "{}", answers[3]);
        assert_eq!(answers[4]["result"], json!({ "available": true }), "{}", answers[4]);
        assert_eq!(answers[5]["result"], Value::Null, "{}", answers[5]);
        assert!(answers[5].get("error").is_none(), "{}", answers[5]);
    }

    #[test]
    fn the_channels_are_those_of_the_messaging_app_crate() {
        assert_eq!(GROUP.requests, codebot_messaging_app::renderer_methods().as_slice());
        assert_eq!(GROUP.remote, codebot_messaging_app::remote_methods().as_slice());
    }
}
