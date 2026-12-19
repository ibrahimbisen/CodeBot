//! `codebot.suggest_marketplace_app`: the status of a Marketplace app for the agent's task (connected, no agent,
//! unreadable keys) or a suggestion card in the chat. The tool is the runtime's [`MarketplaceTools`]; this module is
//! its [`MarketplaceHost`] on the agent host.
//!
//! The GitHub and password manager connections and the readable keys of a chat app come from the app's messaging
//! service ([`super::messaging::AppMessaging`]); without it, nothing counts as connected.
//!
//! The status of an installed app server (`marketplaceAppStatus`) is the runtime's [`McpTools`] over the host's MCP
//! gateway ([`super::mcp_servers`]). The installed server of an app (`marketplaceAppServer(appId)`) is the saved MCP
//! server that matches the one catalog server of the slug; the catalog comes from the app.
use super::env::{Res, ToolEnv, gap};
use super::host_env::HostEnv;
use super::messaging::{AppMessaging, app_messaging, connections};
use super::request::ToolRequest;
use crate::host::AgentHost;
use codebot_runtime::tools::net::marketplace::{
    MarketplaceAppServer, MarketplaceHost, MarketplaceTools, MessagingConnection,
};
use codebot_runtime::tools::net::mcp::{McpServerConfig, McpTools, SystemCard};
use codebot_runtime::tools::net::{NetCtx, NetHandler};
use codebot_runtime::tools::{ToolCall, ToolError};
use serde_json::Value;
use std::sync::Arc;

/// One `suggest_marketplace_app` call: the answer, or the failure that the router lets escape.
pub async fn handle(env: &HostEnv, request: &ToolRequest, params: &Value, sender: &str) -> Res<Value> {
    let Some(call) = ToolCall::from_json(params) else {
        return Err(ToolError::Failed("Invalid dynamic tool request.".to_string()));
    };
    let servers = super::mcp_servers::HostMcp::behind_turn(env, request, sender, &call.turn_id)?;
    let member = servers.member().map(str::to_string);
    let host = HostMarketplace { host: Arc::clone(env.host()), app: app_messaging(env.host()), member };
    let mcp = McpTools::new(Arc::new(servers));
    let tools = MarketplaceTools::new(Arc::new(host), Some(Arc::new(mcp)));
    let ctx = NetCtx { call: &call, sender: Some(sender), cancel: &request.signal };
    match tools.handle(ctx).await? {
        Some(answer) => Ok(answer),
        None => gap("marketplace.tool"),
    }
}

/// [`MarketplaceHost`] on the agent host.
struct HostMarketplace {
    host: Arc<AgentHost>,
    app: Option<Arc<dyn AppMessaging>>,
    member: Option<String>,
}

impl HostMarketplace {
    fn env(&self) -> HostEnv {
        HostEnv::detached(&self.host)
    }
}

impl MarketplaceHost for HostMarketplace {
    fn github_connected(&self) -> bool {
        self.app.as_ref().is_some_and(|app| app.github_connected())
    }

    fn password_manager_connected(&self, manager: &str) -> bool {
        self.app.as_ref().is_some_and(|app| app.password_manager_connected(manager))
    }

    fn messaging_connections(&self) -> Vec<MessagingConnection> {
        connections(&self.host)
            .into_iter()
            .map(|row| MessagingConnection {
                connection_id: row.connection_id,
                platform: row.platform,
                enabled: row.enabled,
                last_error_code: row.last_error_code,
                orchestrator_agent_id: row.orchestrator_agent_id,
            })
            .collect()
    }

    fn messaging_keys_unreadable(&self, connection_id: &str) -> bool {
        self.app.as_ref().is_some_and(|app| app.keys_unreadable(connection_id))
    }

    fn agent_ids(&self) -> Vec<String> {
        self.env()
            .list_agents()
            .unwrap_or_default()
            .iter()
            .filter_map(|agent| agent.get("id").and_then(Value::as_str).map(str::to_string))
            .collect()
    }

    /// `marketplaceAppServer(appId)`: the one catalog server of the slug and the saved MCP server that matches it.
    fn marketplace_app_server(&self, app_id: &str) -> Option<MarketplaceAppServer> {
        let listed: Vec<_> =
            self.app.as_ref()?.catalog_plugin_servers().into_iter().filter(|server| server.slug == app_id).collect();
        let [server] = listed.as_slice() else { return None };
        let saved = crate::service_parts::mcp::gateway(&self.host)
            .list()
            .inspect_err(|error| tracing::warn!(error = %self.host.redact_mcp(&error.message), "Could not read the MCP servers."))
            .ok()?;
        let home = self.host.home().display().to_string();
        let mine = |config: &McpServerConfig| {
            self.member.is_none() || self.host.member_of_mcp_server(&config.id) == self.member
        };
        let config = saved.into_iter().filter(mine).find(|config| {
            codebot_catalog::plugins::catalog_plugin_slug(&catalog_config(config), &listed, &home).as_deref() == Some(app_id)
        })?;
        Some(MarketplaceAppServer { config, setup_steps: server.setup_steps.clone() })
    }

    fn public_thread_id(&self, agent_id: &str, thread_id: &str) -> String {
        self.env().public_thread_id(agent_id, thread_id).unwrap_or_else(|_| thread_id.to_string())
    }

    fn turn_delivery_count(&self, agent_id: &str, turn_id: &str) -> usize {
        self.env().find_deliveries_by_turn(agent_id, turn_id).map_or(0, |deliveries| deliveries.len())
    }

    fn open_teammate_request_count(&self, agent_id: &str, turn_id: &str) -> usize {
        self.env().open_teammate_request_ids(agent_id, turn_id).map_or(0, |ids| ids.len())
    }

    fn channel_for_thread(&self, thread_id: &str) -> Option<String> {
        self.env().channel_for_thread(thread_id).ok().flatten()
    }

    fn post_system_card(&self, agent_id: &str, thread_id: &str, turn_id: &str, card: SystemCard) -> Result<(), ToolError> {
        super::cards::post_system_card(
            &self.env(),
            agent_id,
            thread_id,
            turn_id,
            &card.item_type,
            &card.text,
            &card.event_type,
            card.detail,
        )
    }
}

/// The fields of a saved MCP server that `catalogPluginSlug` compares.
fn catalog_config(config: &McpServerConfig) -> codebot_catalog::plugins::McpServerConfig {
    codebot_catalog::plugins::McpServerConfig {
        name: config.name.clone(),
        transport: config.transport.clone(),
        command: config.command.clone(),
        args: config.args.clone(),
        url: config.url.clone(),
    }
}
