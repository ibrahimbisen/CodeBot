//! [`AgentService`] of `codebot-app-services` on [`AgentHost`]: the agent service as the other channel groups use it.
//!
//! The core installs the host with `services.install_agents(host.clone())` when it makes the host. A method that is not
//! here keeps the trait's default (the answer of a not-ready Electron app). An owner adds a method when its part of the
//! host has it: one forwarding call to the module's own function, which keeps the TypeScript name, input and result.
//! Owners of the methods: `69bec9a41:docs/rust-migration/status/agent-host.md` ("AgentService methods").
use crate::error::AgentError;
use crate::host::AgentHost;
use async_trait::async_trait;
use codebot_app_services::{AgentService, ServiceError};
use serde_json::{Value, json};
use std::collections::HashSet;
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};

impl From<AgentError> for ServiceError {
    /// The text and the reference of the Electron error. The tagged name is not part of a service error: the dependent
    /// shows the error of its own channel.
    fn from(error: AgentError) -> Self {
        Self { message: error.message, reference: error.reference }
    }
}

const BACKGROUND_WORK_LOG_INTERVAL: Duration = Duration::from_secs(60 * 60);

fn note_background_work(agents: &HashSet<String>) {
    static LOGGED_AT: Mutex<Option<Instant>> = Mutex::new(None);
    let mut logged_at = LOGGED_AT.lock().unwrap_or_else(PoisonError::into_inner);
    if logged_at.is_some_and(|at| at.elapsed() < BACKGROUND_WORK_LOG_INTERVAL) {
        return;
    }
    *logged_at = Some(Instant::now());
    let mut agents: Vec<&str> = agents.iter().map(String::as_str).collect();
    agents.sort_unstable();
    tracing::info!(agents = %agents.join(","), "Background work of these agents makes a restart wait.");
}

#[async_trait]
impl AgentService for AgentHost {
    /// The service's `this.emit("event", event, memberId?)`: [`AgentHost::emit_event`] (stages, service listeners,
    /// renderer). False when the host is gone or no renderer got the event.
    fn emit_event(&self, event: Value, member_id: Option<&str>) -> bool {
        self.arc().is_some_and(|host| host.emit_event(event, member_id))
    }

    // ---------- turns (RT-WIRE3) ----------

    fn instructions_saving(&self, agent_id: &str, text: &str) -> Box<dyn FnOnce(bool) + Send> {
        self.instructions().saving(agent_id, text)
    }

    async fn read_turn_step_details(&self, agent_id: &str, turn_id: &str) -> Result<Value, ServiceError> {
        Ok(self.step_details().read_turn(agent_id, turn_id).map_err(ServiceError::new)?)
    }

    // ---------- slash commands (CLIENT `slashCommands`) ----------

    /// `listSlashCommands(input)` ([`crate::slash_commands::list`]).
    async fn list_slash_commands(&self, input: Value) -> Result<Value, ServiceError> {
        Ok(on_agent_thread(self, move |host| async move { crate::slash_commands::list(&host, &input).await }).await?)
    }

    async fn list_resumable_sessions(&self, agent_id: &str) -> Result<Value, ServiceError> {
        let agent_id = agent_id.to_string();
        Ok(on_agent_thread(self, move |host| async move { crate::slash_sessions::list(&host, &agent_id).await }).await?)
    }

    async fn resume_agent_session(&self, input: Value) -> Result<Value, ServiceError> {
        Ok(on_agent_thread(self, move |host| async move { crate::slash_sessions::resume(&host, &input).await }).await?)
    }

    // ---------- storage and exports (STORAGE: `maintenance:export-*`, `storage:*`) ----------

    /// `readConversation(agentId)` (`ConversationReader.read`).
    async fn read_conversation(&self, agent_id: &str) -> Result<Value, ServiceError> {
        let agent_id = agent_id.to_owned();
        Ok(on_agent_thread(self, move |host| async move { crate::conversation::read(&host, &agent_id) }).await?)
    }

    /// `listQueue(agentId)` (`mailboxSync.queueSnapshot`).
    async fn list_queue(&self, agent_id: &str) -> Result<Value, ServiceError> {
        let agent_id = agent_id.to_owned();
        Ok(on_agent_thread(self, move |host| async move { Ok(crate::mailbox::channels::list_queue(&host, &agent_id)) }).await?)
    }

    /// The mailbox's `listExportAttachments()`.
    async fn list_export_attachments(&self) -> Result<Vec<Value>, ServiceError> {
        Ok(on_agent_thread(self, move |host| async move {
            Ok(host.mailbox().list_export_attachments(crate::mailbox::Io::Spawn).await)
        })
        .await?)
    }

    /// The mailbox's `listStoredFiles()`.
    async fn list_stored_files(&self) -> Result<Vec<Value>, ServiceError> {
        Ok(on_agent_thread(self, move |host| async move { Ok(host.mailbox().with(|m| m.list_stored_files())) }).await?)
    }

    /// The mailbox's `deleteStoredFile(fileId)`.
    async fn delete_stored_file(&self, file_id: &str) -> Result<(), ServiceError> {
        let file_id = file_id.to_owned();
        Ok(on_agent_thread(self, move |host| async move { host.mailbox().delete_stored_file(&file_id, crate::mailbox::Io::Spawn).await })
            .await?)
    }

    /// The `channelFiles(channelId)` source of the storage scan: the files of the channel's messages, `None` for a
    /// channel that does not exist.
    async fn storage_channel_files(&self, channel_id: &str) -> Result<Option<Vec<Value>>, ServiceError> {
        let channel_id = channel_id.to_owned();
        Ok(on_agent_thread(self, move |host| async move { crate::storage_files::channel_files(&host, &channel_id) }).await?)
    }

    /// The `workflowFiles()` source of the storage scan (`workflowFileOwners`).
    async fn storage_workflow_files(&self) -> Result<Vec<Value>, ServiceError> {
        Ok(on_agent_thread(self, move |host| async move { crate::storage_files::workflow_files(&host) }).await?)
    }

    /// `listMemories(agentId)` (`AgentMemories.list`): the agent's memories, refused for an unknown agent.
    async fn list_memories(&self, agent_id: &str) -> Result<Vec<Value>, ServiceError> {
        let agent_id = agent_id.to_owned();
        Ok(on_agent_thread(self, move |host| async move {
            let list = host
                .memories()
                .with(&host, |memories| memories.list(&agent_id))
                .map_err(|error| AgentError::new(error.message))?;
            list.iter().map(|memory| serde_json::to_value(memory).map_err(|error| AgentError::new(error.to_string()))).collect()
        })
        .await?)
    }

    // ---------- memories, channels and settings of the transfer and the import ([`crate::transfer_parts`]) ----------

    async fn memory_limit(&self) -> Result<u32, ServiceError> {
        let limit = on_agent_thread(self, |host| async move { Ok(crate::transfer_parts::memory_limit(&host)) }).await?;
        Ok(u32::try_from(limit).unwrap_or(u32::MAX))
    }

    async fn create_memory(&self, input: Value) -> Result<Value, ServiceError> {
        Ok(on_agent_thread(self, move |host| async move { crate::transfer_parts::create_memory(&host, &input) }).await?)
    }

    async fn initialize_memory_selection(&self, agent_id: &str) -> Result<(), ServiceError> {
        let agent_id = agent_id.to_owned();
        Ok(on_agent_thread(self, move |host| async move {
            crate::transfer_parts::initialize_memory_selection(&host, &agent_id)
        })
        .await?)
    }

    async fn get_memory_selection(&self, agent_id: &str) -> Result<Value, ServiceError> {
        let agent_id = agent_id.to_owned();
        Ok(on_agent_thread(self, move |host| async move { crate::transfer_parts::memory_selection(&host, &agent_id) })
            .await?)
    }

    async fn set_memory_inclusion(&self, input: Value) -> Result<Value, ServiceError> {
        Ok(on_agent_thread(self, move |host| async move { crate::transfer_parts::set_memory_inclusion(&host, &input) })
            .await?)
    }

    async fn list_channel_memories(&self, channel_id: &str) -> Result<Vec<Value>, ServiceError> {
        let channel_id = channel_id.to_owned();
        Ok(on_agent_thread(self, move |host| async move {
            crate::transfer_parts::list_channel_memories(&host, &channel_id)
        })
        .await?)
    }

    async fn create_channel_memory(&self, input: Value) -> Result<Value, ServiceError> {
        Ok(on_agent_thread(self, move |host| async move { crate::transfer_parts::create_channel_memory(&host, &input) })
            .await?)
    }

    async fn resolve_channel_image(&self, channel_id: &str) -> Option<Value> {
        let channel_id = channel_id.to_owned();
        on_agent_thread(self, move |host| async move { Ok(crate::transfer_parts::resolve_channel_image(&host, &channel_id)) })
            .await
            .ok()
            .flatten()
    }

    async fn set_channel_image(
        &self,
        channel_id: &str,
        image: Option<codebot_app_services::AvatarImage>,
    ) -> Result<Value, ServiceError> {
        let channel_id = channel_id.to_owned();
        let image = image.map(|image| crate::lifecycle::inputs::AvatarImage { mime_type: image.mime_type, bytes: image.bytes });
        Ok(on_agent_thread(self, move |host| async move {
            crate::channels::images::set_image(&host, &channel_id, image).await
        })
        .await?)
    }

    /// `channels.command(command, actor)` of the agent service (the actor is the caller's, as `channelActor()`).
    async fn channel_command(&self, command: Value, actor: Value) -> Result<Value, ServiceError> {
        let command = crate::channels::apply::parse_command(&command)?;
        Ok(on_agent_thread(self, move |host| async move { crate::channels::apply::command(&host, command, actor).await })
            .await?)
    }

    async fn delete_channel(&self, channel_id: &str) -> Result<(), ServiceError> {
        let channel_id = channel_id.to_owned();
        Ok(on_agent_thread(self, move |host| async move {
            crate::channels::delete::delete_channel(&host, &channel_id).await
        })
        .await?)
    }

    /// `routineFlowRuntime.canvas(agentId).links`.
    async fn routine_flow_links(&self, agent_id: &str) -> Result<Vec<Value>, ServiceError> {
        let agent_id = agent_id.to_owned();
        Ok(on_agent_thread(self, move |host| async move { crate::transfer_parts::routine_flow_links(&host, &agent_id) })
            .await?)
    }

    async fn connect_routine_flow(&self, input: Value) -> Result<Value, ServiceError> {
        Ok(on_agent_thread(self, move |host| async move { crate::tools::routine_flows::connect_link(&host, &input) }).await?)
    }

    async fn routine_flow_positions(&self, agent_id: &str) -> Result<Vec<Value>, ServiceError> {
        let agent_id = agent_id.to_owned();
        Ok(on_agent_thread(self, move |host| async move { crate::tools::routine_flows::positions(&host, &agent_id) }).await?)
    }

    async fn save_routine_flow_position(&self, input: Value) -> Result<(), ServiceError> {
        Ok(on_agent_thread(self, move |host| async move { crate::tools::routine_flows::save_position(&host, &input) }).await?)
    }

