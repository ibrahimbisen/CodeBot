//! `mcpServers` (`IPC_ENDPOINTS.mcpServers`), owner REV-BD. Electron: `src/main/ipc/mcp-server-handlers.ts`. The
//! checks, the local calls (the agent service's MCP methods, the access store) and the routes of other servers are in
//! `crate::agent_groups::mcp_servers`.
//!
//! How to add a channel: `docs/rust-migration/status/tauri-ipc.md`, "How to add a channel".
use super::{Context, Group};
use codebot_bridge::server::Registry;
use super::provider_admin::{provider_admin, sign_in_relay};
use crate::agent_groups::claude_mcp::ClaudeMcp;
use crate::agent_groups::mcp_access::McpAccessStore;
use crate::agent_groups::mcp_servers::{McpServers, McpToolRuntimes, TOOL_RUNTIME_TEST_WAIT};
use codebot_bridge::protocol::RpcError;
use codebot_bridge::server::Call;
use codebot_mcp::js::JsRecord;
use codebot_mcp::shapes::{McpToolRuntimes as ShapeRuntimes, Platform, needs_managed_runtime};
use codebot_provider_admin::admin::ProviderAdmin;
use codebot_provider_admin::manager::BoxFuture;
use codebot_runtime::tools::net::mcp::McpServerConfig;
use serde_json::Value;
use std::path::Path;
use std::sync::Arc;

/// Every channel is scoped to a server, and the handler sends a call for another server there itself (`remote`).
pub const GROUP: Group = Group {
    name: "mcpServers",
    requests: &[
        "servers:mcp:list",
        "servers:mcp:save",
        "servers:mcp:remove",
        "servers:mcp:set-enabled",
        "servers:mcp:test",
        "servers:mcp:sign-in",
        "servers:mcp:sign-in-page",
        "servers:mcp:sign-in-relay",
        "servers:mcp:open-sign-in-relay",
        "servers:mcp:complete-sign-in-relay",
        "servers:mcp:cancel-sign-in",
        "servers:mcp:copy-sign-in-link",
        "servers:mcp:sign-out",
        "servers:mcp:list-sign-ins",
        "servers:mcp:sign-in-app",
        "servers:mcp:save-sign-in-app",
        "servers:mcp:remove-sign-in-app",
        "servers:mcp:get-access",
        "servers:mcp:set-access",
        "servers:mcp:claude-list",
        "servers:mcp:claude-set-enabled",
        "servers:mcp:claude-import",
    ],
    remote: &[
        "servers:mcp:list",
        "servers:mcp:save",
        "servers:mcp:remove",
        "servers:mcp:set-enabled",
        "servers:mcp:test",
        "servers:mcp:sign-in",
        "servers:mcp:sign-in-page",
        "servers:mcp:sign-in-relay",
        "servers:mcp:open-sign-in-relay",
        "servers:mcp:complete-sign-in-relay",
        "servers:mcp:cancel-sign-in",
        "servers:mcp:copy-sign-in-link",
        "servers:mcp:sign-out",
        "servers:mcp:list-sign-ins",
        "servers:mcp:sign-in-app",
        "servers:mcp:save-sign-in-app",
        "servers:mcp:remove-sign-in-app",
        "servers:mcp:get-access",
        "servers:mcp:set-access",
    ],
    events: &[],
    register,
};

/// The one MCP access store of the app (`<data>/codebot-mcp-access-v1.json`), loaded at its first use as Electron loads
/// it at the start (`mcpAccessStore.load()`). The agent host reads [`McpAccessStore::allows_agent`] from here
/// (`mcpAgentAccess` of the host options).
pub fn mcp_access_store(context: &Context) -> Arc<McpAccessStore> {
    context.shared(|context| {
        let store = McpAccessStore::new(&context.user_data);
        if !store.load() {
            tracing::warn!("the MCP access file does not read; no agent gets an MCP server until an admin saves one");
        }
        store
    })
}

/// `providerRuntimes.mcpToolRuntimes()`: the folder of the app's Bun and `npx` as its `bunx`, once Bun is ready. The
/// catalog apps (`setCatalogNpxApps`) are not known here, so no server is a catalog app (`catalogCommand` answers
/// `null`).
fn shape_runtimes(bin_directory: Option<&Path>, bunx: Option<&Path>) -> ShapeRuntimes {
    let (Some(directory), Some(bunx)) = (bin_directory, bunx) else { return ShapeRuntimes::none() };
    let mut aliases = JsRecord::new();
    aliases.set("npx", &bunx.to_string_lossy());
    ShapeRuntimes {
        bin_directories: vec![directory.to_string_lossy().into_owned()],
        command_aliases: aliases,
        catalog_command: None,
    }
}

/// The app's tool runtimes (`providerRuntimes` of Electron) as the MCP channels use them.
struct ProviderToolRuntimes(Arc<ProviderAdmin>);

