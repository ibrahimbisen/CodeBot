//! The browser service of this process and what it has in common in the app and in a second server on this computer
//! ([`super::server`]): its start, and the ports through which the core uses it.
use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use codebot_app_services::AppServices;
use codebot_browser::app::sessions::TabSessionOptions;
use codebot_browser::app::{AppConfig, AppShell, BrowserApp, ThreadChat};
use codebot_core::channels::Context;
use codebot_core::channels::host::BrowserChanged;
use serde_json::Value;

use super::{agents, lock, sessions, team};

pub(super) struct Service {
    config: AppConfig,
    shell: Arc<dyn AppShell>,
    /// The core whose browser profiles the tabs use.
    context: Option<Context>,
    app: tokio::sync::OnceCell<Arc<BrowserApp>>,
}

impl Service {
    pub(super) fn new(config: AppConfig, shell: Arc<dyn AppShell>, context: Option<Context>) -> Arc<Self> {
        Arc::new(Self { config, shell, context, app: tokio::sync::OnceCell::new() })
    }

    /// The service, started on first use (the start runs once; other callers wait for it).
    pub(super) async fn app(&self) -> Arc<BrowserApp> {
        self.app
            .get_or_init(|| {
                let sessions =
                    self.context.as_ref().map(|context| Arc::new(sessions::ProfileOptions::new(context)) as Arc<dyn TabSessionOptions>);
                BrowserApp::start_with(self.config.clone(), Arc::clone(&self.shell), sessions)
            })
            .await
            .clone()
    }

    pub(super) fn started(&self) -> Option<&Arc<BrowserApp>> {
        self.app.get()
    }

    /// The live views stop, the tabs are saved and the browser ends (at most 5 s).
    pub(super) fn stop(&self) {
        let Some(app) = self.started().cloned() else { return };
        tauri::async_runtime::block_on(async move {
            let _ = tokio::time::timeout(std::time::Duration::from_secs(5), app.shutdown()).await;
        });
    }
}

/// Gives the browser to the Team API of this core (`options.browser` and `options.browserView`: the people who joined
/// this server see and use it) and to its browser profiles. The returned function sends them each display state.
pub(super) fn install(context: &Context, service: &Arc<Service>) -> BrowserChanged {
    let changed = codebot_core::channels::host::install_team_browser(context, Arc::new(team::TeamPort(Arc::clone(service))));
    sessions::install(context, service);
    changed
}

/// The agents' browser tools (`codebot_browser`): the agent host reads the browser from the app services.
pub(super) fn install_for_agents(services: &AppServices, service: &Arc<Service>) {
    services.install_browser(Arc::new(agents::AgentPort(Arc::clone(service))));
}

fn a_tab_closed(open: &mut HashSet<String>, tabs: &[Value]) -> bool {
    let now: HashSet<String> = tabs.iter().filter_map(|tab| tab["id"].as_str().map(str::to_string)).collect();
    let before = std::mem::replace(open, now);
    before.iter().any(|id| !open.contains(id))
}

/// Tells the agents when a tab of the last display state is gone.
pub(super) fn tell_closed_tabs(services: impl FnOnce() -> Option<AppServices>, open: &Mutex<HashSet<String>>, state: &Value) {
    let tabs = state["tabs"].as_array().cloned().unwrap_or_default();
    if a_tab_closed(&mut lock(open), &tabs)
        && let Some(services) = services()
    {
        tauri::async_runtime::spawn(async move { services.agents().browser_tabs_closed(tabs).await });
    }
}

pub(super) fn agent_chat(services: &AppServices, thread_id: &str) -> Option<ThreadChat> {
    let chat = services.agents().agent_chat(thread_id)?;
    Some(ThreadChat { agent_id: chat.agent_id, side_thread: chat.side_thread })
}

/// `userBrowsing.record` of `application-services.ts`: only when the agent has memory on (`agentMemoryOn`).
pub(super) fn record_user_step(services: AppServices, user_data: PathBuf, agent_id: String, step: Value) {
    tauri::async_runtime::spawn(async move {
        let agents = services.agents().list_agents().await.unwrap_or_default();
        let memory_on = agents
            .iter()
            .find(|agent| agent.get("id").and_then(Value::as_str) == Some(agent_id.as_str()))
            .is_none_or(|agent| agent.get("memory").and_then(Value::as_bool) != Some(false));
        if memory_on {
            let _ = tokio::task::spawn_blocking(move || {
                codebot_host_admin::browsing::shared(&user_data).record(&agent_id, &step);
            })
            .await;
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_closed_tab_is_noticed_once() {
        let mut open = HashSet::new();
        let tabs = |ids: &[&str]| ids.iter().map(|id| json!({ "id": id })).collect::<Vec<_>>();
        assert!(!a_tab_closed(&mut open, &tabs(&["a", "b"])));
        assert!(!a_tab_closed(&mut open, &tabs(&["b", "a", "c"])));
        assert!(a_tab_closed(&mut open, &tabs(&["a", "c"])));
        assert!(!a_tab_closed(&mut open, &tabs(&["a", "c"])));
    }
}
