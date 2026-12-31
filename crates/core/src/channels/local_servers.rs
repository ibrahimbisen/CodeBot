//! `localServers` (`IPC_ENDPOINTS.localServers`), owner WS. Electron: `src/main/ipc/local-server-handlers.ts` and the
//! `LocalServers` wiring of `src/main/application-services.ts`.
//!
//! The service is `codebot_workspace_app::local_servers::service::LocalServers` (parity tests:
//! `crates/workspace-app/tests/local_servers.rs`). This module gives it the app's parts: the remote server manager,
//! the account, the secret cipher, real child processes, the trash and the log. The group installs it into the core's
//! life ([`crate::lifecycle::local_servers`]): `load`, `initialize` and `accountChanged` at the start, `stop` at the
//! quit. A local server child has none (`localServerChild || serverModeEnvironment ? null`): its channels then fail
//! with "This process has no servers of its own.".
//!
//! How to add a channel: `crates/tauri-shell/tools/tauri-ipc.md`, "How to add a channel".
use super::servers::app_servers;
use super::{Context, Group, MAC_SECURE_STORAGE_UNAVAILABLE};
use crate::lifecycle::local_servers::{LifeFuture, LocalServerLife, install_local_servers};
use codebot_app_services::{AppServices, AuthRequest, ServiceError};
use codebot_bridge::server::Registry;
use codebot_services::Cipher;
use codebot_workspace_app::local_servers::service::{
    AccountPort, CipherPort, Fut, LocalServers, LocalServersOptions, LogPort, ServersPort,
};
use codebot_workspace_app::local_servers::{self, lines::sandbox_arguments, process};
use codebot_workspace_app::spawned;
use serde_json::Value;
use std::path::PathBuf;
use std::sync::Arc;

pub const GROUP: Group = Group {
    name: "localServers",
    requests: &["local-servers:create", "local-servers:restart", "local-servers:delete"],
    remote: &[],
    events: &[],
    register,
};

/// `localServers` of the app: `None` in a local server child.
struct Shared(Option<Arc<LocalServers>>);

/// The servers on this computer (made once per app; `None` in a local server child).
pub fn local_server_service(context: &Context) -> Option<Arc<LocalServers>> {
    context.shared(|context| Shared(context.local_server_child.is_none().then(|| build(context)))).0.clone()
}

/// `localServers?.workingAgents()`: the agents at work on the other servers of this computer.
pub fn working_agents(context: &Context) -> Vec<Value> {
    local_server_service(context).map(|servers| servers.working_agents()).unwrap_or_default()
}

fn register(registry: &mut Registry, context: &Context) {
    let servers = local_server_service(context);
    if let Some(servers) = &servers {
        install_local_servers(context, Arc::new(Life(Arc::clone(servers))));
        // `centralAuth.on("changed", () => Effect.runFork(localServers.accountChanged()))`.
        let changed = Arc::clone(servers);
        context
            .services
            .account_events()
            .subscribe(move |name, _| {
                if name == "changed"
                    && let Ok(runtime) = tokio::runtime::Handle::try_current()
                {
                    let servers = Arc::clone(&changed);
                    runtime.spawn(async move { servers.account_changed().await });
                }
            })
            .keep();
        // `remoteServers.setThisComputerMembersListener((serverId) => localServers.sendMembers(serverId))`.
        let members = Arc::clone(servers);
        app_servers(context)
            .manager
            .set_this_computer_members_listener(move |server_id| members.send_members(server_id));
    }
    for channel in local_servers::CHANNELS {
        let servers = servers.clone();
        registry.register(channel, move |call| {
            let servers = servers.clone();
            spawned(async move {
                local_servers::call(servers.as_ref(), &call.method, &call.params).await.map_err(ServiceError::new)
            })
        });
    }
}

