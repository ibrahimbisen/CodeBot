//! The agent service (`AgentService` of `src/backend/agent-service.ts`) as the other channel groups use it.
//!
//! Owner: RT-WIRE3 (lead) with REV-THREADS. The `agent:*` channels are the owner's own and do not go through this
//! trait. The methods here are those that other groups call in the Electron app (their `Pick<AgentService, ...>` and
//! `service.*` calls), grouped by the dependent. The team API of the host (`src/main/team-api/dependencies.ts`, SRV2)
//! adds its methods when it needs them.
//!
//! Not ready (the defaults, [`NotReadyAgents`]): reads of lists give an empty list (no agents, memories, routines,
//! tables, MCP servers, models), a few notifications do nothing, and every other call fails with
//! [`ServiceError::not_ready`].
use crate::ServiceError;
use async_trait::async_trait;
use serde_json::{Map, Value};
use std::future::Future;
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::Arc;

/// The write that a custom agent or custom provider change runs inside the agent service (TS `persist: () =>
/// Effect<T>`): the service runs it while no agent of the changed definition starts, then restarts what uses it.
pub type Persist = Pin<Box<dyn Future<Output = Result<Value, ServiceError>> + Send>>;

/// A credential change that the agent service runs between stopping and starting the provider (TS `change: () =>
/// Effect<void>`).
pub type CredentialChange = Pin<Box<dyn Future<Output = Result<(), ServiceError>> + Send>>;

/// The install step of [`AgentService::update_provider_cli`] (TS `install: () => Effect<string>`): it marks the
/// runtime as finishing and gives the path of the new executable.
pub type ProviderCliInstall = Box<dyn FnOnce() -> PathBuf + Send>;

/// TS `openExternal: (url: string) => Promise<void>`: opens a sign-in page in the browser.
pub type OpenExternal =
    std::sync::Arc<dyn Fn(String) -> Pin<Box<dyn Future<Output = Result<(), ServiceError>> + Send>> + Send + Sync>;

/// A future that ends when the caller cancels (the TS `AbortSignal`).
pub type Cancelled = Pin<Box<dyn Future<Output = ()> + Send>>;

fn not_ready<T>() -> Result<T, ServiceError> {
    Err(ServiceError::not_ready())
}

/// What the agent service asks of the routine timer (`RoutineTimer.arm`, `hold`, `release`).
pub trait RoutineTimerControl: Send + Sync {
    /// The timer looks again for the next due time.
    fn arm(&self);
    /// New runs wait (an update restarts the app).
    fn hold(&self);
    /// The end of `hold`.
    fn release(&self);
}

#[async_trait]
#[allow(unused_variables)]
pub trait AgentService: Send + Sync {
    // Agents (PREFS `agentAdmin`, `agentInstructions`; WS `agentFolders`, `channelFolders`; REV-BD `browser`; SRV1
    // `hostBorrow`; HOSTADMIN `localAgentIds`; CORE3 `app`).

    /// `listAgents(): AgentSummary[]`. Not ready: no agents.
    async fn list_agents(&self) -> Result<Vec<Value>, ServiceError> {
        Ok(Vec::new())
    }

    /// `listHiddenAgents(): HiddenAgentsSnapshot`. Not ready: fails.
    async fn list_hidden_agents(&self) -> Result<Value, ServiceError> {
        not_ready()
    }

    /// `updateAgent(input: AgentUpdate, initiatingAgentId?: string, queueWhileBusy?: boolean): AgentSummary`.
    async fn update_agent(
        &self,
        input: Value,
        initiating_agent_id: Option<&str>,
        queue_while_busy: bool,
    ) -> Result<Value, ServiceError> {
        not_ready()
    }

    /// `deleteAgent(agentId)`.
    async fn delete_agent(&self, agent_id: &str) -> Result<(), ServiceError> {
        not_ready()
    }

    /// `sharedRoot: string`: the agents' shared folder (`<agents root>/Shared`, agent-store.ts).
    async fn shared_root(&self) -> Result<PathBuf, ServiceError> {
        not_ready()
    }

    /// `listModels(): AgentModelOption[]`. Not ready: none.
    async fn list_models(&self) -> Result<Vec<Value>, ServiceError> {
        Ok(Vec::new())
    }

    /// `getStatus(): AgentStatus` (providers, accounts and sign-in state).
    async fn get_status(&self) -> Result<Value, ServiceError> {
        not_ready()
    }

    /// `agentDefaultsChanged(previous: AgentDefaults)`: the agent defaults changed (`agent-defaults-settings.ts`).
    /// Not ready: nothing runs, so nothing to do.
    async fn agent_defaults_changed(&self, previous: Value) -> Result<(), ServiceError> {
        Ok(())
    }

    /// `notifyAgentsChanged()`: the approval preference changed (`approvalAutomation.subscribe` in
    /// application-services.ts, PREFS `agentAdmin`); the service answers the granted requests and publishes
    /// `agents-changed`. Not ready: nothing runs, so nothing to do.
    async fn notify_agents_changed(&self) {}

    /// `notifyBrowserProfilesChanged()`: a browser profile or proxy changed (`onChanged` of
    /// browser-profile-service.ts, PREFS `agentAdmin`); the service publishes `{ type: "browser-profiles-changed" }`.
    /// Not ready: nothing runs, so nothing to do.
    async fn notify_browser_profiles_changed(&self) {}

    async fn browser_tabs_closed(&self, open_tabs: Vec<Value>) {}

    // Host settings (HOSTADMIN `hostAdmin`: the listeners of application-services.ts on the host preference stores).
    // Not ready: no agent runs, so nobody to tell.

    /// `responseStyleChanged()`: the server personality changed.
    async fn response_style_changed(&self) {}

    /// `turnLimitsChanged()`: the thread limits were saved.
    async fn turn_limits_changed(&self) {}

    /// `skillRevisionChanged()`: skill learning was turned to or from `automatic`.
    async fn skill_revision_changed(&self) {}

    /// `memoryLimitChanged()`: the agent memory limit was saved (`reloadingAgentMemoryLimit`).
    async fn memory_limit_changed(&self) {}

    /// `notifyProviderSettingsChanged()`: the prompt cache time, a Claude switch or the Claude compaction size changed.
    async fn notify_provider_settings_changed(&self) {}

    /// `providerSpawnSettingsChanged(provider): AgentStatus`: the variables of a provider changed, so its process starts
    /// again. Not ready: no process runs.
    async fn provider_spawn_settings_changed(&self, provider: &str) -> Result<(), ServiceError> {
        Ok(())
    }

    /// `addProviderInstance(provider, label: string | null): string`: a new account of the provider; its id.
    async fn add_provider_instance(&self, provider: &str, label: Option<&str>) -> Result<String, ServiceError> {
        not_ready()
    }

    /// `providerInstanceChanged(provider, accountId)`: the setup of an instance changed. Not ready: no process runs.
    async fn provider_instance_changed(&self, provider: &str, account_id: &str) {}

    /// `instructionsSaving(agentId, text): (written: boolean) => void`: called before an agent's instructions file is
    /// written (`agent-instructions-files.ts`); the returned function is called after, with `written`. Not ready:
    /// nothing to do.
    fn instructions_saving(&self, agent_id: &str, text: &str) -> Box<dyn FnOnce(bool) + Send> {
        Box::new(|_| {})
    }

    // Custom agents (CATALOG `customAgents`, `custom-agent-changes.ts`).

    /// `customAgentUsage(): CustomAgentUsage[]`. Not ready: none.
    async fn custom_agent_usage(&self) -> Result<Vec<Value>, ServiceError> {
        Ok(Vec::new())
    }

    /// `reloadCustomAgents(): "restarted" | "skipped-busy" | "not-running"`. Not ready: `"not-running"`.
    async fn reload_custom_agents(&self) -> Result<String, ServiceError> {
        Ok("not-running".to_owned())
    }

    /// `saveCustomAgent(persist)`. Not ready: no agent runs, so `persist` runs alone.
    async fn save_custom_agent(&self, persist: Persist) -> Result<Value, ServiceError> {
        persist.await
    }

    /// `removeCustomAgent(customAgentId, persist)`. Not ready: `persist` runs alone.
    async fn remove_custom_agent(&self, custom_agent_id: &str, persist: Persist) -> Result<Value, ServiceError> {
        persist.await
    }

    // Custom providers (CLIENT `customProviders`, `custom-provider-changes.ts`). `harness`: `"opencode" | "pi"`.

