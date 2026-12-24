//! The MCP server tools of the router on the Rust host: `#mcpServerTool` (`list_mcp_servers`, `save_mcp_server`,
//! `test_mcp_server`, `set_mcp_server_enabled`, `remove_mcp_server`), `#searchSignIns` (the sign-in hints of a
//! `tool_search`), `#userMcpTool` (antigravity's MCP `tool_call`) and `this.#mcpServers?.list()` / `forAgent(agentId)`.
//!
//! The decisions, texts and redaction are the runtime's [`McpTools`]; this module gives it the host's parts
//! ([`McpHost`]): the MCP gateway of `service_parts::mcp`, the attention registry's approval cards, the conversation
//! and the router's checks of who asked. Header values, environment values and tokens never go to a log or an
//! answer: every text passes the gateway's redaction (`servers.redact`) first.
//!
//! `prepareMcpTest` (start the provider tool runtimes before a test) is not here, as in
//! `service_parts::mcp::test_mcp_server`.
use super::env::{Res, ToolEnv};
use super::host_env::HostEnv;
use super::request::ToolRequest;
use crate::host::AgentHost;
use crate::ports::SharedClient;
use codebot_mcp::Failure;
use codebot_runtime::tools::net::mcp::{
    McpCallAnswer, McpHost, McpProbeOutcome, McpServerConfig, McpSignInState, McpTools, SignInOffer, SystemCard,
    agent_fallback_mcp_servers,
};
use codebot_runtime::tools::net::{Approval, ApprovalOptions, BoxFuture, Decision, NetCtx, NetHandler, NetOutcome};
use codebot_runtime::tools::{ToolCall, ToolError};
use serde_json::Value;
use std::collections::HashSet;
use std::sync::Arc;
use tokio_util::sync::CancellationToken;

fn sign_in_key(url: &str) -> String {
    codebot_mcp::probe::mcp_oauth_account_key(url).unwrap_or_else(|| url.to_string())
}

fn sign_in_shared_with_others(servers: &[McpServerConfig], mcp_server_id: &str, owns: impl Fn(&str) -> bool) -> bool {
    let Some(row) = servers.iter().find(|server| server.id == mcp_server_id) else { return false };
    if row.transport != "http" {
        return false;
    }
    let key = sign_in_key(&row.url);
    servers.iter().any(|server| {
        server.id != mcp_server_id && server.transport == "http" && sign_in_key(&server.url) == key && !owns(&server.id)
    })
}

fn keep_owners(change: Result<Result<(), String>, tokio::task::JoinError>) {
    let failed = match change {
        Ok(Ok(())) => return,
        Ok(Err(_)) => "file",
        Err(_) => "task",
    };
    tracing::warn!(error = failed, "CodeBot could not update who added an MCP server.");
}

fn failure(error: Failure) -> ToolError {
    ToolError::Failed(error.message)
}

/// The host's parts for one tool request.
pub(super) struct HostMcp {
    env: HostEnv,
    /// The provider request (`{ method, id, params, ... }`), for the approval card.
    request: Value,
    /// `request.signal`.
    signal: CancellationToken,
    member: Option<String>,
}

impl HostMcp {
    pub(super) fn new(env: &HostEnv, request: &ToolRequest) -> Self {
        Self {
            env: HostEnv { host: Arc::clone(&env.host), client: env.client.clone() },
            request: request.to_json(),
            signal: request.signal.clone(),
            member: None,
        }
    }

    pub(super) fn behind_turn(env: &HostEnv, request: &ToolRequest, agent_id: &str, turn_id: &str) -> Res<Self> {
        let member = crate::member_rules::member_behind_turn(&env.host, env, agent_id, turn_id)?;
        Ok(Self::new(env, request).for_member(member))
    }

    pub(super) fn member(&self) -> Option<&str> {
        self.member.as_deref()
    }

    fn for_member(mut self, member: Option<String>) -> Self {
        self.member = member;
        self
    }

    fn owned_by_member(&self, mcp_server_id: &str) -> bool {
        match &self.member {
            Some(member) => self.host().member_of_mcp_server(mcp_server_id).as_ref() == Some(member),
            None => true,
        }
    }