fn build(context: &Context) -> Arc<LocalServers> {
    let user_data = context.user_data.clone();
    let executable = std::env::current_exe().map(|path| path.to_string_lossy().into_owned()).unwrap_or_default();
    let argv: Vec<String> = std::env::args().skip(1).collect();
    LocalServers::new(LocalServersOptions {
        registry_path: user_data.join(local_servers::registry::LOCAL_SERVERS_FILE),
        user_data_root: user_data.join("local-servers"),
        agent_root: super::agent::codebot_folder(context).join("Servers"),
        runtime_root: codebot_provider_admin::admin::runtime_root(&user_data),
        executable,
        args: sandbox_arguments(&argv),
        parent_env: codebot_bridge::process::environment().collect(),
        windows: cfg!(windows),
        servers: Arc::new(Servers(context.clone())),
        account: Arc::new(Account(context.services.clone())),
        cipher: Arc::new(SecretCipher(context.cipher(MAC_SECURE_STORAGE_UNAVAILABLE))),
        spawn: Arc::new(process::ProcessSpawn),
        log: Arc::new(Log),
        system: Arc::new(process::OsSystem { trash: Arc::new(trash) }),
        pages: Arc::new(|| Box::pin(codebot_team_webrtc::relay::app_address())),
    })
}

/// `shell.trashItem(path)`.
fn trash(path: PathBuf) -> Result<(), String> {
    codebot_workspace::desktop::Desktop::trash(&codebot_workspace::desktop::SystemDesktop, &path)
}

struct Life(Arc<LocalServers>);

impl LocalServerLife for Life {
    fn load(&self) -> LifeFuture<'_> {
        self.0.load();
        Box::pin(async { Ok(()) })
    }
    fn initialize(&self) -> LifeFuture<'_> {
        Box::pin(async move {
            self.0.initialize().await;
            Ok(())
        })
    }
    fn account_changed(&self) -> LifeFuture<'_> {
        Box::pin(async move {
            self.0.account_changed().await;
            Ok(())
        })
    }
    fn stop(&self) -> LifeFuture<'_> {
        Box::pin(async move {
            self.0.stop().await;
            Ok(())
        })
    }
}

/// The remote server manager of the app.
struct Servers(Context);

impl ServersPort for Servers {
    fn set_this_computer_servers(&self, server_ids: Vec<String>) {
        app_servers(&self.0).manager.set_this_computer_servers(server_ids);
    }
    fn set_registered_this_computer_servers(&self, server_ids: Vec<String>) {
        app_servers(&self.0).manager.set_registered_this_computer_servers(server_ids);
    }
    fn attach_local_server(&self, input: Value) -> Fut<'_, Result<Value, String>> {
        Box::pin(async move {
            app_servers(&self.0).manager.attach_local_server(&input).await.map_err(|failure| failure.message())
        })
    }
    fn detach_local_server(&self, server_id: String, forget: bool) -> Fut<'_, Result<(), String>> {
        Box::pin(async move {
            app_servers(&self.0).manager.detach_local_server(&server_id, forget).await.map_err(|failure| failure.message())
        })
    }
}

/// `account` of the `LocalServers` options (`centralAuth`).
struct Account(AppServices);