    /// `reloadCustomProviderConfig(harness): "restarted" | "skipped-busy" | "not-running"`. Not ready: `"not-running"`.
    async fn reload_custom_provider_config(&self, harness: &str) -> Result<String, ServiceError> {
        Ok("not-running".to_owned())
    }

    /// `saveCustomProvider(providerId, harness, persist)`. Not ready: `persist` runs alone.
    async fn save_custom_provider(
        &self,
        provider_id: &str,
        harness: &str,
        persist: Persist,
    ) -> Result<Value, ServiceError> {
        persist.await
    }

    /// `updateCustomProvider(providerId, harness, removedModelIds, persist)`. Not ready: `persist` runs alone.
    async fn update_custom_provider(
        &self,
        provider_id: &str,
        harness: &str,
        removed_model_ids: Vec<String>,
        persist: Persist,
    ) -> Result<Value, ServiceError> {
        persist.await
    }

    /// `removeCustomProvider(providerId, persist)`. Not ready: `persist` runs alone.
    async fn remove_custom_provider(&self, provider_id: &str, persist: Persist) -> Result<Value, ServiceError> {
        persist.await
    }

    /// `startHarnessForMovedAgents(harness)`. Not ready: nothing to start.
    async fn start_harness_for_moved_agents(&self, harness: &str) -> Result<(), ServiceError> {
        Ok(())
    }

    // Providers and accounts (CLIENT `providers`, `providerAdmin`). `provider`: a `ProviderId` (`"codex"`, ...).

    /// `signInCodexWithApiKey(apiKey): AgentStatus`.
    async fn sign_in_codex_with_api_key(&self, api_key: &str) -> Result<Value, ServiceError> {
        not_ready()
    }

    /// `startProviderCodeLogin(provider, onThisComputer?): ProviderCodeLoginStart`.
    async fn start_provider_code_login(&self, provider: &str, on_this_computer: bool) -> Result<Value, ServiceError> {
        not_ready()
    }

    /// `submitProviderCodeLogin(provider, code): AgentStatus`.
    async fn submit_provider_code_login(&self, provider: &str, code: &str) -> Result<Value, ServiceError> {
        not_ready()
    }

    /// `cancelProviderCodeLogin(provider): AgentStatus`.
    async fn cancel_provider_code_login(&self, provider: &str) -> Result<Value, ServiceError> {
        not_ready()
    }

    /// `startProviderAccountCodeLogin(provider, accountId: string | null): ProviderAccountCodeLoginStart`.
    async fn start_provider_account_code_login(
        &self,
        provider: &str,
        account_id: Option<&str>,
    ) -> Result<Value, ServiceError> {
        not_ready()
    }

    /// `submitProviderAccountCodeLogin(provider, accountId, code): void`.
    async fn submit_provider_account_code_login(
        &self,
        provider: &str,
        account_id: &str,
        code: &str,
    ) -> Result<(), ServiceError> {
        not_ready()
    }

    /// `providerAccountCodeLoginStatus(provider, accountId): ProviderAccountCodeLoginStatus`.
    async fn provider_account_code_login_status(
        &self,
        provider: &str,
        account_id: &str,
    ) -> Result<Value, ServiceError> {
        not_ready()
    }

    /// `cancelProviderAccountSignIn(provider, accountId): AgentStatus`.
    async fn cancel_provider_account_sign_in(&self, provider: &str, account_id: &str) -> Result<Value, ServiceError> {
        not_ready()
    }

    async fn sign_in_provider_account_on_host(
        &self,
        provider: &str,
        account_id: Option<&str>,
        open_page: OpenExternal,
    ) -> Result<(), ServiceError> {
        not_ready()
    }

    async fn cancel_provider_account_host_sign_in(&self, provider: &str) -> Result<(), ServiceError> {
        not_ready()
    }

    async fn provider_account_usage(&self) -> Result<Value, ServiceError> {
        not_ready()
    }

    /// `changeProviderCredential(provider, change): AgentStatus`. Not ready: fails, and `change` does not run.
    async fn change_provider_credential(
        &self,
        provider: &str,
        change: CredentialChange,
    ) -> Result<Value, ServiceError> {
        not_ready()
    }

    /// `clearProviderCredential(provider, clear): AgentStatus`. Not ready: fails, and `clear` does not run.
    async fn clear_provider_credential(&self, provider: &str, clear: CredentialChange) -> Result<Value, ServiceError> {
        not_ready()
    }

    /// `removeProviderAccount(provider, accountId): AgentStatus` (also SRV1 `hostBorrow`).
    async fn remove_provider_account(&self, provider: &str, account_id: &str) -> Result<Value, ServiceError> {
        not_ready()
    }

    // CLIENT `providers` (`src/main/ipc/provider-handlers.ts`). Not ready: every call fails with `error.app.notReady`.

    /// `setProviderOn(provider, on): AgentStatus`.
    async fn set_provider_on(&self, provider: &str, on: bool) -> Result<Value, ServiceError> {
        not_ready()
    }

    /// `connectProvider(provider, openExternal: (url) => Promise<void>, region: "global" | "mainland-cn"):
    /// AgentStatus`. `open_external` opens the sign-in page (the caller checks the link first).
    async fn connect_provider(
        &self,
        provider: &str,
        open_external: OpenExternal,
        region: &str,
    ) -> Result<Value, ServiceError> {
        not_ready()
    }

    /// `cancelProviderSignIn(provider): AgentStatus`.
    async fn cancel_provider_sign_in(&self, provider: &str) -> Result<Value, ServiceError> {
        not_ready()
    }

    /// `signInProviderOnHost(provider, openPage)`: the sign-in that a peer starts on this host (Team API
    /// `provider-host-sign-in-v1`); `open_page` shows the sign-in page in a private tab of the host. Ends when the
    /// sign-in ends; a failure has the text to show.
    async fn sign_in_provider_on_host(&self, provider: &str, open_page: OpenExternal) -> Result<(), ServiceError> {
        not_ready()
    }

    /// `refreshProviders({ automatic }): AgentStatus`.
    async fn refresh_providers(&self, automatic: bool) -> Result<Value, ServiceError> {
        not_ready()
    }

    /// `restartProvider(provider): AgentStatus`.
    async fn restart_provider(&self, provider: &str) -> Result<Value, ServiceError> {
        not_ready()
    }

    /// `cancelProviderRestart(provider): AgentStatus` (sync in TS).
    async fn cancel_provider_restart(&self, provider: &str) -> Result<Value, ServiceError> {
        not_ready()
    }

    /// `chooseInstalledCli(provider, installed): AgentStatus`.
    async fn choose_installed_cli(&self, provider: &str, installed: bool) -> Result<Value, ServiceError> {
        not_ready()
    }

    /// `connectProviderAccount(provider, accountId: string | null, openExternal): AgentStatus`.
    async fn connect_provider_account(
        &self,
        provider: &str,
        account_id: Option<&str>,
        open_external: OpenExternal,
    ) -> Result<Value, ServiceError> {
        not_ready()
    }

    /// `connectProviderAccountKey(provider, accountId: string | null, key): AgentStatus`.
    async fn connect_provider_account_key(
        &self,
        provider: &str,
        account_id: Option<&str>,
        key: &str,
    ) -> Result<Value, ServiceError> {
        not_ready()
    }

    /// `renameProviderAccount(provider, accountId, label: string | null): AgentStatus`.
    async fn rename_provider_account(
        &self,
        provider: &str,
        account_id: &str,
        label: Option<&str>,
    ) -> Result<Value, ServiceError> {
        not_ready()
    }

    /// `setProviderAccountPool(provider, enabled, leftOut: string[], order?: string[]): AgentStatus`.
    async fn set_provider_account_pool(
        &self,
        provider: &str,
        enabled: bool,
        left_out: Vec<String>,
        order: Option<Vec<String>>,
    ) -> Result<Value, ServiceError> {
        not_ready()
    }

    /// `setLiveVoiceAccount(accountId: string | null): AgentStatus`.
    async fn set_live_voice_account(&self, account_id: Option<&str>) -> Result<Value, ServiceError> {
        not_ready()
    }

    /// `signOutProvider(provider): AgentStatus`.
    async fn sign_out_provider(&self, provider: &str) -> Result<Value, ServiceError> {
        not_ready()
    }

    /// `providerUsageResets(provider): ProviderUsageResets[]`.
    async fn provider_usage_resets(&self, provider: &str) -> Result<Value, ServiceError> {
        not_ready()
    }

    /// `resetProviderUsage(provider, accountId): ProviderUsageResetOutcome`.
    async fn reset_provider_usage(&self, provider: &str, account_id: &str) -> Result<Value, ServiceError> {
        not_ready()
    }