    async fn read_transfer_history(&self, agent_id: &str) -> Result<Vec<Value>, ServiceError> {
        let agent_id = agent_id.to_owned();
        Ok(on_agent_thread(self, move |host| async move { crate::transfer_parts::read_transfer_history(&host, &agent_id) })
            .await?)
    }

    async fn resolve_transfer_file(&self, attachment_id: &str) -> Result<Option<Value>, ServiceError> {
        let attachment_id = attachment_id.to_owned();
        Ok(on_agent_thread(self, move |host| async move {
            crate::transfer_parts::resolve_transfer_file(&host, &attachment_id).await
        })
        .await?)
    }

    async fn import_transfer_history(&self, input: Value, reader_id: &str) -> Result<(), ServiceError> {
        let reader_id = reader_id.to_owned();
        Ok(on_agent_thread(self, move |host| async move {
            crate::transfer_parts::import_transfer_history(&host, &input, &reader_id).await
        })
        .await?)
    }

    async fn import_routine_runs(&self, agent_id: &str, routine_id: &str, runs: Vec<Value>) -> Result<Vec<String>, ServiceError> {
        let (agent_id, routine_id) = (agent_id.to_owned(), routine_id.to_owned());
        Ok(on_agent_thread(self, move |host| async move {
            crate::transfer_parts::import_routine_runs(&host, "agent", &agent_id, &routine_id, runs)
        })
        .await?)
    }

    async fn import_channel_routine_runs(
        &self,
        channel_id: &str,
        routine_id: &str,
        runs: Vec<Value>,
    ) -> Result<Vec<String>, ServiceError> {
        let (channel_id, routine_id) = (channel_id.to_owned(), routine_id.to_owned());
        Ok(on_agent_thread(self, move |host| async move {
            crate::transfer_parts::import_routine_runs(&host, "channel", &channel_id, &routine_id, runs)
        })
        .await?)
    }

    /// `(getStatus().providers ?? []).filter(available and not off).map(id)`.
    async fn signed_in_providers(&self) -> Result<Vec<String>, ServiceError> {
        Ok(crate::transfer_parts::signed_in_providers(&self.get_status().await?))
    }

    /// `providerUse.off()`.
    async fn providers_off(&self) -> Result<Vec<String>, ServiceError> {
        Ok(on_agent_thread(self, |host| async move { Ok(host.providers().providers_off()) }).await?)
    }

    /// `sidebarLayout.getSnapshot()`.
    async fn sidebar_layout(&self) -> Result<Value, ServiceError> {
        Ok(on_agent_thread(self, |host| async move { crate::admin::sidebar_layout_snapshot(&host) }).await?)
    }

    /// `sidebarLayout.mutate(action, service.sidebarChatIds())`.
    async fn mutate_sidebar_layout(&self, action: Value) -> Result<Value, ServiceError> {
        let action = crate::admin::inputs::parse_sidebar_folder_action(&action)?;
        Ok(on_agent_thread(self, move |host| async move { crate::admin::mutate_sidebar_layout(&host, &action) }).await?)
    }

    /// `agentAdmin.setAgentHidden(input)`.
    async fn set_agent_hidden(&self, input: Value) -> Result<Value, ServiceError> {
        let input = crate::admin::inputs::parse_set_agent_hidden(&input)?;
        Ok(on_agent_thread(self, move |host| async move { crate::admin::set_agent_hidden(&host, &input) }).await?)
    }

    /// `customProviderChanges.list()`.
    async fn custom_providers(&self) -> Result<Vec<Value>, ServiceError> {
        self.providers().context().custom_provider_summaries().ok_or_else(ServiceError::not_ready)
    }

    /// `customAgentChanges.list()`.
    async fn custom_agents(&self) -> Result<Vec<Value>, ServiceError> {
        self.providers().context().custom_agent_summaries().ok_or_else(ServiceError::not_ready)
    }

    // ---------- the webhook signing secrets in the agent's API keys (`hostAgentWebhookKeys`) ----------

    async fn save_agent_webhook_key(&self, agent_id: &str, name: &str, value: &str) -> Result<(), ServiceError> {
        let (agent_id, name, value) = (agent_id.to_owned(), name.to_owned(), value.to_owned());
        Ok(on_agent_thread(self, move |host| async move {
            crate::tools::api_keys::save(&host, &agent_id, &name, &value).map(drop).map_err(AgentError::new)
        })
        .await?)
    }

    async fn has_agent_webhook_key(&self, agent_id: &str, name: &str) -> Result<bool, ServiceError> {
        let (agent_id, name) = (agent_id.to_owned(), name.to_owned());
        Ok(on_agent_thread(self, move |host| async move { Ok(crate::tools::api_keys::has(&host, &agent_id, &name)) })
            .await?)
    }

    async fn remove_agent_webhook_key(&self, agent_id: &str, name: &str) -> Result<(), ServiceError> {
        let (agent_id, name) = (agent_id.to_owned(), name.to_owned());
        Ok(on_agent_thread(self, move |host| async move {
            crate::tools::api_keys::remove(&host, &agent_id, &name).map(drop).map_err(AgentError::new)
        })
        .await?)
    }

    /// `getProviderAccountUsage()` (`#providers.accountUsage()`), the same read as `providerAccountUsage()`.
    async fn get_provider_account_usage(&self) -> Result<Value, ServiceError> {
        Ok(crate::providers::service::provider_account_usage(self).await?)
    }

    // ---------- start (BOOT) ----------

    /// `setPreferredProvider(provider, model)`: `#providers.setPreferredProvider(provider, #initialized, model)`.
    /// A start that is still running counts as not initialized (the TypeScript flag turns true when it ends).
    async fn set_preferred_provider(&self, provider: &str, model: Option<&str>) -> Result<(), ServiceError> {
        let initialized = self.initialization().try_lock().map(|started| *started).unwrap_or(false);
        self.providers().set_preferred_provider(provider, initialized, model.map(str::to_owned)).await;
        Ok(())
    }

    /// `initializeAgent()` (`agentInitialization.start()`): starts the service once, on the agent thread.
    async fn initialize_agent(&self) -> Result<(), ServiceError> {
        on_agent_thread(self, |host| async move { crate::startup::start(&host).await }).await?;
        Ok(())
    }

    // ---------- agents (AGENT-STORE, `crate::lifecycle::service`) ----------

    async fn list_agents(&self) -> Result<Vec<Value>, ServiceError> {
        Ok(crate::lifecycle::service::list_agents(self).await?)
    }

    async fn list_hidden_agents(&self) -> Result<Value, ServiceError> {
        Ok(crate::lifecycle::service::list_hidden_agents(self).await?)
    }

    async fn update_agent(
        &self,
        input: Value,
        initiating_agent_id: Option<&str>,
        queue_while_busy: bool,
    ) -> Result<Value, ServiceError> {
        Ok(crate::lifecycle::service::update_agent(self, input, initiating_agent_id, queue_while_busy).await?)
    }

    async fn delete_agent(&self, agent_id: &str) -> Result<(), ServiceError> {
        Ok(crate::lifecycle::service::delete_agent(self, agent_id).await?)
    }

    async fn shared_root(&self) -> Result<std::path::PathBuf, ServiceError> {
        Ok(crate::lifecycle::service::shared_root(self).await?)
    }

    async fn notify_agents_changed(&self) {
        crate::lifecycle::service::notify_agents_changed(self).await;
    }

    /// `notifyCrmChanged()`: `{ type: "crm-changed" }` to the windows and the service listeners (RP-009). The CRM calls
    /// it from its own threads; the event goes out on the agent thread, in order.
    fn notify_crm_changed(&self) {
        if let Some(host) = self.arc() {
            host.spawn(|host| async move {
                host.emit(json!({ "type": "crm-changed" }));
            });
        }
    }

    fn agents_loaded(&self) -> bool {
        crate::lifecycle::service::agents_loaded(self)
    }

    async fn adopt_conversation_reads(&self, source_member_id: &str, target_member_id: &str) -> Result<(), ServiceError> {
        Ok(crate::lifecycle::service::adopt_conversation_reads(self, source_member_id, target_member_id).await?)
    }

    async fn set_avatar(&self, agent_id: &str, image: Option<codebot_app_services::AvatarImage>) -> Result<Value, ServiceError> {
        let image = image.map(|image| (image.mime_type, image.bytes));
        Ok(crate::lifecycle::service::set_avatar(self, agent_id, image).await?)
    }

    async fn resolve_avatar(&self, agent_id: &str) -> Option<Value> {
        // The app of this computer also shows the agents that other people brought into its chats.
        if crate::channels::visiting::is_visiting(agent_id) {
            return crate::channels::visiting::local_picture(&self.arc()?, agent_id).await;
        }
        crate::lifecycle::service::resolve_avatar(self, agent_id).await
    }

    /// `createAgentProfile(input)` ([`crate::lifecycle::create::create_agent_profile`], AGENT-STORE): an object input.
    async fn create_agent_profile(&self, input: Value) -> Result<Value, ServiceError> {
        let Value::Object(input) = input else { return Err(AgentError::invalid("Invalid agent request.").into()) };
        Ok(on_agent_thread(self, move |host| async move {
            crate::lifecycle::create::create_agent_profile(&host, &input).await.map(Value::Object)
        })
        .await?)
    }

    /// `getUsage(agentId?)` (`agent:get-usage`): an unknown agent fails with `error.team.agentNotFound`, as TS's
    /// `find usage agent` step does. The read is `ProviderRuntime.usage` ([`crate::providers::runtime`]): the limits
    /// of every provider, or of the agent's provider, model and account.
    async fn get_usage(&self, agent_id: Option<&str>) -> Result<Value, ServiceError> {
        let mut scope = None;
        if let Some(agent_id) = agent_id.filter(|id| !id.is_empty()) {
            let store = self.store()?;
            let Some(agent) = store.get(agent_id) else { return Err(AgentError::text("error.team.agentNotFound").into()) };
            let text = |key: &str| agent.get(key).and_then(Value::as_str).filter(|value| !value.is_empty()).map(str::to_string);
            scope = Some(crate::providers::runtime::UsageScope {
                provider: text("provider").unwrap_or_default(),
                model: text("model").unwrap_or_default(),
                account_id: text("providerAccountId"),
            });
        }
        Ok(on_agent_thread(self, move |host| async move {
            host.providers().usage(scope, None).await.map_err(AgentError::from)
        })
        .await?)
    }

    /// `createProjectAgent(input)` ([`crate::lifecycle::create::create_project_agent`], BOOT): an object input.
    async fn create_project_agent(&self, input: Value) -> Result<Value, ServiceError> {
        let Value::Object(input) = input else { return Err(AgentError::invalid("Invalid agent request.").into()) };
        Ok(on_agent_thread(self, move |host| async move {
            crate::lifecycle::create::create_project_agent(&host, &input).await.map(Value::Object)
        })
        .await?)
    }

    /// `agentProjectChanged(agentIds)` ([`crate::engine_routes::workspace::agent_project_changed`]): the threads unload,
    /// and an agent whose working folder changed starts its next turn in a new session there.
    async fn agent_project_changed(&self, agent_ids: Vec<String>) -> Result<(), ServiceError> {
        Ok(on_agent_thread(self, move |host| async move {
            crate::engine_routes::workspace::agent_project_changed(&host, &agent_ids)
        })
        .await?)
    }