    fn require_member_may(&self, config: &McpServerConfig) -> Result<(), ToolError> {
        if self.member.is_none() {
            return Ok(());
        }
        if config.transport != "http" {
            return Err(ToolError::Failed(crate::texts::text("error.team.mcpLocalNotForMembers")));
        }
        if !codebot_mcp::net::names_public_host(&config.url) {
            return Err(ToolError::Failed(crate::texts::text("error.team.mcpPrivateAddressNotForMembers")));
        }
        if !config.id.is_empty() && self.configs().iter().any(|saved| saved.id == config.id) && !self.owned_by_member(&config.id) {
            return Err(ToolError::Failed(crate::texts::text("error.team.mcpServerNotYours")));
        }
        Ok(())
    }

    fn require_member_owns(&self, mcp_server_id: &str) -> Result<(), ToolError> {
        if self.owned_by_member(mcp_server_id) {
            return Ok(());
        }
        Err(ToolError::Failed(crate::texts::text("error.team.mcpServerNotYours")))
    }

    /// Without a provider request: the parts that need no approval (`#searchSignIns`).
    fn detached(env: &HostEnv) -> Self {
        Self {
            env: HostEnv { host: Arc::clone(&env.host), client: env.client.clone() },
            request: Value::Null,
            signal: CancellationToken::new(),
            member: None,
        }
    }

    fn host(&self) -> &Arc<AgentHost> {
        &self.env.host
    }

    fn configs(&self) -> Vec<McpServerConfig> {
        crate::service_parts::mcp::gateway(self.host()).list().unwrap_or_else(|error| {
            tracing::warn!(error = %self.redact(&error.message), "Could not read the MCP servers.");
            Vec::new()
        })
    }

    fn agent(&self, agent_id: &str) -> Option<Value> {
        let store = self.host().store().ok()?;
        store.get(agent_id).map(Value::Object)
    }
}

/// `attention.awaitToolApproval(client, request, { requestId: request.id, ...approval }, options)` as a decision.
pub(super) fn await_approval(
    host: Arc<AgentHost>,
    client: Option<SharedClient>,
    request: Value,
    signal: CancellationToken,
    approval: &Approval,
    options: ApprovalOptions,
) -> BoxFuture<'static, Result<Decision, ToolError>> {
    let mut card = approval.to_json();
    card["requestId"] = request.get("id").cloned().unwrap_or(Value::Null);
    Box::pin(async move {
        let client = client.ok_or_else(|| ToolError::Failed("No client for the tool request.".to_string()))?;
        let decision = crate::attention::await_tool_approval(
            &host,
            &client,
            &request,
            signal.is_cancelled(),
            &card,
            options.always_ask,
            options.owner_only,
        )
        .await
        .map_err(|error| ToolError::Failed(error.message))?;
        // `decision === "accept"`: any other answer is not an approval.
        Ok(match decision.as_str() {
            "accept" => Decision::Accept,
            "cancel" => Decision::Cancel,
            _ => Decision::Decline,
        })
    })
}

impl McpHost for HostMcp {
    fn has_servers(&self) -> bool {
        true
    }

    fn list(&self) -> Vec<McpServerConfig> {
        self.configs().into_iter().filter(|config| self.owned_by_member(&config.id)).collect()
    }

    fn built_in(&self) -> Vec<McpServerConfig> {
        if self.member.is_some() {
            return Vec::new();
        }
        crate::service_parts::mcp::gateway(self.host()).built_in().unwrap_or_default()
    }

    fn sign_ins(&self) -> Vec<McpSignInState> {
        let states = crate::service_parts::mcp::gateway(self.host()).sign_ins().unwrap_or_default();
        states
            .iter()
            .filter_map(|state| {
                Some(McpSignInState {
                    mcp_server_id: state.get("mcpServerId")?.as_str()?.to_string(),
                    signed_in: state.get("signedIn").and_then(Value::as_bool).unwrap_or(false),
                    needs_sign_in: state.get("needsSignIn").and_then(Value::as_bool),
                })
            })
            .collect()
    }

    fn sign_in_failure(&self, config: &McpServerConfig) -> Option<String> {
        crate::service_parts::mcp::gateway(self.host()).sign_in_failure(&config.url)
    }

    fn save<'a>(&'a self, config: &'a McpServerConfig) -> BoxFuture<'a, Result<(), ToolError>> {
        let gateway = crate::service_parts::mcp::gateway(self.host());
        Box::pin(async move {
            self.require_member_may(config)?;
            gateway.save(config).await.map(|_| ()).map_err(failure)
        })
    }