    // Provider runtimes (PROV-ADMIN `providerRuntimes`, `provider-runtime-manager.ts` wiring in
    // `application-services.ts`).

    /// `updateProviderCli(provider, install, signal, onWait): AgentStatus`: waits until no agent of the provider works
    /// (calls `on_wait` once when it must wait), then runs `install` (it gives the new executable) and starts the
    /// provider again with it. `cancelled` ends when the update is cancelled (the TS `signal`). Not ready: no agent
    /// runs, so `install` runs at once.
    async fn update_provider_cli(
        &self,
        provider: &str,
        install: ProviderCliInstall,
        cancelled: Cancelled,
        on_wait: Box<dyn Fn() + Send + Sync>,
    ) -> Result<(), ServiceError> {
        install();
        Ok(())
    }

    /// `refreshProvider(provider): AgentStatus`: checks one provider again (the Hermes installer after an install).
    async fn refresh_provider(&self, provider: &str) -> Result<Value, ServiceError> {
        not_ready()
    }

    /// `refreshAllAgentRuntimes(timing: "now" | "after-background-work")` (a tool runtime became ready). Not ready:
    /// nothing runs.
    async fn refresh_all_agent_runtimes(&self, timing: &str) -> Result<(), ServiceError> {
        Ok(())
    }

    /// `projectProvidersOn(): ReadonlySet<AgentProvider>`: the providers that a project turns on. Not ready: none.
    async fn project_providers_on(&self) -> Result<Vec<String>, ServiceError> {
        Ok(Vec::new())
    }

    // Slash commands (CLIENT `slashCommands`).

    /// `listSlashCommands(input: SlashCommandChatInput): SlashCommandList`.
    async fn list_slash_commands(&self, input: Value) -> Result<Value, ServiceError> {
        not_ready()
    }

    /// `listResumableSessions(agentId): ResumableSessionList`.
    async fn list_resumable_sessions(&self, agent_id: &str) -> Result<Value, ServiceError> {
        not_ready()
    }

    /// `resumeAgentSession(input: ResumeSessionInput): ResumeSessionResult`.
    async fn resume_agent_session(&self, input: Value) -> Result<Value, ServiceError> {
        not_ready()
    }

    // Voice (VOICE `voice`).

    /// `prepareVoiceRecording(audio: Uint8Array): AttachmentSummary[]`.
    async fn prepare_voice_recording(&self, audio: Vec<u8>) -> Result<Vec<Value>, ServiceError> {
        not_ready()
    }

    /// `startLiveVoice(input: VoiceLiveStart, voice: VoiceName | null, owner?)`: `owner` is the TS `LiveVoiceOwner`
    /// (JSON, `Value::Null` when absent).
    async fn start_live_voice(&self, input: Value, voice: Option<&str>, owner: Value) -> Result<Value, ServiceError> {
        not_ready()
    }

    /// `stopLiveVoice(sessionId, memberId?: string | null)`. Not ready: no session runs, so nothing to stop.
    async fn stop_live_voice(&self, session_id: &str, member_id: Option<&str>) -> Result<(), ServiceError> {
        Ok(())
    }

    // MCP servers (REV-BD `mcpServers`).

    /// `listMcpServers(): McpServerConfig[]`. Not ready: none.
    async fn list_mcp_servers(&self) -> Result<Vec<Value>, ServiceError> {
        Ok(Vec::new())
    }

    /// `enabledMcpServers(): McpServerConfig[]`: the enabled saved servers and the built-in ones (computer use, GitHub).
    /// Not ready: none.
    async fn enabled_mcp_servers(&self) -> Result<Vec<Value>, ServiceError> {
        Ok(Vec::new())
    }

    /// `listMcpSignIns(): McpSignInState[]`. Not ready: none.
    async fn list_mcp_sign_ins(&self) -> Result<Vec<Value>, ServiceError> {
        Ok(Vec::new())
    }

    /// `saveMcpServer(input: SaveMcpServerInput): McpServerConfig[]`.
    async fn save_mcp_server(&self, input: Value) -> Result<Vec<Value>, ServiceError> {
        not_ready()
    }

    /// `removeMcpServer(input: RemoveMcpServerInput): McpServerConfig[]`.
    async fn remove_mcp_server(&self, input: Value) -> Result<Vec<Value>, ServiceError> {
        not_ready()
    }

    /// `setMcpServerEnabled(input: SetMcpServerEnabledInput): McpServerConfig[]`.
    async fn set_mcp_server_enabled(&self, input: Value) -> Result<Vec<Value>, ServiceError> {
        not_ready()
    }

    /// `testMcpServer(input: TestMcpServerInput, options?: TestMcpServerOptions): McpTestResult`.
    async fn test_mcp_server(&self, input: Value, options: Value) -> Result<Value, ServiceError> {
        not_ready()
    }

    /// `signInMcpServer(input: TestMcpServerInput, open?, deepLinkRedirectUrl?): McpTestResult`. `open` (the page
    /// opener) is the caller's: the shell opens the sign-in page.
    async fn sign_in_mcp_server(
        &self,
        input: Value,
        deep_link_redirect_url: Option<&str>,
    ) -> Result<Value, ServiceError> {
        not_ready()
    }

    /// `signInMcpServer(input, openPage, deepLinkRedirectUrl)` for a sign-in that a peer starts on this host (Team API
    /// `mcp-sign-in-v1` and the sign-in relay): `open_page` shows the sign-in page; `deep_link_redirect_url` is the
    /// `codebot://` retry that the peer's device receives (`sign-in-relay-deep-link-v1`).
    async fn sign_in_mcp_server_on_host(
        &self,
        input: Value,
        open_page: OpenExternal,
        deep_link_redirect_url: Option<String>,
    ) -> Result<Value, ServiceError> {
        not_ready()
    }

    /// `signOutMcpServer(input: SignOutMcpServerInput): McpSignInState[]`.
    async fn sign_out_mcp_server(&self, input: Value) -> Result<Vec<Value>, ServiceError> {
        not_ready()
    }

    /// `cancelMcpSignIn(input: CancelMcpSignInInput): void`. Not ready: no sign-in runs, so nothing to cancel.
    async fn cancel_mcp_sign_in(&self, input: Value) -> Result<(), ServiceError> {
        Ok(())
    }

    /// `mcpSignInLink(input: CancelMcpSignInInput): string | null`. Not ready: no sign-in runs, so no link.
    async fn mcp_sign_in_link(&self, input: Value) -> Result<Option<String>, ServiceError> {
        Ok(None)
    }

    /// `receiveMcpSignInAddress(input: CompleteMcpSignInRelayInput): McpSignInAddressOutcome`.
    async fn receive_mcp_sign_in_address(&self, input: Value) -> Result<Value, ServiceError> {
        not_ready()
    }

    async fn receive_mcp_authorization_code(&self, input: Value) -> Result<bool, ServiceError> {
        Ok(false)
    }

    /// `McpOAuthProvider.refuseAuthorization(state)` of the MCP sign-in whose relayed page answered with an error.
    async fn refuse_mcp_authorization(&self, input: Value) -> Result<bool, ServiceError> {
        Ok(false)
    }

    /// `mcpSignInApp(input: McpSignInAppInput): McpSignInAppState`.
    async fn mcp_sign_in_app(&self, input: Value) -> Result<Value, ServiceError> {
        not_ready()
    }

    /// `saveMcpSignInApp(input: SaveMcpSignInAppInput): McpSignInAppState`.
    async fn save_mcp_sign_in_app(&self, input: Value) -> Result<Value, ServiceError> {
        not_ready()
    }

    /// `removeMcpSignInApp(input: McpSignInAppInput): McpSignInAppState`.
    async fn remove_mcp_sign_in_app(&self, input: Value) -> Result<Value, ServiceError> {
        not_ready()
    }

    // Attachments (REV-BD `agentAttachments`, `attachmentImports`).

    /// `prepareAttachments(paths: string[]): AttachmentSummary[]`.
    async fn prepare_attachments(&self, paths: Vec<String>) -> Result<Vec<Value>, ServiceError> {
        not_ready()
    }

    /// `prepareImportedAttachments(paths: string[], data: AttachmentDataInput[]): AttachmentSummary[]`.
    async fn prepare_imported_attachments(
        &self,
        paths: Vec<String>,
        data: Vec<Value>,
    ) -> Result<Vec<Value>, ServiceError> {
        not_ready()
    }