    async fn set_marketplace_source(&self, agent_id: &str, source: Value) -> Result<Value, ServiceError> {
        Ok(crate::lifecycle::service::set_marketplace_source(self, agent_id, source).await?)
    }

    // ---------- workspace files (AGENT-ATTN, `crate::workspace_files`) ----------

    async fn list_local_workspace_directory(&self, agent_id: &str, path: &str) -> Result<Value, ServiceError> {
        Ok(crate::workspace_files::local_workspace_directory(self, agent_id, path).await?)
    }

    async fn resolve_local_workspace_file(
        &self,
        agent_id: &str,
        path: &str,
        exact_path: bool,
    ) -> Result<Value, ServiceError> {
        Ok(crate::workspace_files::local_workspace_file(self, agent_id, path, exact_path).await?)
    }

    async fn resolve_shared_file(
        &self,
        path: &str,
        allow_directory: bool,
        follow_links: bool,
    ) -> Result<Value, ServiceError> {
        Ok(crate::workspace_files::shared_file(self, path, allow_directory, follow_links).await?)
    }

    // ---------- MCP servers (AGENT-ATTN, `crate::service_parts::mcp`) ----------

    async fn list_mcp_servers(&self) -> Result<Vec<Value>, ServiceError> {
        Ok(crate::service_parts::mcp::list_mcp_servers(self)?)
    }

    async fn enabled_mcp_servers(&self) -> Result<Vec<Value>, ServiceError> {
        Ok(crate::service_parts::mcp::enabled_mcp_servers(self, None)?)
    }

    async fn list_mcp_sign_ins(&self) -> Result<Vec<Value>, ServiceError> {
        Ok(crate::service_parts::mcp::list_mcp_sign_ins(self)?)
    }

    async fn save_mcp_server(&self, input: Value) -> Result<Vec<Value>, ServiceError> {
        Ok(crate::service_parts::mcp::save_mcp_server(self, &input).await?)
    }

    async fn remove_mcp_server(&self, input: Value) -> Result<Vec<Value>, ServiceError> {
        Ok(crate::service_parts::mcp::remove_mcp_server(self, &input).await?)
    }

    async fn set_mcp_server_enabled(&self, input: Value) -> Result<Vec<Value>, ServiceError> {
        Ok(crate::service_parts::mcp::set_mcp_server_enabled(self, &input).await?)
    }

    async fn test_mcp_server(&self, input: Value, options: Value) -> Result<Value, ServiceError> {
        Ok(crate::service_parts::mcp::test_mcp_server(self, &input, &options).await?)
    }

    async fn sign_in_mcp_server(&self, input: Value, deep_link_redirect_url: Option<&str>) -> Result<Value, ServiceError> {
        Ok(crate::service_parts::mcp::sign_in_mcp_server(self, &input, deep_link_redirect_url).await?)
    }

    async fn sign_in_mcp_server_on_host(
        &self,
        input: Value,
        open_page: codebot_app_services::OpenExternal,
        deep_link_redirect_url: Option<String>,
    ) -> Result<Value, ServiceError> {
        Ok(crate::service_parts::mcp::sign_in_mcp_server_on_host(self, &input, open_page, deep_link_redirect_url).await?)
    }

    async fn sign_out_mcp_server(&self, input: Value) -> Result<Vec<Value>, ServiceError> {
        Ok(crate::service_parts::mcp::sign_out_mcp_server(self, &input)?)
    }

    async fn cancel_mcp_sign_in(&self, input: Value) -> Result<(), ServiceError> {
        crate::service_parts::mcp::cancel_mcp_sign_in(self, &input);
        Ok(())
    }

    async fn mcp_sign_in_link(&self, input: Value) -> Result<Option<String>, ServiceError> {
        Ok(crate::service_parts::mcp::mcp_sign_in_link(self, &input))
    }

    async fn receive_mcp_sign_in_address(&self, input: Value) -> Result<Value, ServiceError> {
        Ok(crate::service_parts::mcp::receive_mcp_sign_in_address(self, &input))
    }

    async fn mcp_sign_in_app(&self, input: Value) -> Result<Value, ServiceError> {
        Ok(crate::service_parts::mcp::mcp_sign_in_app(self, &input))
    }

    async fn save_mcp_sign_in_app(&self, input: Value) -> Result<Value, ServiceError> {
        Ok(crate::service_parts::mcp::save_mcp_sign_in_app(self, &input).await?)
    }

    async fn remove_mcp_sign_in_app(&self, input: Value) -> Result<Value, ServiceError> {
        Ok(crate::service_parts::mcp::remove_mcp_sign_in_app(self, &input).await?)
    }

    async fn receive_mcp_authorization_code(&self, input: Value) -> Result<bool, ServiceError> {
        Ok(crate::service_parts::mcp::receive_mcp_authorization_code(self, &input))
    }

    async fn refuse_mcp_authorization(&self, input: Value) -> Result<bool, ServiceError> {
        Ok(crate::service_parts::mcp::refuse_mcp_authorization(self, &input))
    }

    // ---------- tasks (AGENT-TASKS, `crate::threads::service`) ----------

    async fn list_tasks(&self, agent_id: &str) -> Result<Value, ServiceError> {
        Ok(crate::threads::service::service_list_tasks(self, agent_id).await?)
    }

    async fn start_task(&self, input: Value, sender: Value, timezone: Option<&str>) -> Result<Value, ServiceError> {
        Ok(crate::threads::service::service_start_task(self, input, sender, timezone).await?)
    }

    async fn close_task(&self, input: Value) -> Result<(), ServiceError> {
        Ok(crate::threads::service::service_close_task(self, input).await?)
    }

    async fn reopen_task(&self, input: Value) -> Result<(), ServiceError> {
        Ok(crate::threads::service::service_reopen_task(self, input).await?)
    }

    async fn read_task(&self, agent_id: &str, task_id: &str) -> Result<Value, ServiceError> {
        Ok(crate::threads::service::service_read_task(self, agent_id, task_id).await?)
    }

    async fn branch_task(&self, input: Value, reader_id: &str) -> Result<Value, ServiceError> {
        Ok(crate::threads::service::service_branch_task(self, input, reader_id).await?)
    }

    async fn list_task_reads(&self, agent_id: &str, member_id: &str, options: Value) -> Result<Vec<Value>, ServiceError> {
        Ok(crate::threads::service::service_list_task_reads(self, agent_id, member_id, options).await?)
    }

    async fn mark_task_read(&self, input: Value, member_id: &str, options: Value) -> Result<Value, ServiceError> {
        Ok(crate::threads::service::service_mark_task_read(self, input, member_id, options).await?)
    }

    async fn attention_thread_ids(&self) -> Result<Vec<String>, ServiceError> {
        Ok(on_agent_thread(self, |host| async move { crate::attention::attention_thread_ids(&host) }).await?)
    }

    async fn task_read_states(
        &self,
        member_id: &str,
        thread_ids: Vec<String>,
        options: Value,
    ) -> Result<serde_json::Map<String, Value>, ServiceError> {
        let member_id = member_id.to_string();
        Ok(on_agent_thread(self, move |host| async move {
            let mut states = serde_json::Map::new();
            for thread_id in thread_ids {
                let state = crate::reads::read_thread(&host, &member_id, &thread_id, &options)?;
                states.insert(thread_id, Value::Object(state));
            }
            Ok(states)
        })
        .await?)
    }

    // ---------- the mailbox (AGENT-MAILBOX, `crate::mailbox::service`) ----------

    async fn prepare_attachments(&self, paths: Vec<String>) -> Result<Vec<Value>, ServiceError> {
        Ok(crate::mailbox::service::prepare_attachments(self, paths).await?)
    }

    async fn prepare_imported_attachments(&self, paths: Vec<String>, data: Vec<Value>) -> Result<Vec<Value>, ServiceError> {
        Ok(crate::mailbox::service::prepare_imported_attachments(self, paths, data).await?)
    }

    async fn prepare_voice_recording(&self, audio: Vec<u8>) -> Result<Vec<Value>, ServiceError> {
        Ok(crate::mailbox::service::prepare_voice_recording(self, audio).await?)
    }

    async fn discard_draft_attachment(&self, id: &str) -> Result<(), ServiceError> {
        Ok(crate::mailbox::service::discard_draft_attachment(self, id).await?)
    }

    async fn resolve_attachment(&self, attachment_id: &str) -> Result<Option<Value>, ServiceError> {
        Ok(crate::mailbox::service::resolve_attachment(self, attachment_id).await?)
    }

    async fn workflow_delivery(&self, delivery_id: &str) -> Option<Value> {
        crate::mailbox::service::workflow_delivery(self, delivery_id).await.ok().flatten()
    }

    async fn try_workflow_delivery(&self, delivery_id: &str) -> Result<Option<Value>, ServiceError> {
        Ok(crate::mailbox::service::workflow_delivery(self, delivery_id).await?)
    }

    async fn workflow_attachment_path(&self, attachment_id: &str) -> Option<String> {
        crate::mailbox::service::workflow_attachment_path(self, attachment_id).await
    }

    async fn keep_workflow_picture(&self, draft_id: &str, types: &[&str]) -> Result<String, ServiceError> {
        Ok(crate::mailbox::service::keep_workflow_picture(self, draft_id, types).await?)
    }

    async fn routine_run_turns(&self, delivery_id: &str) -> Result<Option<Value>, ServiceError> {
        Ok(crate::mailbox::service::routine_run_turns(self, delivery_id).await?)
    }

    // ---------- providers (AGENT-PROV, `crate::providers::service`) ----------

    async fn list_models(&self) -> Result<Vec<Value>, ServiceError> {
        Ok(crate::providers::service::list_models(self).await?)
    }

    async fn get_status(&self) -> Result<Value, ServiceError> {
        Ok(crate::providers::service::get_status(self).await?)
    }

    async fn save_custom_provider_settings(&self, input: Value) -> Result<Value, ServiceError> {
        self.providers().save_custom_provider(input).await.map_err(ServiceError::new)
    }

    async fn reload_custom_provider_config(&self, harness: &str) -> Result<String, ServiceError> {
        Ok(crate::providers::service::reload_custom_provider_config(self, harness).await?)
    }

    async fn change_provider_credential(
        &self,
        provider: &str,
        change: codebot_app_services::agents::CredentialChange,
    ) -> Result<Value, ServiceError> {
        let write = Box::pin(async move { change.await.map_err(|error| error.message) });
        Ok(crate::providers::service::change_provider_credential(self, provider, write).await?)
    }

    async fn clear_provider_credential(
        &self,
        provider: &str,
        clear: codebot_app_services::agents::CredentialChange,
    ) -> Result<Value, ServiceError> {
        let write = Box::pin(async move { clear.await.map_err(|error| error.message) });
        Ok(crate::providers::service::clear_provider_credential(self, provider, write).await?)
    }

    async fn refresh_provider(&self, provider: &str) -> Result<Value, ServiceError> {
        Ok(crate::providers::service::refresh_provider(self, provider).await?)
    }