    fn set_enabled<'a>(&'a self, mcp_server_id: &'a str, enabled: bool) -> BoxFuture<'a, Result<(), ToolError>> {
        let gateway = crate::service_parts::mcp::gateway(self.host());
        Box::pin(async move {
            self.require_member_owns(mcp_server_id)?;
            if enabled && let Some(config) = self.configs().iter().find(|config| config.id == mcp_server_id) {
                self.require_member_may(config)?;
            }
            gateway.set_enabled(mcp_server_id, enabled).await.map(|_| ()).map_err(failure)
        })
    }

    fn remove<'a>(&'a self, mcp_server_id: &'a str) -> BoxFuture<'a, Result<(), ToolError>> {
        let gateway = crate::service_parts::mcp::gateway(self.host());
        Box::pin(async move {
            self.require_member_owns(mcp_server_id)?;
            gateway.remove(mcp_server_id).await.map(|_| ()).map_err(failure)
        })
    }

    fn inspect<'a>(&'a self, config: &'a McpServerConfig, tested: bool) -> BoxFuture<'a, Result<McpProbeOutcome, ToolError>> {
        let gateway = crate::service_parts::mcp::gateway(self.host());
        Box::pin(async move {
            self.require_member_may(config)?;
            crate::service_parts::mcp::prepare_test(self.host(), config).await;
            let outcome = gateway.inspect(config, tested).await.map_err(failure)?;
            McpProbeOutcome::from_json(&outcome.to_json())
                .ok_or_else(|| ToolError::Failed("The MCP server test gave no answer.".to_string()))
        })
    }

    fn sign_in_offer<'a>(&'a self, config: &'a McpServerConfig) -> BoxFuture<'a, SignInOffer> {
        let gateway = crate::service_parts::mcp::gateway(self.host());
        Box::pin(async move {
            match gateway.sign_in_offer(config).await {
                "offered" => SignInOffer::Offered,
                "refused" => SignInOffer::Refused,
                _ => SignInOffer::None,
            }
        })
    }

    fn redact(&self, text: &str) -> String {
        crate::service_parts::mcp::redact(self.host(), text)
    }

    fn for_agent(&self, agent_id: &str) -> Vec<McpServerConfig> {
        servers_for_agent(self.host(), agent_id)
    }

    fn allows_agent(&self, mcp_server_id: &str, agent_id: &str) -> bool {
        crate::service_parts::mcp::allows_agent(self.host(), mcp_server_id, agent_id)
    }