    /// `discardDraftAttachment(id)`.
    async fn discard_draft_attachment(&self, id: &str) -> Result<(), ServiceError> {
        not_ready()
    }

    /// The mailbox's `resolveAttachment(attachmentId)`: `{ path, mimeType, name }` of a draft, a sent or a generated
    /// file, or none (an unknown or deleted one). The attachment channels open, save, zip and read the file at `path`.
    /// Not ready: fails.
    async fn resolve_attachment(&self, attachment_id: &str) -> Result<Option<Value>, ServiceError> {
        not_ready()
    }

    /// `listLocalWorkspaceDirectory(agentId, inputPath): WorkspaceDirectory`.
    async fn list_local_workspace_directory(&self, agent_id: &str, path: &str) -> Result<Value, ServiceError> {
        not_ready()
    }

    /// `resolveLocalWorkspaceFile(agentId, inputPath, { exactPath? }): ResolvedWorkspaceFile`.
    async fn resolve_local_workspace_file(
        &self,
        agent_id: &str,
        path: &str,
        exact_path: bool,
    ) -> Result<Value, ServiceError> {
        not_ready()
    }

    /// `resolveSharedFile(inputPath, { allowDirectory?, followLinks? }): ResolvedSharedFile`.
    async fn resolve_shared_file(
        &self,
        path: &str,
        allow_directory: bool,
        follow_links: bool,
    ) -> Result<Value, ServiceError> {
        not_ready()
    }

    // Replies (PREFS `replies`).

    /// `readTurnStepDetails(agentId, turnId): TurnStepDetails`.
    async fn read_turn_step_details(&self, agent_id: &str, turn_id: &str) -> Result<Value, ServiceError> {
        not_ready()
    }

    // Agent memories (REV-BD `agentMemories`).

    /// `listMemories(agentId): AgentMemory[]`. Not ready: none.
    async fn list_memories(&self, agent_id: &str) -> Result<Vec<Value>, ServiceError> {
        Ok(Vec::new())
    }

    /// `createMemory(input: CreateAgentMemoryInput): AgentMemory`.
    async fn create_memory(&self, input: Value) -> Result<Value, ServiceError> {
        not_ready()
    }

    /// `updateMemory(input: UpdateAgentMemoryInput): AgentMemory`.
    async fn update_memory(&self, input: Value) -> Result<Value, ServiceError> {
        not_ready()
    }

    /// `deleteMemory(input: DeleteAgentMemoryInput)`.
    async fn delete_memory(&self, input: Value) -> Result<(), ServiceError> {
        not_ready()
    }

    /// `clearMemories(agentId)`.
    async fn clear_memories(&self, agent_id: &str) -> Result<(), ServiceError> {
        not_ready()
    }

    /// `setMemoryInclusion(input: SetAgentMemoryInclusionInput): AgentMemorySelectionState`.
    async fn set_memory_inclusion(&self, input: Value) -> Result<Value, ServiceError> {
        not_ready()
    }

    /// `getMemorySelection(agentId): AgentMemorySelectionState`.
    async fn get_memory_selection(&self, agent_id: &str) -> Result<Value, ServiceError> {
        not_ready()
    }

    // Shared tables (REV-BD `sharedTables`).

    /// `listTables(): SharedTable[]`. Not ready: none.
    async fn list_tables(&self) -> Result<Vec<Value>, ServiceError> {
        Ok(Vec::new())
    }

    /// `deleteTable(input: DeleteSharedTableInput)`.
    async fn delete_table(&self, input: Value) -> Result<(), ServiceError> {
        not_ready()
    }

    // Channels (WS `channelFolders`): `readonly channels: ChannelService`.

    /// `channels.store.get(channelId): Channel` (`channel-store.ts`): the channel, or `error.backend.channelNotFound`
    /// ("Channel not found."). Not ready: fails.
    async fn get_channel(&self, channel_id: &str) -> Result<Value, ServiceError> {
        not_ready()
    }

    /// `channels.setFolders(channelId, folders): Channel` (`channel-service.ts`): saves the channel's folders (an
    /// empty list removes `folders`), tells the app windows (`publish`) and the member agents (`memberFoldersChanged`),
    /// one change of a channel at a time. Not ready: fails.
    async fn set_channel_folders(&self, channel_id: &str, folders: Vec<String>) -> Result<Value, ServiceError> {
        not_ready()
    }

    // Channel memories (REV-BD `channelMemories`).

    /// `listChannelMemories(channelId): ChannelMemory[]`. Not ready: none.
    async fn list_channel_memories(&self, channel_id: &str) -> Result<Vec<Value>, ServiceError> {
        Ok(Vec::new())
    }

    /// `createChannelMemory(input: CreateChannelMemoryInput): ChannelMemory`.
    async fn create_channel_memory(&self, input: Value) -> Result<Value, ServiceError> {
        not_ready()
    }

    /// `updateChannelMemory(input: UpdateChannelMemoryInput): ChannelMemory`.
    async fn update_channel_memory(&self, input: Value) -> Result<Value, ServiceError> {
        not_ready()
    }

    /// `deleteChannelMemory(input: DeleteChannelMemoryInput)`.
    async fn delete_channel_memory(&self, input: Value) -> Result<(), ServiceError> {
        not_ready()
    }

    /// `clearChannelMemories(channelId)`.
    async fn clear_channel_memories(&self, channel_id: &str) -> Result<(), ServiceError> {
        not_ready()
    }

    // Agent routines (REV-BD `agentRoutines`). `options`: the TS `RoutineMutationOptions` (`Value::Null` when absent).

    /// `listRoutines(agentId): Routine[]`. Not ready: none.
    async fn list_routines(&self, agent_id: &str) -> Result<Vec<Value>, ServiceError> {
        Ok(Vec::new())
    }

    /// `createRoutine(input: CreateRoutineInput, options?): Routine`.
    async fn create_routine(&self, input: Value, options: Value) -> Result<Value, ServiceError> {
        not_ready()
    }

    /// `updateRoutine(input: UpdateRoutineInput, options?): Routine`.
    async fn update_routine(&self, input: Value, options: Value) -> Result<Value, ServiceError> {
        not_ready()
    }

    /// `deleteRoutine(input: DeleteRoutineInput, options?)`.
    async fn delete_routine(&self, input: Value, options: Value) -> Result<(), ServiceError> {
        not_ready()
    }

    /// `testRoutine(input: TestRoutineInput): RoutineRun`.
    async fn test_routine(&self, input: Value) -> Result<Value, ServiceError> {
        not_ready()
    }

    /// `listRoutineRuns(input: ListRoutineRunsInput, withSkipped?): RoutineRun[]`. Not ready: none.
    async fn list_routine_runs(&self, input: Value, with_skipped: bool) -> Result<Vec<Value>, ServiceError> {
        Ok(Vec::new())
    }

    /// `automationRunCommand(input: TestRoutineInput): string`: the command line that runs the routine from a local
    /// script (`agent:automation-run-command`).
    async fn automation_run_command(&self, input: Value) -> Result<String, ServiceError> {
        not_ready()
    }

    // Channel routines (REV-BD `channelRoutines`).

    /// A due channel routine run goes into its channel as a request (`ChannelRoutineScheduler.#issueEffect`). `run` is
    /// what the core scheduler sends: `id`, `agentId` (the channel id), `routineId`. Not ready: fails.
    async fn enqueue_channel_routine_run(&self, run: Value) -> Result<(), ServiceError> {
        not_ready()
    }

    /// `listChannelRoutines(channelId): ChannelRoutine[]`. Not ready: none.
    async fn list_channel_routines(&self, channel_id: &str) -> Result<Vec<Value>, ServiceError> {
        Ok(Vec::new())
    }

    /// `createChannelRoutine(input: CreateChannelRoutineInput): ChannelRoutine`.
    async fn create_channel_routine(&self, input: Value) -> Result<Value, ServiceError> {
        not_ready()
    }

    /// `updateChannelRoutine(input: UpdateChannelRoutineInput): ChannelRoutine`.
    async fn update_channel_routine(&self, input: Value) -> Result<Value, ServiceError> {
        not_ready()
    }

    /// `deleteChannelRoutine(input: DeleteChannelRoutineInput)`.
    async fn delete_channel_routine(&self, input: Value) -> Result<(), ServiceError> {
        not_ready()
    }

    /// `testChannelRoutine(input: TestChannelRoutineInput): ChannelRoutineRun`.
    async fn test_channel_routine(&self, input: Value) -> Result<Value, ServiceError> {
        not_ready()
    }