    async fn set_provider_on(&self, provider: &str, on: bool) -> Result<Value, ServiceError> {
        // `on ? change() : #endpoints.runExclusive(change)`: a provider turns off while no custom endpoint changes.
        let _endpoints = if on { None } else { Some(self.endpoints_exclusive().await) };
        Ok(crate::providers::service::set_provider_on(self, provider, on).await?)
    }

    async fn save_custom_provider(
        &self,
        provider_id: &str,
        harness: &str,
        persist: codebot_app_services::Persist,
    ) -> Result<Value, ServiceError> {
        let _endpoints = self.endpoints_exclusive().await;
        let (provider_id, harness) = (provider_id.to_owned(), harness.to_owned());
        on_agent_thread(self, move |host| async move {
            Ok(crate::custom_endpoints::save(&host, &provider_id, &harness, persist).await)
        })
        .await?
    }

    async fn update_custom_provider(
        &self,
        provider_id: &str,
        harness: &str,
        removed_model_ids: Vec<String>,
        persist: codebot_app_services::Persist,
    ) -> Result<Value, ServiceError> {
        let _endpoints = self.endpoints_exclusive().await;
        let (provider_id, harness) = (provider_id.to_owned(), harness.to_owned());
        on_agent_thread(self, move |host| async move {
            Ok(crate::custom_endpoints::update(&host, &provider_id, &harness, &removed_model_ids, persist).await)
        })
        .await?
    }

    async fn remove_custom_provider(
        &self,
        provider_id: &str,
        persist: codebot_app_services::Persist,
    ) -> Result<Value, ServiceError> {
        let _endpoints = self.endpoints_exclusive().await;
        let provider_id = provider_id.to_owned();
        on_agent_thread(self, move |host| async move {
            Ok(crate::custom_endpoints::remove(&host, &provider_id, persist).await)
        })
        .await?
    }

    async fn save_custom_agent(&self, persist: codebot_app_services::Persist) -> Result<Value, ServiceError> {
        let _endpoints = self.endpoints_exclusive().await;
        on_agent_thread(self, move |host| async move { Ok(crate::custom_endpoints::save_custom_agent(&host, persist).await) })
            .await?
    }

    async fn remove_custom_agent(
        &self,
        custom_agent_id: &str,
        persist: codebot_app_services::Persist,
    ) -> Result<Value, ServiceError> {
        let _endpoints = self.endpoints_exclusive().await;
        let custom_agent_id = custom_agent_id.to_owned();
        on_agent_thread(self, move |host| async move {
            Ok(crate::custom_endpoints::remove_custom_agent(&host, &custom_agent_id, persist).await)
        })
        .await?
    }

    async fn start_harness_for_moved_agents(&self, harness: &str) -> Result<(), ServiceError> {
        if let Some(host) = self.arc() {
            crate::custom_endpoints::start_harness_for_moved_agents(&host, harness);
        }
        Ok(())
    }

    async fn get_channel(&self, channel_id: &str) -> Result<Value, ServiceError> {
        let channel_id = channel_id.to_string();
        Ok(on_agent_thread(self, move |host| async move { crate::channels::store::store(&host).channel(&channel_id) }).await?)
    }

    async fn set_channel_folders(&self, channel_id: &str, folders: Vec<String>) -> Result<Value, ServiceError> {
        let channel_id = channel_id.to_string();
        Ok(on_agent_thread(self, move |host| async move {
            crate::channels::commands::set_folders(&host, &channel_id, folders).await
        })
        .await?)
    }

    async fn channel_ids(&self) -> Result<Vec<String>, ServiceError> {
        Ok(on_agent_thread(self, |host| async move { crate::channels::store::store(&host).ids() }).await?)
    }

    async fn ensure_agent_deletable(&self, agent_id: &str) -> Result<(), ServiceError> {
        let agent_id = agent_id.to_string();
        Ok(on_agent_thread(self, move |host| async move { crate::lifecycle::removal::ensure_deletable(&host, &agent_id) })
            .await?)
    }

    async fn sidebar_chat_ids(&self) -> Result<Vec<String>, ServiceError> {
        let mut ids = self.channel_ids().await?;
        for agent in self.list_agents().await? {
            if let Some(id) = agent.get("id").and_then(Value::as_str)
                && !ids.iter().any(|known| known == id)
            {
                ids.push(id.to_string());
            }
        }
        Ok(ids)
    }

    async fn approval_execution_thread_id(&self, request_id: Value) -> Option<String> {
        on_agent_thread(self, move |host| async move {
            crate::attention::step(&host, |registry, _| registry.approval_execution_thread_id(&request_id))
        })
        .await
        .ok()?
    }

    async fn messaging_threads(&self, call: &str, input: Value) -> Result<Value, ServiceError> {
        let call = call.to_owned();
        Ok(on_agent_thread(self, move |host| async move { crate::messaging_threads::answer(&host, &call, &input).await }).await?)
    }

    async fn approval_owner_only(&self, request_id: Value) -> bool {
        on_agent_thread(self, move |host| async move {
            crate::attention::step(&host, |registry, _| registry.approval_owner_only(&request_id))
        })
        .await
        .unwrap_or(false)
    }

    async fn respond_to_approval(&self, input: Value, responder: Option<Value>) -> Result<(), ServiceError> {
        let parsed = crate::attention::parse_approval_response(&input)?;
        let owner = responder.as_ref().map(|responder| responder.get("owner").and_then(Value::as_bool) == Some(true));
        Ok(on_agent_thread(self, move |host| async move {
            match owner {
                None => crate::attention::respond_to_approval(&host, &parsed),
                Some(owner) => crate::attention::respond_to_approval_as(&host, &parsed, owner),
            }
        })
        .await?)
    }

    async fn enqueue_routine_handoff(&self, input: Value) -> Result<String, ServiceError> {
        Ok(on_agent_thread(self, move |host| async move { crate::routines::enqueue_handoff(&host, &input).await }).await?)
    }

    async fn post_workflow_channel_note(&self, input: Value) -> Result<String, ServiceError> {
        Ok(on_agent_thread(self, move |host| async move {
            let text = |key: &str| input.get(key).and_then(Value::as_str).unwrap_or_default().to_string();
            let author = input.get("author").cloned().unwrap_or(Value::Null);
            crate::channels::commands::post_note(&host, &text("operationId"), &text("channelId"), author, &text("text"))
                .await
                .map(str::to_string)
        })
        .await?)
    }

    async fn choose_workflow_model(&self, request: Value) -> Result<Value, ServiceError> {
        Ok(on_agent_thread(self, move |host| async move {
            crate::profile::workflow::choose_workflow_model(&host, &request).await
        })
        .await?)
    }

    async fn workflow_media_providers(&self) -> Value {
        on_agent_thread(self, |host| async move { Ok(crate::service_parts::workflow_media::providers(&host)) })
            .await
            .unwrap_or_else(|_| serde_json::json!({ "sunra": false, "higgsfield": false, "accounts": [] }))
    }

    async fn workflow_media_credits(&self, only: Option<&str>) -> Result<Value, ServiceError> {
        let only = only.map(str::to_owned);
        Ok(on_agent_thread(self, move |host| async move {
            Ok(crate::service_parts::workflow_media::credits(&host, only.as_deref()).await)
        })
        .await?)
    }

    async fn workflow_media_catalog(&self, only: Option<&str>) -> Result<Value, ServiceError> {
        let only = only.map(str::to_owned);
        Ok(on_agent_thread(self, move |host| async move {
            Ok(crate::service_parts::workflow_media::catalog(&host, only.as_deref()).await)
        })
        .await?)
    }

    async fn workflow_media_price(&self, request: Value) -> Result<Value, ServiceError> {
        Ok(on_agent_thread(self, move |host| async move {
            Ok(crate::service_parts::workflow_media::price(&host, &request).await)
        })
        .await?)
    }

    async fn generate_workflow_media(&self, request: Value) -> Result<String, ServiceError> {
        Ok(on_agent_thread(self, move |host| async move {
            crate::profile::workflow::generate_workflow_media(&host, &request).await
        })
        .await?)
    }

    async fn size_workflow_picture(&self, attachment_id: &str, size: Value) -> Result<String, ServiceError> {
        let id = attachment_id.to_owned();
        Ok(on_agent_thread(self, move |host| async move {
            crate::profile::workflow::size_workflow_picture(&host, &id, &size).await
        })
        .await?)
    }

    async fn generate_workflow_text(&self, request: Value) -> Result<String, ServiceError> {
        Ok(on_agent_thread(self, move |host| async move {
            crate::profile::workflow::generate_workflow_text(&host, &request).await
        })
        .await?)
    }

    /// `providerUsageResets(provider)`: the usage resets of the provider's own sign-in.
    async fn provider_usage_resets(&self, provider: &str) -> Result<Value, ServiceError> {
        let provider = provider.to_owned();
        Ok(on_agent_thread(self, move |host| async move { Ok(Value::Array(host.providers().usage_resets(&provider).await)) })
            .await?)
    }

    /// `resetProviderUsage(provider, accountId)`: a reset (or nothing to reset) also ends the usage limit of the
    /// account (`usageLimits.accountReset`).
    async fn reset_provider_usage(&self, provider: &str, account_id: &str) -> Result<Value, ServiceError> {
        let (provider, account_id) = (provider.to_owned(), account_id.to_owned());
        Ok(on_agent_thread(self, move |host| async move {
            let outcome = host
                .providers()
                .reset_usage(&provider, &account_id)
                .await
                .map_err(|error| AgentError::new(error.message()))?;
            if outcome == "reset" || outcome == "nothingToReset" {
                let account = (account_id != "default").then_some(account_id.as_str());
                host.usage_limits().account_reset(&provider, account);
            }
            Ok(json!(outcome))
        })
        .await?)
    }

    async fn agent_defaults_changed(&self, _previous: Value) -> Result<(), ServiceError> {
        unload_every_agent(self).await;
        Ok(on_agent_thread(self, |host| async move { crate::lifecycle::emit_agents_changed(&host) }).await?)
    }

    async fn notify_browser_profiles_changed(&self) {
        if let Some(host) = self.arc() {
            host.emit(json!({ "type": "browser-profiles-changed" }));
        }
    }

    async fn browser_tabs_closed(&self, open_tabs: Vec<Value>) {
        let cancelled = on_agent_thread(self, move |host| async move {
            crate::attention::step(&host, |registry, ports| registry.cancel_takeovers_for_missing_tabs(ports, &open_tabs))
        })
        .await;
        if let Err(error) = cancelled {
            tracing::warn!(error = %error.message, "The questions about a closed browser tab were not ended.");
        }
    }

    async fn response_style_changed(&self) {
        unload_every_agent(self).await;
    }

    async fn skill_revision_changed(&self) {
        unload_every_agent(self).await;
    }

    async fn memory_limit_changed(&self) {
        unload_every_agent(self).await;
    }

    async fn turn_limits_changed(&self) {
        let ids = agent_ids(self).await;
        let _ = on_agent_thread(self, move |host| async move {
            for agent_id in &ids {
                host.schedule_drain(agent_id);
            }
            host.emit(json!({ "type": "host-turn-limits-changed" }));
            Ok(())
        })
        .await;
    }

