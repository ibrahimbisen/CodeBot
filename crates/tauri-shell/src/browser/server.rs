//! The browser for the agents of a second server on this computer. The server is a process without a window, so the
//! people who joined it (also the person at this computer) see and use its pages through the Team API.
//!
//! The profiles, the sign-ins, the tabs and their limit belong to the data folder of the server: nothing goes to the
//! app or to another server. Only the browser program is shared, so that no server downloads it again.
use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, OnceLock};

use codebot_app_services::{AppServices, LocalServerChild};
use codebot_browser::app::inputs::ViewTarget;
use codebot_browser::app::{AppConfig, AppShell, BoxFuture, FilePick, ThreadChat, WindowMetrics};
use codebot_browser::screencast::Frame;
use codebot_core::channels::host::BrowserChanged;
use serde_json::Value;

use super::service::{self, Service};

struct ServerSide {
    services: AppServices,
    user_data: PathBuf,
    peers: OnceLock<BrowserChanged>,
    open_tabs: Mutex<HashSet<String>>,
}

struct Side(Arc<ServerSide>);

impl AppShell for Side {
    fn display_state(&self, state: Value) {
        if let Some(changed) = self.0.peers.get() {
            changed(&state);
        }
        service::tell_closed_tabs(|| Some(self.0.services.clone()), &self.0.open_tabs, &state);
    }

    fn live_view(&self, _owner: &str, _event: Value) {}

    fn live_frame(&self, _owner: &str, _tab_id: &str, _sequence: u64, _frame: Arc<Frame>) {}

    fn pick_files(&self, _owner: &str, _pick: FilePick) -> BoxFuture<Option<Vec<String>>> {
        Box::pin(async { None })
    }

    /// The app asks this question itself, and this server uses the program that it downloads.
    fn ask_browser_download(&self) -> BoxFuture<bool> {
        Box::pin(async { false })
    }

    fn view_window(&self, _target: ViewTarget) -> Option<WindowMetrics> {
        None
    }

    fn user_browsing_enabled(&self) -> bool {
        codebot_host_admin::browsing::enabled(&self.0.user_data)
    }

    fn record_user_step(&self, agent_id: &str, step: Value) {
        service::record_user_step(self.0.services.clone(), self.0.user_data.clone(), agent_id.to_string(), step);
    }

    fn agent_chat(&self, thread_id: &str) -> Option<ThreadChat> {
        service::agent_chat(&self.0.services, thread_id)
    }

    fn running_agent_threads(&self) -> BoxFuture<Vec<String>> {
        let services = self.0.services.clone();
        Box::pin(async move { services.agents().running_thread_ids().await })
    }

    fn redact(&self, text: &str) -> String {
        codebot_runtime::redaction::redact_text(text)
    }

    fn log(&self, what: &str, error: &str) {
        tracing::warn!(what, error, "Rust browser host call failed");
    }
}

fn config(user_data: PathBuf, child: &LocalServerChild) -> AppConfig {
    let mut config = AppConfig::new(user_data);
    config.downloads_root = Some(child.agent_root.join("Downloads"));
    let app_folder = child.runtime_root.as_ref().and_then(|programs| programs.parent());
    config.chrome_root = app_folder.map(|folder| folder.join("chrome-for-testing"));
    config
}

/// The browser of a second server, until the server stops.
pub struct ServerBrowser(Arc<Service>);

impl ServerBrowser {
    pub fn stop(&self) {
        self.0.stop();
    }
}

/// Starts the browser service of a second server (the browser itself starts with the first tab).
pub fn start(core: &crate::core::Core, user_data: PathBuf, child: &LocalServerChild) -> Option<ServerBrowser> {
    let context = core.context()?;
    let services = core.app_services();
    let side = Arc::new(ServerSide {
        services: services.clone(),
        user_data: user_data.clone(),
        peers: OnceLock::new(),
        open_tabs: Mutex::default(),
    });
    let service = Service::new(config(user_data, child), Arc::new(Side(Arc::clone(&side))), Some(context.clone()));
    let _ = side.peers.set(service::install(context, &service));
    service::install_for_agents(&services, &service);
    let started = Arc::clone(&service);
    tauri::async_runtime::spawn(async move { started.app().await });
    Some(ServerBrowser(service))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_server_keeps_its_own_profile_and_downloads_and_shares_the_program() {
        let app = PathBuf::from("/app");
        let child = |runtime_root: Option<PathBuf>| LocalServerChild {
            agent_root: "/agents/Servers/studio".into(),
            server_name: "Studio".into(),
            runtime_root,
        };
        let folder = app.join("local-servers/1");
        let own = config(folder.clone(), &child(Some(app.join("provider-runtimes"))));
        assert_eq!(own.user_data, folder);
        assert_eq!(own.downloads_root, Some("/agents/Servers/studio/Downloads".into()));
        assert_eq!(own.chrome_root, Some(app.join("chrome-for-testing")));
        assert_eq!(config(folder, &child(None)).chrome_root, None);
    }
}