    /// `listChannelRoutineRuns(input: ListChannelRoutineRunsInput, withSkipped?): ChannelRoutineRun[]`. Not ready: none.
    async fn list_channel_routine_runs(&self, input: Value, with_skipped: bool) -> Result<Vec<Value>, ServiceError> {
        Ok(Vec::new())
    }

    // The routine records (`AgentService.routineRecords`, `src/backend/routine-records.ts`; REV-BD) and the agent's API
    // keys of its webhook secrets (`hostAgentWebhookKeys(agentApiKeys, ...)`), for the host events
    // (`host-events-service.ts`, SRV2). `owner`: an `EventRoutineOwner` (`{ kind: "agent" | "channel", id }`).

    /// `routineRecords.ownerExists(owner): boolean`. Not ready: no owner.
    async fn routine_owner_exists(&self, owner: Value) -> Result<bool, ServiceError> {
        Ok(false)
    }

    /// `routineRecords.list(owner): OwnedRoutineRecord[]`. Not ready: none.
    async fn list_routine_records(&self, owner: Value) -> Result<Vec<Value>, ServiceError> {
        Ok(Vec::new())
    }

    /// `routineRecords.get(owner, routineId): OwnedRoutineRecord | null`. Not ready: none.
    async fn get_routine_record(&self, owner: Value, routine_id: &str) -> Result<Option<Value>, ServiceError> {
        Ok(None)
    }

    /// `routineRecords.save(owner, routineId | undefined, input: RoutineRecordInput): OwnedRoutineRecord`.
    async fn save_routine_record(
        &self,
        owner: Value,
        routine_id: Option<&str>,
        input: Value,
    ) -> Result<Value, ServiceError> {
        not_ready()
    }

    /// `routineRecords.listRuns(owner, routineId, limit): EventRoutineRun[]`. Not ready: none.
    async fn list_routine_record_runs(
        &self,
        owner: Value,
        routine_id: &str,
        limit: u32,
    ) -> Result<Vec<Value>, ServiceError> {
        Ok(Vec::new())
    }

    /// `routineRecords.changed(owner)`: the owner's routines changed (`stateChanged` / `channelRoutinesChanged`).
    async fn routine_records_changed(&self, owner: Value) {}

    /// `routineRecords.delete(owner, routineId)` (the webhook route is revoked with it).
    async fn delete_routine_record(&self, owner: Value, routine_id: &str) -> Result<(), ServiceError> {
        not_ready()
    }

    /// `routineRecords.test(owner, routineId)`.
    async fn test_routine_record(&self, owner: Value, routine_id: &str) -> Result<(), ServiceError> {
        not_ready()
    }

    /// `routineRecords.receiveWebhook(owner, routineId, event: ReceivedWebhookEvent)`: a `WebhookReceiveResult`
    /// (`{ kind: "started", run }`, `{ kind: "ignored", reason }`, `duplicate`, `gone`, `too-large`, `bad-answer`) or
    /// `{ kind: "unavailable" }` while the routines are held. Not ready: unavailable.
    async fn receive_routine_webhook(
        &self,
        owner: Value,
        routine_id: &str,
        event: Value,
    ) -> Result<Value, ServiceError> {
        Ok(serde_json::json!({ "kind": "unavailable" }))
    }

    /// `agentKeys.save(agentId, name, value)`: the key in the agent's API keys.
    async fn save_agent_webhook_key(&self, agent_id: &str, name: &str, value: &str) -> Result<(), ServiceError> {
        not_ready()
    }

    /// `agentKeys.has(agentId, name): boolean`. Not ready: no key.
    async fn has_agent_webhook_key(&self, agent_id: &str, name: &str) -> Result<bool, ServiceError> {
        Ok(false)
    }

    /// `agentKeys.remove(agentId, name)`. Not ready: nothing to remove.
    async fn remove_agent_webhook_key(&self, agent_id: &str, name: &str) -> Result<(), ServiceError> {
        Ok(())
    }

    // Projects (WF-PORT `projects`, `src/backend/projects/project-service.ts`).

    /// `listTasks(agentId): AgentTasksSnapshot`.
    async fn list_tasks(&self, agent_id: &str) -> Result<Value, ServiceError> {
        not_ready()
    }

    /// `startTask(input: StartAgentTaskInput, sender?: ConversationMessageSender, timezone?): AgentTask`. `sender`:
    /// `Value::Null` when absent.
    async fn start_task(&self, input: Value, sender: Value, timezone: Option<&str>) -> Result<Value, ServiceError> {
        not_ready()
    }

    /// `closeTask(input: AgentTaskInput)`.
    async fn close_task(&self, input: Value) -> Result<(), ServiceError> {
        not_ready()
    }

    /// `reopenTask(input: AgentTaskInput)`.
    async fn reopen_task(&self, input: Value) -> Result<(), ServiceError> {
        not_ready()
    }

    /// `createProjectAgent(input: ProjectAgentCreation): AgentSummary`.
    async fn create_project_agent(&self, input: Value) -> Result<Value, ServiceError> {
        not_ready()
    }

    /// `agentProjectChanged(agentIds)`: the project of these agents changed. Not ready: nothing to do.
    async fn agent_project_changed(&self, agent_ids: Vec<String>) -> Result<(), ServiceError> {
        Ok(())
    }

    /// `attentionThreadIds(): Set<string>`. Not ready: none.
    async fn attention_thread_ids(&self) -> Result<Vec<String>, ServiceError> {
        Ok(Vec::new())
    }

    /// `taskReadStates(memberId, threadIds, options?): Map<string, ConversationReadState>` (a JSON object by thread
    /// id). Not ready: no read states.
    async fn task_read_states(
        &self,
        member_id: &str,
        thread_ids: Vec<String>,
        options: Value,
    ) -> Result<Map<String, Value>, ServiceError> {
        Ok(Map::new())
    }

    /// `providerGloballyOn(provider): boolean`. Not ready: no provider is on.
    async fn provider_globally_on(&self, provider: &str) -> Result<bool, ServiceError> {
        Ok(false)
    }

    /// `setProjectProvidersOn(providers: ReadonlySet<ProviderId>)`.
    async fn set_project_providers_on(&self, providers: Vec<String>) -> Result<(), ServiceError> {
        not_ready()
    }

    /// Not a method of the TypeScript service (there the service is ready when others use it): true when this is the
    /// agent service of the app with its agents loaded, so `listAgents` is the whole list. The projects' `reconcile`
    /// removes project agents that the list does not have, so it waits for this. Not ready: false.
    fn agents_loaded(&self) -> bool {
        false
    }

    /// The mailbox's `routineRunTurns(deliveryId)` (`mailbox-store.ts`, for the routine results): `{ turnIds, waiting }`
    /// of a routine run's delivery, or none. Not ready: fails, so no run is stored without its answer.
    async fn routine_run_turns(&self, delivery_id: &str) -> Result<Option<Value>, ServiceError> {
        not_ready()
    }

    /// The answer text of a turn, as application-services.ts gives the routine results: `latestTurnAnswer` of the
    /// turn's assistant messages (`readTurnAssistantMessages(agentId, turnId)`), or none. Not ready: fails.
    async fn turn_answer(&self, agent_id: &str, turn_id: &str) -> Result<Option<String>, ServiceError> {
        not_ready()
    }

    // Host borrow (SRV1 `hostBorrow`, `host-borrow-service.ts`).

    /// `workingAgentIds(): string[]`. Not ready: no agent works.
    async fn working_agent_ids(&self) -> Result<Vec<String>, ServiceError> {
        Ok(Vec::new())
    }

    /// `workingAgents(): AgentSummary[]`: the agents with a running turn (HEADLESS: the WORKING lines of the local
    /// server child, `reportLocalServerWorkingAgents`). Not ready: no agent works.
    async fn working_agents(&self) -> Vec<Value> {
        Vec::new()
    }

    /// `workBeforeRestart(): string[]`: the agent work that a restart would stop (the restart readiness of the
    /// updater). Not ready: none.
    async fn work_before_restart(&self) -> Vec<String> {
        Vec::new()
    }

    /// The threads that have a running turn now (the browser keeps the tabs of these threads open). Not ready: none.
    async fn running_thread_ids(&self) -> Vec<String> {
        Vec::new()
    }

    fn agent_chat(&self, thread_id: &str) -> Option<AgentChat> {
        None
    }

    /// `interruptAll(): void`: every running turn stops (the menu's "Stop all agents", ⌘.). A turn that does not stop
    /// is logged. Not ready: nothing runs, nothing to stop.
    async fn interrupt_all(&self) {}