    async fn notify_provider_settings_changed(&self) {
        if let (Ok(status), Some(host)) = (self.get_status().await, self.arc()) {
            host.emit(json!({ "type": "status", "status": status }));
        }
    }

    async fn add_provider_instance(&self, provider: &str, label: Option<&str>) -> Result<String, ServiceError> {
        let (provider, label) = (provider.to_string(), label.map(str::to_string));
        Ok(on_agent_thread(self, move |host| async move {
            host.providers().add_provider_instance(&provider, label.as_deref()).map_err(|error| AgentError::new(error.message()))
        })
        .await?)
    }

    async fn provider_instance_changed(&self, provider: &str, account_id: &str) {
        let (provider, account_id) = (provider.to_string(), account_id.to_string());
        let _ = on_agent_thread(self, move |host| async move {
            host.providers().provider_instance_changed(&provider, &account_id);
            Ok(())
        })
        .await;
    }

    async fn working_agents(&self) -> Vec<Value> {
        on_agent_thread(self, |host| async move {
            let active = host.conversation().with(&host, |runtime| runtime.active_snapshots()).unwrap_or_default();
            let turning: std::collections::HashSet<String> = active
                .into_iter()
                .filter(|(_, snapshot)| snapshot.get("activeTurnId").is_some_and(|turn| turn.is_string()))
                .map(|(agent_id, _)| agent_id)
                .collect();
            // Background work after the turn (subagents, commands) is work too: quitting the app stops it.
            let background = host.turns().background_agent_ids();
            let agents = crate::lifecycle::list_agents(&host)?;
            Ok(agents
                .into_iter()
                .filter(|agent| {
                    let id = agent.get("id").and_then(Value::as_str).unwrap_or_default();
                    turning.contains(id)
                        || background.contains(id)
                        || host.mailbox().with(|mailbox| mailbox.has_unfinished_delivery(id))
                })
                .map(Value::Object)
                .collect())
        })
        .await
        .unwrap_or_default()
    }

    async fn restart_beat(&self) -> bool {
        on_agent_thread(self, |host| async move {
            if !host.is_stopping() {
                codebot_restart_guard::app::beat(host.user_data());
            }
            Ok(())
        })
        .await
        .is_ok()
    }

    async fn restart_tick(&self) -> bool {
        let read = codebot_claude::agent::system_free_memory_percent();
        let free = tokio::time::timeout(std::time::Duration::from_secs(8), read).await.ok().flatten();
        on_agent_thread(self, move |host| async move {
            crate::restart_resume::tick(&host, codebot_restart_guard::now_ms(), free).await;
            Ok(())
        })
        .await
        .is_ok()
    }

    async fn interrupt_all(&self) {
        let _ = on_agent_thread(self, |host| async move {
            let active = host.conversation().with(&host, |runtime| runtime.active_snapshots()).unwrap_or_default();
            for (agent_id, snapshot) in active {
                let Some(turn_id) = snapshot.get("activeTurnId").and_then(Value::as_str) else { continue };
                if let Err(error) = crate::delivery::interrupt_turn(&host, &agent_id, turn_id).await {
                    tracing::warn!(%agent_id, %error, "stop all agents: a turn did not stop");
                }
            }
            Ok(())
        })
        .await;
    }

    async fn work_before_restart(&self) -> Vec<String> {
        on_agent_thread(self, |host| async move {
            let mut reasons = Vec::new();
            let active = host.conversation().with(&host, |runtime| runtime.active_snapshots()).unwrap_or_default();
            let turning = active.iter().any(|(_, snapshot)| snapshot.get("activeTurnId").is_some_and(|turn| turn.is_string()));
            let started = host.store()?.list().iter().any(|agent| {
                let id = agent.get("id").and_then(Value::as_str).unwrap_or_default();
                host.mailbox().with(|mailbox| mailbox.has_started_delivery(id))
            });
            if turning || started {
                reasons.push("agent-turn".to_string());
            }
            // The turn ended, but its background subagents, background commands or waits still run (the sidebar's
            // "Waiting for background work"). A restart cuts them off, so it waits for them as for a turn. The reason
            // uses the name `drain-task` of `HOST_UPDATE_WAIT_REASONS`, whose text is "background agent work": a new
            // name would reach older clients as "other work".
            if host.turns().has_background_work() {
                note_background_work(&host.turns().background_agent_ids());
                reasons.push("drain-task".to_string());
            }
            if crate::channels::has_active_work(&host).unwrap_or(false) {
                reasons.push("channel-work".to_string());
            }
            if host.providers().active_process_count() > 0 {
                reasons.push("provider-process".to_string());
            }
            Ok(reasons)
        })
        .await
        .unwrap_or_default()
    }

    async fn running_thread_ids(&self) -> Vec<String> {
        on_agent_thread(self, |host| async move {
            let active = host.conversation().with(&host, |runtime| runtime.active_snapshots()).unwrap_or_default();
            Ok(active
                .iter()
                .filter(|(_, snapshot)| snapshot.get("activeTurnId").is_some_and(|turn| turn.is_string()))
                .filter_map(|(_, snapshot)| snapshot.get("threadId").and_then(Value::as_str).map(str::to_owned))
                .collect())
        })
        .await
        .unwrap_or_default()
    }

    fn agent_chat(&self, thread_id: &str) -> Option<codebot_app_services::AgentChat> {
        if let Some(agent_id) = self.store().ok()?.main_thread_agent_id(thread_id) {
            return Some(codebot_app_services::AgentChat { agent_id, side_thread: None });
        }
        let thread = crate::threads::tasks::store(self).task_for_thread(thread_id).ok()??;
        Some(codebot_app_services::AgentChat { agent_id: thread.agent_id, side_thread: Some((thread.task_id, thread.title)) })
    }

    async fn provider_spawn_settings_changed(&self, provider: &str) -> Result<(), ServiceError> {
        let provider = provider.to_string();
        Ok(on_agent_thread(self, move |host| async move {
            host.providers().spawn_settings_changed(&provider).await;
            Ok(())
        })
        .await?)
    }

    async fn custom_agent_usage(&self) -> Result<Vec<Value>, ServiceError> {
        Ok(on_agent_thread(self, |host| async move { Ok(host.providers().custom_agent_usage().await) }).await?)
    }

    /// `reloadCustomAgents()`: the process of the custom agents (`acp`) reads the saved agents again.
    async fn reload_custom_agents(&self) -> Result<String, ServiceError> {
        Ok(on_agent_thread(self, |host| async move { Ok(host.providers().reload_custom_agents().await.to_string()) }).await?)
    }

    /// `refreshAllAgentRuntimes(timing)`: each agent starts its provider session again with the new MCP servers when
    /// it is idle (`"now"`), or when its background work ends (`"after-background-work"`).
    async fn refresh_all_agent_runtimes(&self, timing: &str) -> Result<(), ServiceError> {
        let Some(host) = self.arc() else { return Ok(()) };
        Ok(crate::engine_routes::thread_calls::refresh_all_agent_runtimes(&host, timing).await?)
    }

    /// `updateProviderCli(provider, install, signal, onWait)`: waits while an agent of the provider works (`on_wait` once),
    /// installs, then starts the provider process again with the new CLI when it is idle.
    async fn update_provider_cli(
        &self,
        provider: &str,
        install: codebot_app_services::ProviderCliInstall,
        cancelled: codebot_app_services::Cancelled,
        on_wait: Box<dyn Fn() + Send + Sync>,
    ) -> Result<(), ServiceError> {
        let provider = provider.to_string();
        Ok(on_agent_thread(self, move |host| async move {
            Ok(host.providers().update_provider_cli(&provider, install, cancelled, on_wait).await?)
        })
        .await?)
    }

    fn running_provider_clis(&self) -> Vec<std::path::PathBuf> {
        self.providers().running_clis()
    }

    async fn restart_provider(&self, provider: &str) -> Result<Value, ServiceError> {
        Ok(crate::providers::service::restart_provider(self, provider).await?)
    }

    async fn cancel_provider_restart(&self, provider: &str) -> Result<Value, ServiceError> {
        Ok(self.providers().cancel_provider_restart(provider))
    }

    async fn choose_installed_cli(&self, provider: &str, installed: bool) -> Result<Value, ServiceError> {
        Ok(crate::providers::service::choose_installed_cli(self, provider, installed).await?)
    }

    async fn sign_out_provider(&self, provider: &str) -> Result<Value, ServiceError> {
        Ok(crate::providers::service::sign_out_provider(self, provider).await?)
    }

    async fn refresh_providers(&self, automatic: bool) -> Result<Value, ServiceError> {
        Ok(crate::providers::service::refresh_providers(self, automatic).await?)
    }

    async fn connect_provider(
        &self,
        provider: &str,
        open_external: codebot_app_services::OpenExternal,
        region: &str,
    ) -> Result<Value, ServiceError> {
        Ok(crate::providers::service::connect_provider(self, provider, open_external, region).await?)
    }

    async fn sign_in_provider_on_host(
        &self,
        provider: &str,
        open_page: codebot_app_services::OpenExternal,
    ) -> Result<(), ServiceError> {
        Ok(crate::providers::service::sign_in_provider_on_host(self, provider, open_page).await?)
    }

    async fn cancel_provider_sign_in(&self, provider: &str) -> Result<Value, ServiceError> {
        Ok(crate::providers::service::cancel_provider_sign_in(self, provider).await?)
    }

    async fn start_provider_code_login(&self, provider: &str, on_this_computer: bool) -> Result<Value, ServiceError> {
        Ok(crate::providers::service::start_provider_code_login(self, provider, on_this_computer).await?)
    }

    async fn submit_provider_code_login(&self, provider: &str, code: &str) -> Result<Value, ServiceError> {
        Ok(crate::providers::service::submit_provider_code_login(self, provider, code).await?)
    }

    async fn connect_provider_account(
        &self,
        provider: &str,
        account_id: Option<&str>,
        open_external: codebot_app_services::OpenExternal,
    ) -> Result<Value, ServiceError> {
        Ok(crate::providers::service::connect_provider_account(self, provider, account_id, open_external).await?)
    }

    async fn connect_provider_account_key(
        &self,
        provider: &str,
        account_id: Option<&str>,
        key: &str,
    ) -> Result<Value, ServiceError> {
        Ok(crate::providers::service::connect_provider_account_key(self, provider, account_id, key).await?)
    }

    async fn sign_in_provider_account_on_host(
        &self,
        provider: &str,
        account_id: Option<&str>,
        open_page: codebot_app_services::OpenExternal,
    ) -> Result<(), ServiceError> {
        Ok(crate::providers::service::sign_in_provider_account_on_host(self, provider, account_id, open_page).await?)
    }

    async fn start_provider_account_code_login(&self, provider: &str, account_id: Option<&str>) -> Result<Value, ServiceError> {
        Ok(crate::providers::service::start_provider_account_code_login(self, provider, account_id).await?)
    }

    async fn submit_provider_account_code_login(&self, provider: &str, account_id: &str, code: &str) -> Result<(), ServiceError> {
        Ok(crate::providers::service::submit_provider_account_code_login(self, provider, account_id, code).await?)
    }