    fn call_tool<'a>(
        &'a self,
        config: &'a McpServerConfig,
        name: &'a str,
        arguments: &'a Value,
    ) -> BoxFuture<'a, Result<McpCallAnswer, ToolError>> {
        let gateway = crate::service_parts::mcp::gateway(self.host());
        Box::pin(async move {
            crate::service_parts::mcp::prepare_test(self.host(), config).await;
            Ok(match gateway.call_tool(config, name, arguments).await.map_err(failure)? {
                codebot_mcp::probe::CallOutcome::Result(result) => McpCallAnswer::Result(result),
                codebot_mcp::probe::CallOutcome::Error { error, .. } => McpCallAnswer::Error(error),
            })
        })
    }

    fn computer_use_enabled(&self, agent_id: &str) -> bool {
        self.agent(agent_id).is_some_and(|agent| codebot_runtime::thread_lifecycle::provider::computer_use_enabled(&agent))
    }

    fn public_thread_id(&self, agent_id: &str, thread_id: &str) -> String {
        self.env.public_thread_id(agent_id, thread_id).unwrap_or_else(|_| thread_id.to_string())
    }

    fn await_tool_approval<'a>(
        &'a self,
        approval: Approval,
        options: ApprovalOptions,
    ) -> BoxFuture<'a, Result<Decision, ToolError>> {
        await_approval(
            Arc::clone(self.host()),
            self.env.client.clone(),
            self.request.clone(),
            self.signal.clone(),
            &approval,
            options,
        )
    }

    fn requested_by_person(&self, agent_id: &str, turn_id: &str, thread_id: &str) -> bool {
        super::turn::requested_by_person_in(&self.env, agent_id, turn_id, thread_id).unwrap_or(false)
    }

    fn messaging_link_for_thread(&self, thread_id: &str) -> bool {
        self.env.link_for_thread(thread_id).is_ok_and(|link| link.is_some())
    }

    fn channel_for_thread(&self, thread_id: &str) -> Option<String> {
        self.env.channel_for_thread(thread_id).ok().flatten()
    }

    fn local_request_holds<'a>(
        &'a self,
        channel_id: &'a str,
        agent_id: &'a str,
        turn_id: &'a str,
        token: &'a str,
    ) -> BoxFuture<'a, bool> {
        let holds = super::channel_agent::local_request_holds(&self.env, channel_id, agent_id, turn_id, token).unwrap_or(false);
        Box::pin(std::future::ready(holds))
    }

    fn turn_has_card(&self, agent_id: &str, thread_id: &str, turn_id: &str, item_type: &str) -> bool {
        let Ok(snapshot) = self.env.ensure_snapshot(agent_id, thread_id) else { return false };
        snapshot.get("messages").and_then(Value::as_array).is_some_and(|messages| {
            messages.iter().any(|message| {
                message.get("turnId").and_then(Value::as_str) == Some(turn_id)
                    && message.get("itemType").and_then(Value::as_str) == Some(item_type)
            })
        })
    }

    fn post_system_card(&self, agent_id: &str, thread_id: &str, turn_id: &str, card: SystemCard) -> Result<(), ToolError> {
        super::cards::post_system_card(
            &self.env,
            agent_id,
            thread_id,
            turn_id,
            &card.item_type,
            &card.text,
            &card.event_type,
            card.detail,
        )
    }

    fn record_mcp_server_adder<'a>(
        &'a self,
        agent_id: &'a str,
        turn_id: &'a str,
        config: &'a McpServerConfig,
    ) -> BoxFuture<'a, ()> {
        Box::pin(async move {
            let Some(owners) = self.host().mcp_server_owners() else { return };
            if let Some(member) = self.member.clone() {
                let id = config.id.clone();
                keep_owners(tokio::task::spawn_blocking(move || owners.add(&id, &member)).await);
                return;
            }
            let person_id = match super::turn::turn_requesters_in(&self.env, agent_id, turn_id) {
                Ok(requesters) if requesters.len() == 1 => requesters[0].clone(),
                Ok(_) => return,
                Err(error) => {
                    tracing::warn!(error = %self.redact(&error.to_string()), "CodeBot could not update who added an MCP server.");
                    return;
                }
            };
            if !self.env.remote_person(&person_id).unwrap_or(false) {
                return;
            }
            let servers = self.configs();
            if sign_in_shared_with_others(&servers, &config.id, |id| owners.added_by(id, &person_id)) {
                return;
            }
            let id = config.id.clone();
            keep_owners(tokio::task::spawn_blocking(move || owners.add(&id, &person_id)).await);
        })
    }

    fn mcp_server_owners_removed<'a>(&'a self, mcp_server_id: &'a str) -> BoxFuture<'a, ()> {
        Box::pin(async move {
            let Some(owners) = self.host().mcp_server_owners() else { return };
            let id = mcp_server_id.to_string();
            keep_owners(tokio::task::spawn_blocking(move || owners.remove(&id)).await);
        })
    }

    fn register_secret_values(&self, values: &[String]) {
        for value in values {
            self.host().parts().register_secret_value(value);
        }
    }

    fn redact_text(&self, text: &str) -> String {
        self.host().parts().redact_text(text)
    }

    fn env_var(&self, name: &str) -> Option<String> {
        std::env::var(name).ok()
    }

    fn relays_mcp_server(&self, _thread_id: &str, _config: &McpServerConfig) -> Option<bool> {
        // The provider clients of the Rust host have no MCP relay (`client.relaysMcpServer` is `undefined`).
        None
    }

    fn call_relayed_mcp_tool<'a>(
        &'a self,
        _thread_id: &'a str,
        _config: &'a McpServerConfig,
        _tool: &'a str,
        _arguments: &'a Value,
    ) -> BoxFuture<'a, Result<Option<McpCallAnswer>, ToolError>> {
        Box::pin(std::future::ready(Ok(None)))
    }
}