    /// `holdRoutines(): void`: new routine runs wait until the restart when idle (SHELL-FEAT `update.rs`). Not
    /// ready: nothing to hold.
    fn hold_routines(&self) {}

    /// `releaseRoutines(): void`: the end of `holdRoutines`. Not ready: nothing to release.
    fn release_routines(&self) {}

    /// The routine timer of the core, for `armRoutines`, `holdRoutines` and `releaseRoutines` (the core gives it when it
    /// starts the timer). Not ready: it is dropped.
    fn set_routine_timer(&self, timer: Arc<dyn RoutineTimerControl>) {}

    /// Whether the agent start of the app has succeeded (application-services.ts `agentInitialization.succeeded`;
    /// until then the restart readiness has the reason `initialization`). Not ready: true, no agent service starts.
    fn initialization_succeeded(&self) -> bool {
        true
    }

    /// `stopTurns(agentIds): number` (how many turns stopped). Not ready: none.
    async fn stop_turns(&self, agent_ids: Vec<String>) -> Result<u32, ServiceError> {
        Ok(0)
    }

    async fn stop_member_turns(&self) -> Result<u32, ServiceError> {
        Ok(0)
    }

    async fn stop_person_work(&self, person_id: &str, agent_ids: Vec<String>) -> Result<(), ServiceError> {
        Err(ServiceError::not_ready())
    }

    /// `personAccountRows()`: the provider account rows of the person (`{ provider, id, label, state, ... }[]`).
    /// Not ready: none.
    async fn person_account_rows(&self) -> Result<Vec<Value>, ServiceError> {
        Ok(Vec::new())
    }

    /// `peopleChanged()`: the people of the host changed. Not ready: nothing to do.
    async fn people_changed(&self) -> Result<(), ServiceError> {
        Ok(())
    }

    // The host (SRV2 `host`, `host-service.ts`; `push-notifications.ts`).

    /// `readTask(agentId, taskId): ConversationSnapshot`.
    async fn read_task(&self, agent_id: &str, task_id: &str) -> Result<Value, ServiceError> {
        not_ready()
    }

    /// `branchTask(input: BranchAgentTaskInput, readerId): AgentTask`.
    async fn branch_task(&self, input: Value, reader_id: &str) -> Result<Value, ServiceError> {
        not_ready()
    }

    /// `listTaskReads(agentId, memberId, options?): AgentTaskReadState[]`. Not ready: none.
    async fn list_task_reads(
        &self,
        agent_id: &str,
        member_id: &str,
        options: Value,
    ) -> Result<Vec<Value>, ServiceError> {
        Ok(Vec::new())
    }

    /// `markTaskRead(input: MarkAgentTaskReadInput, memberId, options?): AgentTaskReadState`.
    async fn mark_task_read(&self, input: Value, member_id: &str, options: Value) -> Result<Value, ServiceError> {
        not_ready()
    }

    /// `adoptConversationReads(sourceMemberId, targetMemberId)`.
    async fn adopt_conversation_reads(
        &self,
        source_member_id: &str,
        target_member_id: &str,
    ) -> Result<(), ServiceError> {
        not_ready()
    }

    // The catalog: CATALOG (`crm`, `skills`, `customAgents`) and CATALOG-B (`marketplaceAgents`, `agentTemplates`,
    // `agentImport`, `leftover`; the TS ports `AgentMarketplaceAgents`, `AgentTemplateAgents`, `AgentImportAgents`,
    // `HermesImportAgents`, `LeftoverAgentsPort`).

    /// `createAgentProfile(input: { name, title?, description, avatarSeed, avatarHue }): AgentSummary`.
    async fn create_agent_profile(&self, input: Value) -> Result<Value, ServiceError> {
        not_ready()
    }

    /// `setAvatar(agentId, image: AvatarImageInput | null): AgentSummary`.
    async fn set_avatar(&self, agent_id: &str, image: Option<AvatarImage>) -> Result<Value, ServiceError> {
        not_ready()
    }

    /// `resolveAvatar(agentId): { path, mimeType, version } | null`. Not ready: none.
    async fn resolve_avatar(&self, agent_id: &str) -> Option<Value> {
        None
    }

    /// `resolveChannelImage(channelId): { path, mimeType, version } | null` (the `codebot-avatar://channel/` scheme of
    /// the shell). Not ready: none.
    async fn resolve_channel_image(&self, channel_id: &str) -> Option<Value> {
        None
    }

    /// `setMarketplaceSource(agentId, source: AgentMarketplaceSource): AgentSummary`.
    async fn set_marketplace_source(&self, agent_id: &str, source: Value) -> Result<Value, ServiceError> {
        not_ready()
    }

    /// `memoryLimit(): number`.
    async fn memory_limit(&self) -> Result<u32, ServiceError> {
        not_ready()
    }

    /// `initializeMemorySelection(agentId)`.
    async fn initialize_memory_selection(&self, agent_id: &str) -> Result<(), ServiceError> {
        not_ready()
    }

    /// The channel service of the agent service (`channels.command(command: ChannelCommand, actor: { id, name }):
    /// Channel`).
    async fn channel_command(&self, command: Value, actor: Value) -> Result<Value, ServiceError> {
        not_ready()
    }

    /// `deleteChannel(channelId)`.
    async fn delete_channel(&self, channel_id: &str) -> Result<(), ServiceError> {
        not_ready()
    }

    /// `getUsage(agentId?): AccountUsage`.
    async fn get_usage(&self, agent_id: Option<&str>) -> Result<Value, ServiceError> {
        not_ready()
    }

    /// `getProviderAccountUsage(): AccountUsage`.
    async fn get_provider_account_usage(&self) -> Result<Value, ServiceError> {
        not_ready()
    }

    /// `notifyCrmChanged()`: the CRM changed (the service emits `{ type: "crm-changed" }`). Synchronous: the CRM calls
    /// it from its database threads, in order. Not ready: nothing to do.
    fn notify_crm_changed(&self) {}

    /// `refreshAgentRuntime(agentId)`: the agent's runtime reads its skills again (the skill service calls it after an
    /// install, a removal or a switch, then emits `{ type: "skills-changed", agentId }` itself). Not ready: nothing to
    /// refresh (the `Effect.void` default of `SkillMarketplaceService`).
    async fn refresh_agent_runtime(&self, agent_id: &str) -> Result<(), ServiceError> {
        Ok(())
    }

    // Workflows (WF-B `workflows`: the dependencies of `createWorkflows` in application-services.ts).

    /// `armRoutines()`: the routine timer looks again for the next due routine or workflow trigger. Synchronous. Not
    /// ready: nothing to arm.
    fn arm_routines(&self) {}

    /// `workflowMediaProviders(): WorkflowMediaProviders`. Not ready: no media service account (`{ sunra: false,
    /// higgsfield: false, accounts: [] }`).
    async fn workflow_media_providers(&self) -> Value {
        serde_json::json!({ "sunra": false, "higgsfield": false, "accounts": [] })
    }

    /// `workflowMediaCredits(only?): WorkflowMediaCredits` (`only`: a catalog source). Not ready: the answer of a
    /// stopping service (`{ sunra: null, higgsfield: null, accounts: null }`).
    async fn workflow_media_credits(&self, only: Option<&str>) -> Result<Value, ServiceError> {
        Ok(serde_json::json!({ "sunra": null, "higgsfield": null, "accounts": null }))
    }

    /// `workflowMediaCatalog(only?): WorkflowMediaCatalog`. Not ready: the answer of a stopping service
    /// (`{ models: [] }`).
    async fn workflow_media_catalog(&self, only: Option<&str>) -> Result<Value, ServiceError> {
        Ok(serde_json::json!({ "models": [] }))
    }

    /// `workflowMediaPrice(request: WorkflowMediaPriceRequest): WorkflowMediaPrice`. Not ready: the answer of a
    /// stopping service (`{ credits: null }`).
    async fn workflow_media_price(&self, request: Value) -> Result<Value, ServiceError> {
        Ok(serde_json::json!({ "credits": null }))
    }

    /// The mailbox's `keepDraft(draftId, types)` as the workflows' `keepPicture` gets it (application-services.ts, which
    /// then marks the storage usage out of date): the kept attachment's id, or `"missing"` / `"type"`. Not ready:
    /// fails.
    async fn keep_workflow_picture(&self, draft_id: &str, types: &[&str]) -> Result<String, ServiceError> {
        not_ready()
    }