    async fn provider_account_code_login_status(&self, provider: &str, account_id: &str) -> Result<Value, ServiceError> {
        Ok(crate::providers::service::provider_account_code_login_status(self, provider, account_id).await?)
    }

    async fn cancel_provider_account_sign_in(&self, provider: &str, account_id: &str) -> Result<Value, ServiceError> {
        Ok(crate::providers::service::cancel_provider_account_sign_in(self, provider, account_id).await?)
    }

    async fn rename_provider_account(&self, provider: &str, account_id: &str, label: Option<&str>) -> Result<Value, ServiceError> {
        Ok(crate::providers::service::rename_provider_account(self, provider, account_id, label).await?)
    }

    async fn remove_provider_account(&self, provider: &str, account_id: &str) -> Result<Value, ServiceError> {
        Ok(crate::providers::service::remove_provider_account(self, provider, account_id).await?)
    }

    async fn set_provider_account_pool(
        &self,
        provider: &str,
        enabled: bool,
        left_out: Vec<String>,
        order: Option<Vec<String>>,
    ) -> Result<Value, ServiceError> {
        Ok(crate::providers::service::set_provider_account_pool(self, provider, enabled, left_out, order).await?)
    }

    async fn use_provider_account(&self, provider: &str, account_id: &str, accept_cost: bool) -> Result<Value, ServiceError> {
        Ok(crate::providers::account_use::use_provider_account(self, provider, account_id, accept_cost).await?)
    }

    async fn set_live_voice_account(&self, account_id: Option<&str>) -> Result<Value, ServiceError> {
        Ok(crate::providers::service::set_live_voice_account(self, account_id).await?)
    }

    async fn cancel_provider_account_host_sign_in(&self, provider: &str) -> Result<(), ServiceError> {
        Ok(crate::providers::service::cancel_provider_account_host_sign_in(self, provider).await?)
    }

    async fn provider_account_usage(&self) -> Result<Value, ServiceError> {
        Ok(crate::providers::service::provider_account_usage(self).await?)
    }

    async fn cancel_provider_code_login(&self, provider: &str) -> Result<Value, ServiceError> {
        Ok(crate::providers::service::cancel_provider_code_login(self, provider).await?)
    }

    async fn sign_in_codex_with_api_key(&self, api_key: &str) -> Result<Value, ServiceError> {
        Ok(crate::providers::service::sign_in_codex_with_api_key(self, api_key).await?)
    }

    async fn project_providers_on(&self) -> Result<Vec<String>, ServiceError> {
        Ok(crate::providers::service::project_providers_on(self).await?)
    }

    async fn provider_globally_on(&self, provider: &str) -> Result<bool, ServiceError> {
        Ok(crate::providers::service::provider_globally_on(self, provider).await?)
    }

    async fn set_project_providers_on(&self, providers: Vec<String>) -> Result<(), ServiceError> {
        Ok(on_agent_thread(self, move |host| async move {
            if host.providers().set_project_providers_on(&providers).await? {
                crate::providers::project_use::providers_changed();
            }
            Ok(())
        })
        .await?)
    }

    async fn person_account_rows(&self) -> Result<Vec<Value>, ServiceError> {
        Ok(crate::people::person_account_rows(self))
    }

    async fn person_account_owner(&self, account_id: &str) -> Option<String> {
        crate::providers::person_accounts::owner_of(account_id)
    }

    async fn person_account_pool_on(&self, member_id: &str, provider: &str) -> bool {
        crate::providers::person_accounts::pool_on(member_id, provider)
    }

    async fn people_changed(&self) -> Result<(), ServiceError> {
        Ok(on_agent_thread(self, move |host| async move {
            crate::people::people_changed(&host);
            Ok(())
        })
        .await?)
    }

    async fn working_agent_ids(&self) -> Result<Vec<String>, ServiceError> {
        Ok(on_agent_thread(self, move |host| async move { Ok(crate::people::working_agent_ids(&host)) }).await?)
    }

    async fn stop_turns(&self, agent_ids: Vec<String>) -> Result<u32, ServiceError> {
        Ok(on_agent_thread(self, move |host| async move { crate::people::stop_turns(&host, &agent_ids).await }).await?)
    }

    async fn stop_member_turns(&self) -> Result<u32, ServiceError> {
        Ok(on_agent_thread(self, |host| async move { crate::people::stop_member_turns(&host).await }).await?)
    }

    async fn stop_person_work(&self, person_id: &str, agent_ids: Vec<String>) -> Result<(), ServiceError> {
        let person_id = person_id.to_owned();
        Ok(on_agent_thread(self, move |host| async move { crate::people::stop_person_work(&host, &person_id, &agent_ids).await }).await?)
    }

    // ---------- live voice (RT-WIRE3-B, `crate::live_voice`) ----------

    /// `startLiveVoice(input, voice, owner)`: a failure is `AgentLifecycleFailed({ operation: "startLiveVoice", cause
    /// })`, whose text is the cause's.
    async fn start_live_voice(&self, input: Value, voice: Option<&str>, owner: Value) -> Result<Value, ServiceError> {
        let Some(live_voice) = crate::live_voice::service(self) else { return Err(ServiceError::not_ready()) };
        live_voice
            .start(input, voice.map(str::to_owned), owner)
            .await
            .map_err(|message| ServiceError { message, reference: None })
    }

    async fn stop_live_voice(&self, session_id: &str, member_id: Option<&str>) -> Result<(), ServiceError> {
        if let Some(live_voice) = crate::live_voice::service(self) {
            live_voice.stop(session_id.to_owned(), member_id.map(str::to_owned)).await;
        }
        Ok(())
    }

    // ---------- the workflows and routine results (RT-WIRE3-B, for WF-B and CATALOG) ----------

    /// application-services.ts `turnAnswer`: `latestTurnAnswer(readTurnAssistantMessages(agentId, turnId),
    /// turnId)?.text ?? null`.
    async fn turn_answer(&self, agent_id: &str, turn_id: &str) -> Result<Option<String>, ServiceError> {
        let (agent_id, turn_id) = (agent_id.to_owned(), turn_id.to_owned());
        Ok(on_agent_thread(self, move |host| async move { stored_turn_answer(&host, &agent_id, &turn_id) }).await?)
    }

    /// application-services.ts `stopHandoff(agentId, deliveryId)`: an ended or unknown delivery is left as it is; a
    /// delivery with a turn that is not queued stops its turn (`interrupt`), another leaves the queue
    /// (`cancelQueuedMessage`).
    async fn stop_workflow_delivery(&self, agent_id: &str, delivery_id: &str) -> Result<(), ServiceError> {
        let (agent_id, delivery_id) = (agent_id.to_owned(), delivery_id.to_owned());
        Ok(on_agent_thread(self, move |host| async move { stop_handoff(&host, &agent_id, &delivery_id).await }).await?)
    }

    /// `RoutineScheduler.enqueueRun(run)`: the due run goes into the agent's mailbox ([`crate::routines`]).
    async fn enqueue_routine_run(&self, run: Value) -> Result<(), ServiceError> {
        Ok(on_agent_thread(self, move |host| async move { crate::routines::enqueue_run(&host, &run).await }).await?)
    }

    // ----- agent routines (the routine screen of an agent) -----

    async fn list_routines(&self, agent_id: &str) -> Result<Vec<Value>, ServiceError> {
        let agent_id = agent_id.to_owned();
        Ok(on_agent_thread(self, move |host| async move { crate::routine_crud::list(&host, &agent_id) }).await?)
    }

    async fn create_routine(&self, input: Value, options: Value) -> Result<Value, ServiceError> {
        Ok(on_agent_thread(self, move |host| async move { crate::routine_crud::create(&host, &input, &options) }).await?)
    }

    async fn update_routine(&self, input: Value, options: Value) -> Result<Value, ServiceError> {
        Ok(on_agent_thread(self, move |host| async move { crate::routine_crud::update(&host, &input, &options) }).await?)
    }

    async fn delete_routine(&self, input: Value, options: Value) -> Result<(), ServiceError> {
        Ok(on_agent_thread(self, move |host| async move { crate::routine_crud::delete(&host, &input, &options, false).await }).await?)
    }

    async fn test_routine(&self, input: Value) -> Result<Value, ServiceError> {
        Ok(on_agent_thread(self, move |host| async move { crate::routine_crud::run_now(&host, &input, "", "test", None, false).await }).await?)
    }

    async fn list_routine_runs(&self, input: Value, with_skipped: bool) -> Result<Vec<Value>, ServiceError> {
        Ok(on_agent_thread(self, move |host| async move { crate::routine_crud::list_runs(&host, &input, with_skipped) }).await?)
    }

    async fn automation_run_command(&self, input: Value) -> Result<String, ServiceError> {
        Ok(on_agent_thread(self, move |host| async move { crate::routine_crud::automation_run_command(&host, &input) }).await?)
    }

    // ----- channel routines (the routine screen of a channel) -----

    async fn enqueue_channel_routine_run(&self, run: Value) -> Result<(), ServiceError> {
        Ok(on_agent_thread(self, move |host| async move { crate::channel_routines::enqueue_run(&host, &run).await }).await?)
    }

    async fn list_channel_routines(&self, channel_id: &str) -> Result<Vec<Value>, ServiceError> {
        let channel_id = channel_id.to_owned();
        Ok(on_agent_thread(self, move |host| async move { crate::channel_routines::list(&host, &channel_id) }).await?)
    }

    async fn create_channel_routine(&self, input: Value) -> Result<Value, ServiceError> {
        Ok(on_agent_thread(self, move |host| async move { crate::channel_routines::create(&host, &input, &Value::Null) }).await?)
    }

    async fn update_channel_routine(&self, input: Value) -> Result<Value, ServiceError> {
        Ok(on_agent_thread(self, move |host| async move { crate::channel_routines::update(&host, &input, &Value::Null) }).await?)
    }

    async fn delete_channel_routine(&self, input: Value) -> Result<(), ServiceError> {
        Ok(on_agent_thread(self, move |host| async move { crate::channel_routines::delete(&host, &input, false) }).await?)
    }

    async fn test_channel_routine(&self, input: Value) -> Result<Value, ServiceError> {
        Ok(on_agent_thread(self, move |host| async move { crate::channel_routines::test(&host, &input, false).await }).await?)
    }

    async fn list_channel_routine_runs(&self, input: Value, with_skipped: bool) -> Result<Vec<Value>, ServiceError> {
        Ok(on_agent_thread(self, move |host| async move { crate::channel_routines::list_runs(&host, &input, with_skipped) }).await?)
    }

    // ----- the routine records of the host events (agent and channel owners) -----

    async fn routine_owner_exists(&self, owner: Value) -> Result<bool, ServiceError> {
        let Some(owner) = RoutineOwner::of(&owner) else { return Ok(false) };
        Ok(on_agent_thread(self, move |host| async move {
            match &owner {
                RoutineOwner::Agent(id) => Ok(crate::routine_crud::owner_exists(&host, id)),
                RoutineOwner::Channel(id) => crate::channel_routines::owner_exists(&host, id),
            }
        })
        .await?)
    }

