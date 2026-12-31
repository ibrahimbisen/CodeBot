use std::collections::HashSet;
use std::sync::{Arc, Weak};

use codebot_agent_host::AgentHost;
use codebot_agent_host::engine_routes::thread_ports::set_option_source;
use codebot_agent_host::providers::{ModelVisibility, VisibilityFuture};
use codebot_agent_host::service_parts::mcp;
use codebot_agent_host::tools::default_gate;
use codebot_connectors::Connectors;
use codebot_connectors::github::tools::GitConfigForm;
use codebot_host_admin::ports::CustomEndpoints;
use codebot_host_admin::{HostAdmin, Stores};
use codebot_mcp::gateway::GitHubConnectorSource;
use codebot_mcp::{BoxFuture, Failure};
use codebot_provider_admin::admin::ProviderAdmin;
use codebot_remote::permissions::MacPermissionId;
use codebot_runtime::tool_catalog::Gate;
use codebot_runtime::tools::net::mcp::McpServerConfig;
use serde_json::{Map, Value};

use crate::agent_wiring::switch;
use crate::channels::Context;
use crate::channels::computer_use::ComputerUse;
use crate::prefs::Prefs;

const COMPUTER_USE: &str = "computerUse";

pub fn connect(host: &AgentHost, context: &Context) {
    let admin = crate::channels::host_admin::host_admin(context);
    connect_settings(host, context, &admin);
    connect_models(host, context, &admin);
    connect_tool_runtimes(host, context);
    connect_github(host, context);
    connect_computer_use(host, context, &admin);
}

fn connect_settings(host: &AgentHost, context: &Context, admin: &Arc<HostAdmin>) {
    let switches = Arc::clone(admin);
    let prefs = Prefs::shared(context);
    host.tools().set_gate(Arc::new(move || Gate {
        threads_on_request: prefs.threads_on_request(),
        ..tool_gate(switches.stores())
    }));
    let limits = Arc::clone(admin);
    set_option_source(host, "turnLimit", Arc::new(move |_| turn_limit(limits.stores())));
    let zone = Arc::clone(admin);
    host.tools().set_chosen_timezone(Arc::new(move || chosen_timezone(zone.stores())));
}

fn tool_gate(stores: &Stores) -> Gate {
    let mut gate = default_gate();
    if let Ok(saved) = stores.advanced_features.get() {
        for (feature, on) in &mut gate.features {
            *on = saved[feature.as_str()].as_bool().unwrap_or(*on);
        }
    }
    gate.browser = switch(&stores.browser_switch, true);
    gate
}

fn feature_on(stores: &Stores, feature: &str) -> bool {
    tool_gate(stores).features.get(feature).copied().unwrap_or(false)
}

fn turn_limit(stores: &Stores) -> Value {
    stores.host_turn_limits.get().map(|limits| limits["turnLimit"].clone()).unwrap_or_default()
}

fn chosen_timezone(stores: &Stores) -> Option<String> {
    stores.server_timezone.get().ok()?["timezone"].as_str().map(str::to_owned)
}

fn connect_models(host: &AgentHost, context: &Context, admin: &Arc<HostAdmin>) {
    host.providers().set_model_visibility(Arc::new(AppModelVisibility(Arc::clone(admin))));
    let providers = crate::channels::provider_admin::provider_admin(context);
    admin.set_custom_endpoints(Arc::new(SavedEndpoints(providers)));
}

struct AppModelVisibility(Arc<HostAdmin>);

impl ModelVisibility for AppModelVisibility {
    fn picker(&self, models: Vec<Value>) -> VisibilityFuture {
        let admin = Arc::clone(&self.0);
        Box::pin(async move { admin.model_picker(models).await })
    }

    fn named(&self, models: Vec<Value>) -> Vec<Value> {
        self.0.models().names().named(models.clone()).unwrap_or(models)
    }

    fn hidden_in(&self, provider: &str) -> Option<HashSet<String>> {
        Some(self.0.models().hidden_in(provider).ok()??.into_iter().collect())
    }

    fn model_name(&self, provider: &str, model: &str) -> Option<String> {
        self.0.models().names().name_of(provider, model).ok()?
    }
}

struct SavedEndpoints(Arc<ProviderAdmin>);