impl AccountPort for Account {
    fn account_id(&self) -> Fut<'_, Option<String>> {
        Box::pin(async move {
            let state = self.0.account().get_state().await.ok()?;
            if state["status"] != "signed_in" {
                return None;
            }
            state["user"]["id"].as_str().map(str::to_owned)
        })
    }
    fn register(&self, input: Value) -> Fut<'_, Result<(), String>> {
        Box::pin(async move {
            self.0.account().register_remote_host(input).await.map(|_| ()).map_err(|error| error.message)
        })
    }
    fn credential(&self, host_id: String) -> Fut<'_, Option<String>> {
        Box::pin(async move {
            self.0.account().host_site_credential(&host_id).await.map(|credential| credential.machine_token)
        })
    }
    fn list_members(&self, host_id: String) -> Fut<'_, Result<Vec<Value>, String>> {
        Box::pin(async move { self.0.account().list_remote_members(&host_id).await.map_err(|error| error.message) })
    }
    fn remove(&self, host_id: String) -> Fut<'_, Result<(), String>> {
        Box::pin(async move {
            match self.0.account().remove_owned_remote_host(&host_id).await {
                Err(error) if !host_not_on_account(&error) => Err(error.message),
                _ => Ok(()),
            }
        })
    }
    fn api_origin(&self) -> Fut<'_, String> {
        Box::pin(async move {
            let api = self.0.account().resolve_api_url("/").await.unwrap_or_default();
            url::Url::parse(&api).map(|api| api.origin().ascii_serialization()).unwrap_or_default()
        })
    }
    fn request_authorized(&self, path: String, init: Value) -> Fut<'_, Result<Value, String>> {
        Box::pin(async move {
            let headers = init["headers"].as_object().map_or_else(Vec::new, |headers| {
                headers
                    .iter()
                    .map(|(name, value)| (name.clone(), value.as_str().unwrap_or_default().to_owned()))
                    .collect()
            });
            let request = AuthRequest {
                method: init["method"].as_str().unwrap_or("GET").to_owned(),
                headers,
                body: init["body"].as_str().map(str::to_owned),
                form: None,
            };
            self.0.account().request_authorized(&path, request, None).await.map_err(|error| error.message)
        })
    }
    fn download_authorized(&self, path: String) -> Fut<'_, Result<Vec<u8>, String>> {
        Box::pin(async move { self.0.account().download_authorized(&path, None).await.map_err(|error| error.message) })
    }
}

/// `isHostNotOnAccount(error)`: the account answered 403 or 404, so the server is gone there already.
fn host_not_on_account(error: &ServiceError) -> bool {
    error.reference.as_deref().is_some_and(|reference| {
        ["http/403", "http/404"].into_iter().any(|status| reference.starts_with(status))
    })
}

/// `safeStorageCipher("error.app.macSecureStorageUnavailable")`.
struct SecretCipher(codebot_services::secret_cipher::AppCipher);

impl CipherPort for SecretCipher {
    fn encrypt(&self, plain: &str) -> Result<Vec<u8>, String> {
        self.0.encrypt(plain).map_err(|error| error.message)
    }
    fn decrypt(&self, bytes: &[u8]) -> Result<String, String> {
        self.0.decrypt(bytes).map_err(|error| error.message)
    }
}

/// `logger.info(message)`, `logger.warn(message, detail)`.
struct Log;

impl LogPort for Log {
    fn info(&self, message: &str) {
        tracing::info!("{message}");
    }
    fn warn(&self, message: &str, detail: Option<Value>) {
        match detail {
            Some(detail) => tracing::warn!(%detail, "{message}"),
            None => tracing::warn!("{message}"),
        }
    }
    fn register_secret(&self, value: &str) {
        codebot_runtime::redaction::register_secret_value(value, false);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_secret_of_a_server_stays_out_of_the_log() {
        let secret = "fake-server-secret-9f2LkQ7vXw31";
        Log.register_secret(secret);
        assert!(!codebot_runtime::redaction::redact_secrets(&format!("refused {secret}")).contains(secret));
    }

    struct Refuses(&'static str);

    #[async_trait::async_trait]
    impl codebot_app_services::CentralAuth for Refuses {
        async fn remove_owned_remote_host(&self, _host_id: &str) -> Result<(), ServiceError> {
            Err(ServiceError::with_reference("The account does not remove it.", self.0))
        }
    }

    #[tokio::test]
    async fn a_server_that_the_account_does_not_know_counts_as_removed() {
        let answers = [("http/404/host_not_found", true), ("http/403/forbidden", true), ("http/503/away", false)];
        for (reference, removed) in answers {
            let services = AppServices::not_ready();
            services.install_account(Arc::new(Refuses(reference)));
            assert_eq!(Account(services).remove("host-1".to_owned()).await.is_ok(), removed, "{reference}");
        }
    }
}