/// `forAgent(agentId)`: `agentFallbackMcpServers(enabledMcpServers(agentId), savedIds, agent)`; an unknown agent counts
/// as `{ access: "workspace" }`.
pub(crate) fn servers_for_agent(host: &Arc<AgentHost>, agent_id: &str) -> Vec<McpServerConfig> {
    let enabled: Vec<McpServerConfig> = crate::service_parts::mcp::enabled_mcp_servers(host, Some(agent_id))
        .unwrap_or_else(|error| {
            tracing::warn!(error = %crate::service_parts::mcp::redact(host, &error.message), "Could not read the MCP servers of an agent.");
            Vec::new()
        })
        .iter()
        .filter_map(McpServerConfig::from_json)
        .collect();
    let saved: HashSet<String> =
        crate::service_parts::mcp::gateway(host).list().unwrap_or_default().into_iter().map(|config| config.id).collect();
    let agent = host.store().ok().and_then(|store| store.get(agent_id)).map(Value::Object);
    let (workspace_access, computer_use) = match &agent {
        Some(agent) => (
            crate::engine_routes::workspace::workspace_access_enforced(agent),
            codebot_runtime::thread_lifecycle::provider::computer_use_enabled(agent),
        ),
        None => (true, true),
    };
    agent_fallback_mcp_servers(&enabled, &saved, workspace_access, computer_use)
}

/// `this.#mcpServers?.list()` as JSON.
pub(super) fn list_json(host: &Arc<AgentHost>) -> Res<Vec<Value>> {
    crate::service_parts::mcp::list_mcp_servers(host).map_err(|error| ToolError::Failed(error.message))
}

/// `this.#mcpServers?.forAgent(agentId)` as JSON.
pub(super) fn for_agent_json(host: &Arc<AgentHost>, agent_id: &str) -> Vec<Value> {
    servers_for_agent(host, agent_id).iter().map(McpServerConfig::to_json).collect()
}

fn tool_call(params: &Value) -> ToolCall {
    let text = |key: &str| params.get(key).and_then(Value::as_str).unwrap_or_default();
    ToolCall {
        thread_id: text("threadId").to_string(),
        turn_id: text("turnId").to_string(),
        call_id: text("callId").to_string(),
        owner_agent_id: params.get("ownerAgentId").and_then(Value::as_str).map(str::to_string),
        namespace: params.get("namespace").and_then(Value::as_str).map(str::to_string),
        tool: text("tool").to_string(),
        arguments: params.get("arguments").cloned(),
    }
}

/// `#mcpServerTool(client, request, params)`.
pub(super) async fn mcp_server_tool(env: &HostEnv, request: &ToolRequest, params: &Value) -> Res<Value> {
    let call = tool_call(params);
    let agent_id = env.agent_for_thread(&call.thread_id)?;
    let host = match agent_id.as_deref() {
        Some(agent_id) => HostMcp::behind_turn(env, request, agent_id, &call.turn_id)?,
        None => HostMcp::new(env, request),
    };
    let tools = McpTools::new(Arc::new(host));
    let ctx = NetCtx { call: &call, sender: agent_id.as_deref(), cancel: &request.signal };
    let answer = tools.handle(ctx).await?;
    Ok(answer.unwrap_or_else(|| {
        codebot_runtime::tools::tool_failure(&codebot_runtime::tools::net::source_text("error.agent.toolRequestInvalid", &[]))
    }))
}

/// `#searchSignIns(agentId, params)`.
pub(super) async fn search_sign_ins(env: &HostEnv, agent_id: &str, params: &Value) -> Vec<Value> {
    let call = tool_call(params);
    if call.tool != "tool_search" {
        return Vec::new();
    }
    let tools = McpTools::new(Arc::new(HostMcp::detached(env)));
    tools.search_sign_ins(agent_id, &call).await
}

/// `#userMcpTool(client, request, params)`: the answer, or `None` when the call names no tool of the agent's servers
/// (or the provider stopped waiting).
pub(super) async fn user_mcp_tool(env: &HostEnv, request: &ToolRequest, params: &Value) -> Res<Option<Value>> {
    let call = tool_call(params);
    let agent_id = env.agent_for_thread(&call.thread_id)?;
    let tools = McpTools::new(Arc::new(HostMcp::new(env, request)));
    match tools.user_mcp_tool(&call, agent_id.as_deref(), &request.signal).await {
        None | Some(NetOutcome::Cancelled | NetOutcome::NotHandled) => Ok(None),
        Some(NetOutcome::Answer(answer)) => Ok(Some(answer)),
        Some(NetOutcome::Error(message)) => Err(ToolError::Failed(message)),
    }
}