impl CustomEndpoints for SavedEndpoints {
    fn list(&self) -> Vec<Value> {
        match self.0.custom_providers().list() {
            Value::Array(providers) => providers,
            _ => Vec::new(),
        }
    }
}

fn connect_tool_runtimes(host: &AgentHost, context: &Context) {
    mcp::set_tool_runtimes(host, crate::channels::mcp_servers::agent_tool_runtimes(context));
    mcp::set_test_preparation(host, crate::channels::mcp_servers::agent_test_preparation(context));
}

fn connect_github(host: &AgentHost, context: &Context) {
    let connectors = crate::channels::vault::connectors(context);
    mcp::set_github_connector(host, Arc::new(AppGitHub(Arc::clone(&connectors))));
    let environment = Arc::clone(&connectors);
    set_option_source(host, "agentEnvironment", Arc::new(move |_| shell_environment(&environment)));
    let changed = weak(host);
    connectors.github().on_agent_access_changed(Arc::new(move || {
        let Some(host) = changed.upgrade() else { return };
        host.spawn(|host| async move { report(mcp::github_connector_changed(&host).await) });
    }));
}

struct AppGitHub(Arc<Connectors>);

impl GitHubConnectorSource for AppGitHub {
    fn mcp_server(&self) -> Option<McpServerConfig> {
        McpServerConfig::from_json(&self.0.github().mcp_server()?)
    }

    fn mcp_authorization(&self) -> BoxFuture<'_, Result<Option<String>, Failure>> {
        Box::pin(async move { Ok(self.0.github().mcp_authorization().await) })
    }
}

fn shell_environment(connectors: &Connectors) -> Value {
    let variables = connectors.agent_environment(None, GitConfigForm::Parameters);
    Value::Object(variables.into_iter().map(|(name, value)| (name, Value::String(value))).collect::<Map<_, _>>())
}

fn connect_computer_use(host: &AgentHost, context: &Context, admin: &Arc<HostAdmin>) {
    let computer_use = ComputerUse::shared(context);
    let (driver, switches) = (Arc::clone(&computer_use), Arc::clone(admin));
    mcp::set_computer_use_server(
        host,
        Arc::new(move || feature_on(switches.stores(), COMPUTER_USE).then(|| driver.mcp_server()).flatten()),
    );
    let permissions = Arc::clone(&computer_use);
    host.tools().set_missing_permissions(Arc::new(move || {
        permissions.missing_permissions().into_iter().map(|id| permission_name(id).to_owned()).collect()
    }));
    let changed = weak(host);
    computer_use.on_mcp_server_changed(Arc::new(move || refresh_computer_use(&changed)));
    let Ok(runtime) = tokio::runtime::Handle::try_current() else { return };
    let start = {
        let (host, driver, runtime) = (weak(host), Arc::clone(&computer_use), runtime);
        move || {
            let (host, driver) = (Weak::clone(&host), Arc::clone(&driver));
            runtime.spawn(async move {
                driver.warm_up().await;
                refresh_computer_use(&host);
            });
        }
    };
    if feature_on(admin.stores(), COMPUTER_USE) {
        start();
    }
    let changed = weak(host);
    admin.stores().advanced_features.on_change(Arc::new(move |before, after| {
        match (before[COMPUTER_USE] == true, after[COMPUTER_USE] == true) {
            (false, true) => start(),
            (true, false) => refresh_computer_use(&changed),
            _ => {}
        }
    }));
}

fn permission_name(id: MacPermissionId) -> &'static str {
    match id {
        MacPermissionId::ScreenRecording => "Screen Recording",
        MacPermissionId::Accessibility => "Accessibility",
    }
}

fn refresh_computer_use(host: &Weak<AgentHost>) {
    let Some(host) = host.upgrade() else { return };
    host.spawn(|host| async move { report(mcp::computer_use_changed(&host).await) });
}

fn weak(host: &AgentHost) -> Weak<AgentHost> {
    host.arc().map(|host| Arc::downgrade(&host)).unwrap_or_default()
}

fn report(refreshed: codebot_agent_host::error::AgentResult<()>) {
    if let Err(error) = refreshed {
        tracing::warn!(error = %error.message, "Provider tools did not refresh.");
    }
}

#[cfg(test)]
mod tests;
