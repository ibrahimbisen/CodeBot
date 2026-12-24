//! `vault` (`IPC_ENDPOINTS.vault`), owner CONN. Electron: `src/main/ipc/vault-handlers.ts`.
//!
//! How to add a channel: `crates/tauri-shell/tools/tauri-ipc.md`, "How to add a channel".
use super::{Context, Group, SECRET_STORAGE_UNAVAILABLE};
use codebot_bridge::server::Registry;
use codebot_connectors::effects::ShellAdapter;
use codebot_connectors::github::GitHubParts;
use codebot_connectors::vault::service::CHANGED;
use codebot_connectors::{Connectors, ConnectorsConfig};
use serde_json::json;
use std::sync::Arc;

pub const GROUP: Group = Group {
    name: "vault",
    requests: &[
        "vault:list",
        "vault:save",
        "vault:delete",
        "vault:reveal",
        "vault:copy",
        "vault:import-csv",
        "vault:reset",
        "vault:codes",
        "vault:host-list",
        "vault:host-save",
        "vault:host-delete",
        "vault:host-reveal",
        "vault:host-copy",
        "vault:host-reset",
        "vault:host-codes",
        "vault:host-import-csv",
    ],
    remote: &[
        "vault:host-list",
        "vault:host-save",
        "vault:host-delete",
        "vault:host-reveal",
        "vault:host-copy",
        "vault:host-reset",
        "vault:host-codes",
        "vault:host-import-csv",
    ],
    events: &["vault:changed"],
    register,
};

/// The one `Connectors` of the app (built and started on first use). Also read by the shell's `ProviderContext` for
/// `agent_environment()` (`Connectors::agent_environment`).
pub fn connectors(context: &Context) -> Arc<Connectors> {
    let connectors = context.shared(|context| {
        let mut config = ConnectorsConfig::new(context.user_data.clone());
        config.cipher = Some(context.cipher(SECRET_STORAGE_UNAVAILABLE));
        config.github_parts = Some(GitHubParts::system(account_service_url(context)));
        let connectors = Connectors::build(config);
        connectors.set_effects(Arc::new(ShellAdapter::new(context.services.clone())));
        let app = context.clone();
        connectors.events().set_emitter(Arc::new(move |event, payload| {
            app.emit(event, payload);
            // `notifyVaultChanged`: the owners and admins of the server read the vault again.
            if event == CHANGED {
                app.services.agent_events().publish("event", &json!([{ "type": "vault-changed" }]));
            }
        }));
        connectors
    });
    let started = Arc::clone(&connectors);
    tokio::spawn(async move { started.start().await });
    connectors
}

fn account_service_url(context: &Context) -> String {
    let environment = std::env::var("CODEBOT_AUTH_API_URL").ok();
    codebot_account::settings::SettingsStore::in_folder(&context.user_data, environment.as_deref())
        .url()
        .ok()
        .flatten()
        .unwrap_or_else(|| codebot_account::central_auth::UNCONFIGURED_API_URL.to_owned())
}

fn register(registry: &mut Registry, context: &Context) {
    codebot_connectors::vault::ipc::register(registry, &connectors(context));
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::channels::{App, Renderer};
    use crate::{Services, ServicesConfig};
    use codebot_connectors::vault::inputs::decode_save_input;
    use std::sync::Mutex;

    #[tokio::test]
    async fn a_change_of_the_vault_reaches_the_joined_computers() {
        let folder = tempfile::tempdir().unwrap();
        let services = Services::register_with(
            ServicesConfig::with_shared_folders(Vec::new()).with_user_data(folder.path().to_path_buf()),
        );
        let context = Context::new(
            App { user_data: folder.path().to_path_buf(), ..App::default() },
            Arc::new(codebot_db::endpoints::MainDb::new(Some(folder.path().to_path_buf()))),
            services.background.app.clone().expect("the app's preference files"),
            services.background.clone(),
            Renderer::default(),
        );
        let heard = Arc::new(Mutex::new(Vec::new()));
        let record = Arc::clone(&heard);
        context.services.agent_events().subscribe(move |_, args| record.lock().unwrap().push(args.clone())).keep();
        let login = json!({
            "id": null, "kind": "login", "website": "https://example.com", "username": "sam", "notes": "",
            "password": "test-password",
        });
        connectors(&context).vault().save(decode_save_input(&login).unwrap()).await.unwrap();
        assert!(heard.lock().unwrap().contains(&json!([{ "type": "vault-changed" }])));
    }
}