    /// `RoutineScheduler.enqueueRun(run)` (routine-scheduler.ts): the due routine run (`{ id, agentId, routineId,
    /// deliveryId, scheduledFor, status }`, the core scheduler's enqueue event) goes into the agent's mailbox (the
    /// usage-limit skip, the routine's thread, `mailbox.enqueue` with a `routine` sender). The core routine consumer
    /// (`crates/core/src/routine_consumer.rs`) calls it and answers the scheduler. Not ready: fails (the consumer stays
    /// off while the agent host has not installed this).
    async fn enqueue_routine_run(&self, run: Value) -> Result<(), ServiceError> {
        not_ready()
    }

    /// What the routine timer reads from the agent side before each pass (`workflows:scheduler.state`):
    /// `{ excludedAgents, usageLimitedAgents, liveRuns }`. Not ready: nothing (the timer keeps its last state).
    async fn routine_scheduler_state(&self) -> Result<Value, ServiceError> {
        not_ready()
    }

    // instanceTransfer (AUTH-B): `InstanceTransferAgents` and `InstanceTransferSettings` of
    // `src/main/instance-transfer-service.ts`. The settings and channel members are not AgentService methods in TS
    // (application-services.ts gives them from other services); they are here so the transfer has one service.

    /// `importRoutineRuns(agentId, routineId, runs: ImportedRoutineRun[]): string[]` (the new run ids). Not ready: fails.
    async fn import_routine_runs(&self, agent_id: &str, routine_id: &str, runs: Vec<Value>) -> Result<Vec<String>, ServiceError> {
        not_ready()
    }

    /// `importChannelRoutineRuns(channelId, routineId, runs: ImportedRoutineRun[]): string[]`. Not ready: fails.
    async fn import_channel_routine_runs(
        &self,
        channel_id: &str,
        routine_id: &str,
        runs: Vec<Value>,
    ) -> Result<Vec<String>, ServiceError> {
        not_ready()
    }

    /// `setAgentHidden(input: SetAgentHiddenInput)`. Not ready: fails.
    async fn set_agent_hidden(&self, input: Value) -> Result<Value, ServiceError> {
        not_ready()
    }

    /// `readTransferHistory(agentId): HistoryThread[]`. Not ready: fails.
    async fn read_transfer_history(&self, agent_id: &str) -> Result<Vec<Value>, ServiceError> {
        not_ready()
    }

    /// `resolveTransferFile(attachmentId): { path, mimeType, name } | null`. Not ready: fails.
    async fn resolve_transfer_file(&self, attachment_id: &str) -> Result<Option<Value>, ServiceError> {
        not_ready()
    }

    /// `importTransferHistory(input: ImportHistoryThreadInput, readerId): void`. Not ready: fails.
    async fn import_transfer_history(&self, input: Value, reader_id: &str) -> Result<(), ServiceError> {
        not_ready()
    }

    /// The channel service's `ids(): string[]`. Not ready: fails.
    async fn channel_ids(&self) -> Result<Vec<String>, ServiceError> {
        not_ready()
    }

    /// The channel service's `setImage(channelId, image: AvatarImageInput | null): Channel`. Not ready: fails.
    async fn set_channel_image(&self, channel_id: &str, image: Option<AvatarImage>) -> Result<Value, ServiceError> {
        not_ready()
    }

    /// The transfer settings' `providersOff(): AgentProviderId[]` (`providerUse.off()`). Not ready: fails.
    async fn providers_off(&self) -> Result<Vec<String>, ServiceError> {
        not_ready()
    }

    /// The transfer settings' `signedInProviders(): AgentProviderId[]` (available, not off, signed in). Not ready:
    /// fails.
    async fn signed_in_providers(&self) -> Result<Vec<String>, ServiceError> {
        not_ready()
    }

    /// The transfer settings' `sidebar(): SidebarLayoutSnapshot` (`sidebarLayout.getSnapshot()`). Not ready: fails.
    async fn sidebar_layout(&self) -> Result<Value, ServiceError> {
        not_ready()
    }

    /// The transfer settings' `mutateSidebar(action: SidebarLayoutAction): SidebarLayoutSnapshot`
    /// (`sidebarLayout.mutate(action, service.sidebarChatIds())`). Not ready: fails.
    async fn mutate_sidebar_layout(&self, action: Value) -> Result<Value, ServiceError> {
        not_ready()
    }

    /// The transfer settings' `routineFlowLinks(agentId): RoutineFlowLink[]`. Not ready: fails.
    async fn routine_flow_links(&self, agent_id: &str) -> Result<Vec<Value>, ServiceError> {
        not_ready()
    }

    /// The transfer settings' `connectRoutineFlow(input: ConnectRoutineFlowInput)`. Not ready: fails.
    async fn connect_routine_flow(&self, input: Value) -> Result<Value, ServiceError> {
        not_ready()
    }

    /// The transfer settings' `routineFlowPositions(agentId): RoutineFlowPosition[]`. Not ready: fails.
    async fn routine_flow_positions(&self, agent_id: &str) -> Result<Vec<Value>, ServiceError> {
        not_ready()
    }

    /// The transfer settings' `saveRoutineFlowPosition(input)`. Not ready: fails.
    async fn save_routine_flow_position(&self, input: Value) -> Result<(), ServiceError> {
        not_ready()
    }

    /// The transfer settings' `customProviders(): CustomProviderSummary[]`. Not ready: fails.
    async fn custom_providers(&self) -> Result<Vec<Value>, ServiceError> {
        not_ready()
    }

    /// The transfer settings' `saveCustomProvider(input: SaveCustomProviderInput)` (`customProviderChanges.save`):
    /// the provider with its models, and no key (`apiKey: null`). Not ready: fails.
    async fn save_custom_provider_settings(&self, input: Value) -> Result<Value, ServiceError> {
        not_ready()
    }

    /// The transfer settings' `customAgents(): CustomAgentSummary[]`. Not ready: fails.
    async fn custom_agents(&self) -> Result<Vec<Value>, ServiceError> {
        not_ready()
    }

    // MSG3 (messaging): the deletion check, the sidebar chat ids and the approvals of a messaging lane.

    /// `ensureAgentDeletable(agentId): void` (the removal's `ensureDeletable`). Not ready: fails.
    async fn ensure_agent_deletable(&self, agent_id: &str) -> Result<(), ServiceError> {
        not_ready()
    }

    /// `sidebarChatIds(): Set<string>`: the channel ids and the agent ids. Not ready: fails.
    async fn sidebar_chat_ids(&self) -> Result<Vec<String>, ServiceError> {
        not_ready()
    }

    /// `respondToApproval(input: RespondToApprovalInput, responder?: ApprovalResponder)` (`responder`: `{ owner,
    /// phone?, person?: { id, canAdminister } }`). Not ready: fails.
    async fn respond_to_approval(&self, input: Value, responder: Option<Value>) -> Result<(), ServiceError> {
        not_ready()
    }

    /// `approvalExecutionThreadId(requestId: string | number): string | undefined`. Not ready: none.
    async fn approval_execution_thread_id(&self, request_id: Value) -> Option<String> {
        None
    }

    async fn messaging_threads(&self, call: &str, input: Value) -> Result<Value, ServiceError> {
        not_ready()
    }

    /// True when only the owner can answer the approval (a chat app cannot). Not ready: false.
    async fn approval_owner_only(&self, request_id: Value) -> bool {
        false
    }

    /// The mailbox's `getDelivery(deliveryId)` as the workflows' `delivery` dependency gives it: `{ status, turnId,
    /// error }` of the delivery, or none. Not ready: none.
    async fn workflow_delivery(&self, delivery_id: &str) -> Option<Value> {
        None
    }

    /// The workflows' `stopDelivery(agentId, deliveryId)` (`stopHandoff` of application-services.ts): a delivery that
    /// has not ended is interrupted (`interrupt(agentId, turnId)`) when its turn runs, else taken out of the queue
    /// (`cancelQueuedMessage(agentId, deliveryId)`). Not ready: fails (the workflows log it and stop the step anyway).
    async fn stop_workflow_delivery(&self, agent_id: &str, delivery_id: &str) -> Result<(), ServiceError> {
        not_ready()
    }

    /// `enqueueRoutineHandoff({ run: { id, routineId, routineName, scheduledFor }, agentId, text, sourcePaths?,
    /// idempotencyKey })`: the delivery id of the hand-off in the agent's queue (the workflows' agent steps). Not
    /// ready: fails (the step fails with `error.workflow.handoffFailed`).
    async fn enqueue_routine_handoff(&self, input: Value) -> Result<String, ServiceError> {
        not_ready()
    }