impl McpToolRuntimes for ProviderToolRuntimes {
    /// `Effect.runFork(providerRuntimes.ensureToolRuntimes())`.
    fn start(&self) {
        let admin = Arc::clone(&self.0);
        tokio::spawn(async move { admin.runtimes().ensure_tool_runtimes().await });
    }

    /// `prepareToolRuntimeForTest`: a server that needs the app's Bun waits up to a minute for it; a failure or the
    /// time limit is ignored.
    fn prepare_for_test(&self, config: Value) -> BoxFuture<()> {
        let admin = Arc::clone(&self.0);
        Box::pin(async move {
            let Some(config) = McpServerConfig::from_json(&config) else { return };
            let runtimes = admin.runtimes().tool_runtimes();
            let tools = shape_runtimes(runtimes.bin_directory.as_deref(), runtimes.bunx.as_deref());
            if !matches!(needs_managed_runtime(&config, &tools, &Platform::current()).await, Ok(true)) {
                return;
            }
            let _ = tokio::time::timeout(TOOL_RUNTIME_TEST_WAIT, admin.runtimes().ensure_tool_runtimes_ready()).await;
        })
    }
}

pub const RECEIVE_AUTHORIZATION_CODE: &str = "mcp:oauth.receiveAuthorizationCode";

pub fn claude_mcp(context: &Context) -> Arc<ClaudeMcp> {
    context.shared(|context| ClaudeMcp::new(context.services.clone(), &context.user_data))
}

fn register_claude(registry: &mut Registry, context: &Context) {
    let claude = claude_mcp(context);
    for method in ["servers:mcp:claude-list", "servers:mcp:claude-set-enabled", "servers:mcp:claude-import"] {
        let claude = Arc::clone(&claude);
        registry.register(method, move |call: Call| {
            let claude = Arc::clone(&claude);
            async move {
                let answer = match call.method.as_str() {
                    "servers:mcp:claude-list" => Ok(claude.list().await),
                    "servers:mcp:claude-set-enabled" => claude.set_enabled(&call.params).await,
                    _ => claude.import(&call.params).await,
                };
                answer.map_err(RpcError::internal)
            }
        });
    }
}

fn register(registry: &mut Registry, context: &Context) {
    register_claude(registry, context);
    let channels = Arc::new(McpServers::new(
        context.services.clone(),
        mcp_access_store(context),
        Arc::new(ProviderToolRuntimes(provider_admin(context))),
        sign_in_relay(context),
    ));
    let services = context.services.clone();
    registry.register(RECEIVE_AUTHORIZATION_CODE, move |call: Call| {
        let services = services.clone();
        async move {
            let received = services.agents().receive_mcp_authorization_code(call.params).await.map_err(RpcError::from)?;
            Ok(serde_json::json!({ "received": received }))
        }
    });
    for method in GROUP.requests.iter().filter(|method| !method.starts_with("servers:mcp:claude-")) {
        let channels = Arc::clone(&channels);
        registry.register(method, move |call: Call| {
            let channels = Arc::clone(&channels);
            async move {
                match channels.call(&call.method, &call.params).await {
                    Some(answer) => answer.map_err(RpcError::from),
                    None => Err(RpcError::internal(format!("{} is not an MCP server channel.", call.method))),
                }
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_tool_runtimes_alias_npx_once_bun_is_ready() {
        assert!(shape_runtimes(None, None).bin_directories.is_empty());
        assert!(shape_runtimes(Some(Path::new("/r/bin")), None).command_aliases.get("npx").is_none());
        let ready = shape_runtimes(Some(Path::new("/r/bin")), Some(Path::new("/r/bin/bunx")));
        assert_eq!(ready.bin_directories, ["/r/bin"]);
        assert_eq!(ready.command_aliases.get("npx"), Some("/r/bin/bunx"));
        assert!(ready.catalog_command.is_none());
    }

    /// The channels of the user's Claude Code MCP setup (`register_claude`), answered here only; not yet sent on to a
    /// joined server.
    const CLAUDE_CHANNELS: [&str; 3] = ["servers:mcp:claude-list", "servers:mcp:claude-set-enabled", "servers:mcp:claude-import"];

    /// W-13: every MCP channel of the service is answered here and sent on to a joined server, so the shell does not
    /// refuse a call with another `serverId` (`routes_remote`).
    #[test]
    fn every_mcp_channel_is_scoped_and_routed_to_its_server() {
        let service: Vec<&str> = GROUP.requests.iter().copied().filter(|method| !CLAUDE_CHANNELS.contains(method)).collect();
        assert_eq!(GROUP.requests[service.len()..], CLAUDE_CHANNELS);
        assert_eq!(service, crate::agent_groups::mcp_servers::METHODS);
        assert_eq!(GROUP.remote, service);
        for method in GROUP.remote {
            assert!(crate::channels::routes_remote(method), "{method} is not routed to its server");
        }
    }
}