    async fn list_routine_records(&self, owner: Value) -> Result<Vec<Value>, ServiceError> {
        let Some(owner) = RoutineOwner::of(&owner) else { return Ok(Vec::new()) };
        Ok(on_agent_thread(self, move |host| async move {
            match &owner {
                RoutineOwner::Agent(id) => crate::routine_crud::list_records(&host, id),
                RoutineOwner::Channel(id) => crate::channel_routines::list_records(&host, id),
            }
        })
        .await?)
    }

    async fn get_routine_record(&self, owner: Value, routine_id: &str) -> Result<Option<Value>, ServiceError> {
        let Some(owner) = RoutineOwner::of(&owner) else { return Ok(None) };
        let routine_id = routine_id.to_owned();
        Ok(on_agent_thread(self, move |host| async move {
            match &owner {
                RoutineOwner::Agent(id) => crate::routine_crud::get_record(&host, id, &routine_id),
                RoutineOwner::Channel(id) => crate::channel_routines::get_record(&host, id, &routine_id),
            }
        })
        .await?)
    }

    async fn list_routine_record_runs(&self, owner: Value, routine_id: &str, limit: u32) -> Result<Vec<Value>, ServiceError> {
        let Some(owner) = RoutineOwner::of(&owner) else { return Ok(Vec::new()) };
        let routine_id = routine_id.to_owned();
        Ok(on_agent_thread(self, move |host| async move {
            match &owner {
                RoutineOwner::Agent(id) => crate::routine_crud::list_record_runs(&host, id, &routine_id, limit),
                RoutineOwner::Channel(id) => crate::channel_routines::list_record_runs(&host, id, &routine_id, limit),
            }
        })
        .await?)
    }

    async fn save_routine_record(&self, owner: Value, routine_id: Option<&str>, input: Value) -> Result<Value, ServiceError> {
        let Some(owner) = RoutineOwner::of(&owner) else { return Err(ServiceError::not_ready()) };
        let routine_id = routine_id.map(str::to_owned);
        Ok(on_agent_thread(self, move |host| async move {
            match &owner {
                RoutineOwner::Agent(id) => crate::routine_crud::save_record(&host, id, routine_id.as_deref(), &input),
                RoutineOwner::Channel(id) => crate::channel_routines::save_record(&host, id, routine_id.as_deref(), &input),
            }
        })
        .await?)
    }

    async fn receive_routine_webhook(&self, owner: Value, routine_id: &str, event: Value) -> Result<Value, ServiceError> {
        let Some(owner) = RoutineOwner::of(&owner) else { return Ok(json!({ "kind": "unavailable" })) };
        let routine_id = routine_id.to_owned();
        Ok(on_agent_thread(self, move |host| async move {
            match &owner {
                RoutineOwner::Agent(id) => crate::routine_crud::receive_webhook(&host, id, &routine_id, &event).await,
                RoutineOwner::Channel(id) => crate::channel_routines::receive_webhook(&host, id, &routine_id, &event).await,
            }
        })
        .await?)
    }

    async fn routine_records_changed(&self, owner: Value) {
        let Some(host) = self.arc() else { return };
        match RoutineOwner::of(&owner) {
            Some(RoutineOwner::Agent(id)) => crate::routines::state_changed(&host, &id),
            Some(RoutineOwner::Channel(id)) => crate::channel_routines::changed(&host, &id),
            None => {}
        }
    }

    async fn delete_routine_record(&self, owner: Value, routine_id: &str) -> Result<(), ServiceError> {
        let Some(owner) = RoutineOwner::of(&owner) else { return Err(ServiceError::not_ready()) };
        let routine_id = routine_id.to_owned();
        Ok(on_agent_thread(self, move |host| async move {
            match owner {
                RoutineOwner::Agent(id) => {
                    crate::routine_crud::delete(&host, &json!({ "agentId": id, "routineId": routine_id }), &Value::Null, true).await
                }
                RoutineOwner::Channel(id) => crate::channel_routines::delete(&host, &json!({ "channelId": id, "routineId": routine_id }), true),
            }
        })
        .await?)
    }

    async fn test_routine_record(&self, owner: Value, routine_id: &str) -> Result<(), ServiceError> {
        let Some(owner) = RoutineOwner::of(&owner) else { return Err(ServiceError::not_ready()) };
        let routine_id = routine_id.to_owned();
        on_agent_thread(self, move |host| async move {
            match owner {
                RoutineOwner::Agent(id) => {
                    crate::routine_crud::run_now(&host, &json!({ "agentId": id, "routineId": routine_id }), "", "test", None, true).await
                }
                RoutineOwner::Channel(id) => {
                    crate::channel_routines::test(&host, &json!({ "channelId": id, "routineId": routine_id }), true).await
                }
            }
        })
        .await?;
        Ok(())
    }

    fn set_routine_timer(&self, timer: std::sync::Arc<dyn codebot_app_services::RoutineTimerControl>) {
        AgentHost::set_routine_timer(self, timer);
    }

    fn arm_routines(&self) {
        if let Some(timer) = self.routine_timer() {
            timer.arm();
        }
    }

    /// `agentInitialization.succeeded` for the restart check: false while the start runs. A start that failed does not
    /// hold back an update, because the new version can repair it.
    fn initialization_succeeded(&self) -> bool {
        self.initialization().try_lock().is_ok()
    }

    fn hold_routines(&self) {
        if let Some(timer) = self.routine_timer() {
            timer.hold();
        }
    }

    fn release_routines(&self) {
        if let Some(timer) = self.routine_timer() {
            timer.release();
        }
    }

    /// What the routine timer reads from the agent side: `excludedAgents`, `usageLimitedAgents`, `liveRuns`.
    async fn routine_scheduler_state(&self) -> Result<Value, ServiceError> {
        Ok(on_agent_thread(self, move |host| async move { crate::routines::scheduler_state(&host) }).await?)
    }

    /// `refreshAgentRuntime(agentId)` (`#threads.refreshAgentRuntime`).
    async fn refresh_agent_runtime(&self, agent_id: &str) -> Result<(), ServiceError> {
        let agent_id = agent_id.to_owned();
        Ok(on_agent_thread(self, move |host| async move {
            crate::engine_routes::thread_calls::refresh_agent_runtime(&host, &agent_id).await
        })
        .await?)
    }
}

/// Runs `work` on the agent thread (as a TypeScript call runs on the event loop of the service).
async fn agent_ids(host: &AgentHost) -> Vec<String> {
    on_agent_thread(host, |host| async move {
        Ok(host.store()?.list().iter().filter_map(|agent| agent.get("id").and_then(Value::as_str).map(str::to_string)).collect())
    })
    .await
    .unwrap_or_default()
}

async fn unload_every_agent(host: &AgentHost) {
    let ids = agent_ids(host).await;
    let _ = on_agent_thread(host, move |host| async move {
        for agent_id in &ids {
            crate::memories::unload_agent_threads(&host, agent_id);
        }
        Ok(())
    })
    .await;
}

async fn on_agent_thread<T, F, Fut>(host: &AgentHost, work: F) -> crate::error::AgentResult<T>
where
    T: Send + 'static,
    F: FnOnce(std::sync::Arc<AgentHost>) -> Fut + Send + 'static,
    Fut: std::future::Future<Output = crate::error::AgentResult<T>> + 'static,
{
    let host = host.arc().ok_or_else(|| AgentError::text("error.app.notReady"))?;
    host.run(work).await?
}

enum RoutineOwner {
    Agent(String),
    Channel(String),
}

impl RoutineOwner {
    fn of(owner: &Value) -> Option<Self> {
        let id = owner.get("id").and_then(Value::as_str).unwrap_or_default().to_owned();
        match owner.get("kind").and_then(Value::as_str) {
            Some("agent") => Some(Self::Agent(id)),
            Some("channel") => Some(Self::Channel(id)),
            _ => None,
        }
    }
}

/// `latestTurnAnswer(store.database.readTurnAssistantMessages(agentId, turnId), turnId)?.text ?? null`.
pub(crate) fn stored_turn_answer(host: &AgentHost, agent_id: &str, turn_id: &str) -> crate::error::AgentResult<Option<String>> {
    let messages = host
        .with_db(|db| codebot_db::conversation_queries::read_turn_assistant_messages(db.connection(), agent_id, turn_id))?
        .map_err(|error| AgentError::new(error.to_string()))?;
    Ok(codebot_runtime::turn_lifecycle::util::latest_turn_answer(&messages, turn_id)
        .and_then(|index| messages[index].get("text"))
        .and_then(Value::as_str)
        .map(str::to_owned))
}