    /// The mailbox's `resolveAttachment(attachmentId)` as the workflows' `filePath` gives it: the stored file's path,
    /// or none. Not ready: none.
    async fn workflow_attachment_path(&self, attachment_id: &str) -> Option<String> {
        None
    }

    /// `chooseWorkflowModel({ provider, model, effort })`: `{ provider, model, effort }` of the model a workflow step
    /// uses. A failure's message is the step's error. Not ready: fails.
    async fn choose_workflow_model(&self, request: Value) -> Result<Value, ServiceError> {
        not_ready()
    }

    /// `generateWorkflowText({ provider, model, effort, prompt, images, outputSchema? })`: the model's answer. A
    /// failure's message is the step's error. Not ready: fails.
    async fn generate_workflow_text(&self, request: Value) -> Result<String, ServiceError> {
        not_ready()
    }

    /// `generateWorkflowMedia({ kind, provider, model, catalogId, account, specs, prompt, images, voice })`: the
    /// attachment id of the made picture or video. A failure's message is the step's error. Not ready: fails.
    async fn generate_workflow_media(&self, request: Value) -> Result<String, ServiceError> {
        not_ready()
    }

    /// The workflows' `sizePicture(attachmentId, { width, height })` (application-services.ts: the mailbox file cut to
    /// the size, stored as a new generated PNG, the old file deleted): the new attachment id. Not ready: fails (the
    /// workflows log it and keep the picture as it is).
    async fn size_workflow_picture(&self, attachment_id: &str, size: Value) -> Result<String, ServiceError> {
        not_ready()
    }

    /// The workflows' `channelPost` (`service.channels.postNote({ operationId, channelId, author: { id, name }, text
    /// })`): `"posted"`, `"archived"` or `"missing"`. Not ready: fails (the step fails with
    /// `error.workflow.outputChannelFailed`).
    async fn post_workflow_channel_note(&self, input: Value) -> Result<String, ServiceError> {
        not_ready()
    }

    /// The service's `this.emit("event", event, memberId?)` (`#emit` in agent-service.ts): the listeners, and the
    /// renderer for a local event. True when a renderer got it. Not ready: nobody listens, false.
    fn emit_event(&self, event: Value, member_id: Option<&str>) -> bool {
        false
    }

    /// Person accounts (`personAccounts().ownerOf(accountId)`, `src/backend/agent/person-accounts.ts`): the member who
    /// owns a provider account, `None` for an account of the host. Not ready: none (the module's `NO_PEOPLE` source).
    async fn person_account_owner(&self, account_id: &str) -> Option<String> {
        None
    }

    /// Person accounts (`personAccounts().poolOn(memberId, provider)`). Not ready: false (`NO_PEOPLE`).
    async fn person_account_pool_on(&self, member_id: &str, provider: &str) -> bool {
        false
    }

    // CORE3-B `app`, `maintenance`, `storage` (`app-handlers.ts`, `maintenance-service.ts`, `storage-usage.ts`).

    /// `readConversation(agentId): ConversationSnapshot` (the backup of `maintenance:export-data`).
    async fn read_conversation(&self, agent_id: &str) -> Result<Value, ServiceError> {
        not_ready()
    }

    /// `listQueue(agentId): AgentQueue` (`{ deliveries, ... }`; the backup and the diagnostics).
    async fn list_queue(&self, agent_id: &str) -> Result<Value, ServiceError> {
        not_ready()
    }

    /// The mailbox's `listExportAttachments()`: `{ sourcePath, relativePath }[]` of the files the backup copies.
    async fn list_export_attachments(&self) -> Result<Vec<Value>, ServiceError> {
        not_ready()
    }

    /// `setPreferredProvider(provider, model | null)` (`app:save-setup`).
    async fn set_preferred_provider(&self, provider: &str, model: Option<&str>) -> Result<(), ServiceError> {
        not_ready()
    }

    /// The `initializeAgent` hook of `app:save-setup`: `agentInitialization.start()` of `src/main/index.ts` (`app:save-setup`).
    async fn initialize_agent(&self) -> Result<(), ServiceError> {
        not_ready()
    }

    /// The mailbox's `listStoredFiles(): MailboxStoredFile[]` (`storage:get-usage`).
    async fn list_stored_files(&self) -> Result<Vec<Value>, ServiceError> {
        not_ready()
    }

    /// The mailbox's `deleteStoredFile(fileId)` (`storage:delete-file`).
    async fn delete_stored_file(&self, file_id: &str) -> Result<(), ServiceError> {
        not_ready()
    }

    /// The `channelFiles(channelId)` source of the storage scan: `{ attachmentId, messageId }[]` of the files in the
    /// channel's messages, `None` when the channel does not exist. Not ready: none of the channels (`storage:get-usage`
    /// of a channel is refused).
    async fn storage_channel_files(&self, channel_id: &str) -> Result<Option<Vec<Value>>, ServiceError> {
        not_ready()
    }

    /// The `workflowFiles()` source of the storage scan (`workflowFileOwners`): `{ attachmentId, workflow: { id, name,
    /// folder }, createdAt }[]` of the files that workflow runs made. Not ready: none.
    async fn storage_workflow_files(&self) -> Result<Vec<Value>, ServiceError> {
        Ok(Vec::new())
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentChat {
    pub agent_id: String,
    pub side_thread: Option<(String, String)>,
}

/// `AvatarImageInput` (`packages/contracts`): the picture bytes and their type (`image/png`, `image/jpeg`,
/// `image/webp`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AvatarImage {
    pub mime_type: String,
    pub bytes: Vec<u8>,
}

/// The agent service before its owner installs it: every method keeps its default.
pub struct NotReadyAgents;

impl AgentService for NotReadyAgents {}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[tokio::test]
    async fn not_ready_reads_are_empty_and_other_calls_fail() {
        let agents = NotReadyAgents;
        assert_eq!(agents.list_agents().await, Ok(Vec::new()));
        assert_eq!(agents.list_memories("a").await, Ok(Vec::new()));
        assert_eq!(agents.list_routine_runs(json!({ "agentId": "a" }), false).await, Ok(Vec::new()));
        assert_eq!(agents.reload_custom_agents().await.as_deref(), Ok("not-running"));
        assert_eq!(agents.provider_globally_on("codex").await, Ok(false));
        assert_eq!(agents.update_agent(json!({ "id": "a" }), None, false).await, Err(ServiceError::not_ready()));
        assert_eq!(agents.create_memory(json!({})).await, Err(ServiceError::not_ready()));
        assert_eq!(agents.shared_root().await, Err(ServiceError::not_ready()));
        assert!(!agents.agents_loaded());
        assert_eq!(agents.routine_run_turns("d").await, Err(ServiceError::not_ready()));
        assert_eq!(agents.turn_answer("a", "t").await, Err(ServiceError::not_ready()));
        agents.instructions_saving("a", "text")(true);
    }

    #[tokio::test]
    async fn a_custom_definition_is_saved_without_the_agent_service_and_a_credential_is_not() {
        let agents = NotReadyAgents;
        let saved = agents.save_custom_agent(Box::pin(async { Ok(json!({ "id": "custom" })) })).await;
        assert_eq!(saved, Ok(json!({ "id": "custom" })));
        let ran = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let flag = std::sync::Arc::clone(&ran);
        let change = Box::pin(async move {
            flag.store(true, std::sync::atomic::Ordering::SeqCst);
            Ok(())
        });
        assert_eq!(agents.change_provider_credential("codex", change).await, Err(ServiceError::not_ready()));
        assert!(!ran.load(std::sync::atomic::Ordering::SeqCst));
    }

    #[test]
    fn the_methods_are_methods_of_the_typescript_agent_service() {
        let source =
            std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/../../src/backend/agent-service.ts"))
                .unwrap();
        let ours = include_str!("agents.rs");
        let mut checked = 0;
        for line in ours.lines() {
            let Some(rest) = line.trim_start().strip_prefix("/// `") else { continue };
            let Some(name) = rest.split(['(', ':', '`']).next() else { continue };
            if rest[name.len()..].starts_with("://") {
                continue;
            }
            if !name.chars().next().is_some_and(char::is_lowercase) || !name.chars().all(char::is_alphanumeric) {
                continue;
            }
            let defined =
                [format!("  {name}("), format!("  {name}<"), format!("  readonly {name} ="), format!("get {name}()")];
            assert!(defined.iter().any(|needle| source.contains(needle.as_str())), "{name} is not in agent-service.ts");
            checked += 1;
        }
        assert!(checked > 80, "only {checked} methods checked");
    }
}