/// `stopHandoff(agentId, deliveryId)` of application-services.ts.
async fn stop_handoff(host: &std::sync::Arc<AgentHost>, agent_id: &str, delivery_id: &str) -> crate::error::AgentResult<()> {
    let context = host.mailbox().with(|mailbox| mailbox.get_delivery(delivery_id))?;
    let Some(delivery) = context.as_ref().and_then(|context| context.get("delivery")) else { return Ok(()) };
    let status = delivery.get("status").and_then(Value::as_str).unwrap_or_default();
    if matches!(status, "completed" | "failed" | "interrupted" | "cancelled") {
        return Ok(());
    }
    match delivery.get("turnId").and_then(Value::as_str).filter(|turn_id| !turn_id.is_empty()) {
        Some(turn_id) if status != "queued" => crate::delivery::interrupt(host, agent_id, turn_id).await,
        _ => crate::mailbox::queue_controls::cancel(host, agent_id, delivery_id)
            .map_err(|failure| AgentError::new(failure.message)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::host::AgentHostConfig;
    use codebot_app_services::AppServices;
    use codebot_db::endpoints::MainDb;
    use serde_json::{Value, json};
    use std::sync::{Arc, Mutex};

    /// A host on its own new folder (the agent store starts there at its first use). The folder lives as long as the
    /// test process (the host has no stop yet).
    fn host(services: AppServices) -> Arc<AgentHost> {
        let folder = tempfile::tempdir().expect("temp folder").keep();
        AgentHost::new(AgentHostConfig {
            user_data: folder.join("user-data"),
            home: folder.join("home"),
            app_version: "0.0.0".into(),
            db: Arc::new(MainDb::new(None)),
            services,
        })
    }

    #[tokio::test]
    async fn the_installed_host_answers_for_the_agent_service() {
        let services = AppServices::not_ready();
        let host = host(services.clone());
        services.install_agents(host.clone());
        let agents = services.agents();
        assert_eq!(agents.list_agents().await, Ok(Vec::new()));
        // AGENT-PROV's forward answers: the status of a host whose providers have not started.
        let status = agents.get_status().await.expect("status");
        assert_eq!(status["phase"], "idle");
        assert_eq!(status["providers"][0]["state"], "not-started");
    }

    #[tokio::test]
    async fn create_project_agent_makes_a_titled_agent_in_the_project() {
        let services = AppServices::not_ready();
        let host = host(services.clone());
        services.install_agents(host.clone());
        let agents = services.agents();
        let input = json!({ "projectId": "project-1", "name": "Ada", "role": "Reviewer", "avatarSeed": "seed-1" });
        let agent = agents.create_project_agent(input).await.expect("agent");
        assert_eq!(agent["name"], "Ada");
        assert_eq!(agent["title"], "Reviewer");
        assert_eq!(agent["projectId"], "project-1");
        assert_eq!(agent["description"], "");
        let listed = agents.list_agents().await.expect("list");
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0]["id"], agent["id"]);
    }

    /// A project source for the tests: agent id to the project's workspace.
    struct TestProjects(Mutex<std::collections::HashMap<String, String>>);

    impl crate::engine_routes::workspace::ProjectContextSource for TestProjects {
        fn context_of(&self, agent_id: &str) -> Option<Value> {
            let workspace = self.0.lock().unwrap().get(agent_id).cloned()?;
            Some(json!({ "projectId": "p1", "workspace": workspace, "mainFolder": workspace, "folders": [workspace], "accessLevel": "open" }))
        }
    }

    #[tokio::test]
    async fn an_agent_in_a_project_works_in_the_project_folder_and_a_move_starts_a_new_session() {
        use crate::engine_routes::workspace::{agent_working_directory, set_project_context_source, session_working_folder};
        let services = AppServices::not_ready();
        let host = host(services.clone());
        services.install_agents(host.clone());
        let agents = services.agents();
        let agent = agents.create_project_agent(json!({ "projectId": "p1", "name": "Ada", "role": "", "avatarSeed": "s" })).await.expect("agent");
        let id = agent["id"].as_str().unwrap().to_string();
        let store = host.store().unwrap();
        let workspace = agent["workspacePath"].as_str().unwrap().to_string();
        store.ensure_thread_id(&id).unwrap();
        store.bind_provider_session(&id, agent["provider"].as_str().unwrap(), "ext-1").unwrap();
        let current = || Value::Object(store.get(&id).unwrap());

        // No source: the agent's own folder, and nothing changes.
        assert_eq!(agent_working_directory(&host, &current()), json!(workspace));
        let projects = Arc::new(TestProjects(Mutex::default()));
        set_project_context_source(&host, Some(projects.clone()));
        agents.agent_project_changed(vec![id.clone()]).await.unwrap();
        assert!(store.active_provider_session(&id).unwrap().is_some(), "same folder: the session stays");

        // The agent joins a project: the project folder, and the session in the old folder ends.
        projects.0.lock().unwrap().insert(id.clone(), "/work/project".into());
        assert_eq!(agent_working_directory(&host, &current()), json!("/work/project"));
        agents.agent_project_changed(vec![id.clone()]).await.unwrap();
        assert!(store.active_provider_session(&id).unwrap().is_none(), "new folder: the old session ends");
        assert_eq!(session_working_folder(&host, &current()).as_deref(), Some("/work/project"));
        let saved = std::fs::read_to_string(host.user_data().join("agent-working-folders.json")).unwrap();
        assert!(saved.contains("/work/project"));

        // A new session in the project folder stays while the folder does not change.
        store.bind_provider_session(&id, agent["provider"].as_str().unwrap(), "ext-2").unwrap();
        agents.agent_project_changed(vec![id.clone()]).await.unwrap();
        assert!(store.active_provider_session(&id).unwrap().is_some());

        // The agent leaves the project: its own folder again, a new session, and the saved folder is gone.
        projects.0.lock().unwrap().clear();
        assert_eq!(agent_working_directory(&host, &current()), json!(workspace));
        agents.agent_project_changed(vec![id.clone()]).await.unwrap();
        assert!(store.active_provider_session(&id).unwrap().is_none());
        assert_eq!(session_working_folder(&host, &current()).as_deref(), Some(workspace.as_str()));
        assert!(!host.user_data().join("agent-working-folders.json").exists());
    }

    #[tokio::test(start_paused = true)]
    async fn the_start_waits_a_short_time_for_the_projects() {
        use crate::engine_routes::workspace::{ProjectContextSource, set_project_context_source, wait_for_projects};
        use std::sync::atomic::{AtomicU32, Ordering};
        struct Loads(AtomicU32);
        impl ProjectContextSource for Loads {
            fn context_of(&self, _: &str) -> Option<Value> {
                None
            }
            fn loading(&self) -> bool {
                self.0.fetch_update(Ordering::SeqCst, Ordering::SeqCst, |left| left.checked_sub(1)).is_ok()
            }
        }
        let host = host(AppServices::not_ready());
        let longest = std::time::Duration::from_secs(5);
        for (reads, least, most) in [(0, 0, 0), (3, 25, 1_000), (u32::MAX, 5_000, 5_100)] {
            set_project_context_source(&host, Some(Arc::new(Loads(AtomicU32::new(reads)))));
            let start = tokio::time::Instant::now();
            wait_for_projects(&host, longest).await;
            let waited = start.elapsed().as_millis();
            assert!((least..=most).contains(&waited), "{reads}: {waited}");
        }
    }

    #[tokio::test]
    async fn sessions_stay_while_the_projects_are_not_read() {
        use crate::engine_routes::workspace::{ProjectContextSource, set_project_context_source};
        struct NotRead;
        impl ProjectContextSource for NotRead {
            fn context_of(&self, _: &str) -> Option<Value> {
                None
            }
            fn ready(&self) -> bool {
                false
            }
        }
        let services = AppServices::not_ready();
        let host = host(services.clone());
        services.install_agents(host.clone());
        let agent = services.agents().create_project_agent(json!({ "projectId": "p1", "name": "Ada", "role": "", "avatarSeed": "s" })).await.expect("agent");
        let id = agent["id"].as_str().unwrap().to_string();
        let store = host.store().unwrap();
        store.ensure_thread_id(&id).unwrap();
        store.bind_provider_session(&id, agent["provider"].as_str().unwrap(), "ext-1").unwrap();
        // A saved project folder from an earlier run, and projects that are not read yet: nothing ends.
        std::fs::create_dir_all(host.user_data()).unwrap();
        std::fs::write(host.user_data().join("agent-working-folders.json"), format!(r#"{{"{id}":"/work/project"}}"#)).unwrap();
        set_project_context_source(&host, Some(Arc::new(NotRead)));
        services.agents().agent_project_changed(vec![id.clone()]).await.unwrap();
        assert!(store.active_provider_session(&id).unwrap().is_some());
        let saved = Value::Object(store.get(&id).unwrap());
        assert_eq!(crate::engine_routes::workspace::agent_lock_level(&host, &saved), "strict");
        let lock = crate::engine_routes::workspace::agent_folder_lock(&host, &saved, &json!("/shared")).expect("a lock");
        assert_eq!(lock["allowedFolders"], json!([saved["workspacePath"]]));
        set_project_context_source(&host, None);
        assert!(crate::engine_routes::workspace::agent_folder_lock(&host, &saved, &json!("/shared")).is_none());
    }

    #[tokio::test]
    async fn get_usage_answers_no_limits_and_refuses_an_unknown_agent() {
        let services = AppServices::not_ready();
        let host = host(services.clone());
        services.install_agents(host.clone());
        let agents = services.agents();
        assert_eq!(agents.get_usage(None).await, Ok(json!({ "limits": [] })));
        let error = agents.get_usage(Some("nobody")).await.unwrap_err();
        assert_eq!(error.message, "Agent not found.");
    }

    #[tokio::test]
    async fn task_reads_answer_for_the_signed_out_reader() {
        let services = AppServices::not_ready();
        let host = host(services.clone());
        services.install_agents(host.clone());
        let input = json!({ "projectId": "project-1", "name": "Ada", "role": "Reviewer", "avatarSeed": "seed-1" });
        let agent = services.agents().create_project_agent(input).await.expect("agent");
        let id = agent["id"].as_str().unwrap().to_string();
        // `agent:tasks:reads` answered "CodeBot is not ready." while the reader id was a stub.
        let reads = host
            .run(move |host| async move { crate::threads::service::list_agent_task_reads(&host, &id).await })
            .await
            .expect("agent thread")
            .expect("reads");
        assert!(reads.is_array(), "{reads}");
    }

    #[tokio::test]
    async fn save_setup_sets_the_preferred_provider_and_starts_the_service() {
        let services = AppServices::not_ready();
        let host = host(services.clone());
        services.install_agents(host.clone());
        let agents = services.agents();
        // `app:save-setup` answered "CodeBot is not ready." while these two had no host method.
        assert_eq!(agents.set_preferred_provider("claude", Some("sonnet")).await, Ok(()));
        assert_eq!(host.providers().preferred_provider(), "claude");
        assert_eq!(agents.initialize_agent().await, Ok(()));
        // Started once: the second call returns at once.
        assert_eq!(agents.initialize_agent().await, Ok(()));
    }

    #[tokio::test]
    async fn agent_events_go_to_the_service_listeners_first() {
        let services = AppServices::not_ready();
        let host = host(services.clone());
        let seen: Arc<Mutex<Vec<(String, Value)>>> = Arc::default();
        let sink = seen.clone();
        services
            .agent_events()
            .subscribe(move |name, args| sink.lock().unwrap().push((name.to_string(), args.clone())))
            .keep();
        let event = json!({ "type": "agents-changed" });
        assert!(!host.emit_agent_event(event.clone()).await, "no renderer is connected");
        assert_eq!(*seen.lock().unwrap(), vec![("event".to_string(), json!([event]))]);
    }

    /// RT-WIRE3-B: live voice forwards to the host's service. The host installs the Codex seams, so a start for an
    /// unknown agent gets the engine's answer and a stop of an unknown session does nothing; a relayed send is kept
    /// for the drain's `hooks.liveVoiceRelayed`.
    #[tokio::test]
    async fn live_voice_forwards_to_the_host_service() {
        let services = AppServices::not_ready();
        let host = host(services.clone());
        services.install_agents(host.clone());
        let agents = services.agents();
        let started = agents.start_live_voice(json!({ "agentId": "a" }), None, Value::Null).await;
        assert_eq!(started.unwrap_err().message, "The selected agent no longer exists.");
        assert_eq!(agents.stop_live_voice("s", None).await, Ok(()));
        let relayed = json!({ "shown": "Hi", "request": "Hi", "heard": [] });
        crate::live_voice::record_relayed(&host, "d1", Some(&relayed));
        crate::live_voice::record_relayed(&host, "d2", None);
        assert_eq!(crate::live_voice::live_voice_relayed(&host, "d1"), Some(relayed));
        assert_eq!(crate::live_voice::live_voice_relayed(&host, "d2"), None);
    }

    #[tokio::test]
    async fn a_workflow_stop_of_an_unknown_delivery_does_nothing() {
        let services = AppServices::not_ready();
        let host = host(services.clone());
        services.install_agents(host.clone());
        assert_eq!(services.agents().stop_workflow_delivery("a", "missing").await, Ok(()));
        assert_eq!(services.agents().turn_answer("a", "t").await, Ok(None));
    }

    #[test]
    fn an_agent_error_keeps_its_text_and_reference() {
        let error: ServiceError = AgentError::tagged("Stored state failed.", "StoredStateFailure").into();
        assert_eq!(error, ServiceError::with_reference("Stored state failed.", "error/StoredStateFailure"));
    }
}
