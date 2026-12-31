//! `host` (`IPC_ENDPOINTS.host`), owner SRV2. Electron: `src/main/ipc/team-handlers.ts` (the `host:` handlers) over
//! `src/main/host-service.ts`; the Rust host is `codebot_host` (`crates/host`).
//!
//! `register` opens the host of the data folder (`codebot_host::app::HostApp`: the team file, the host service, the
//! remote control policy file), installs it in the shared services (`context.services.install_host`), hangs it on the
//! account (the start and every account change, as Electron main does), sends every new status as `host:event`, and
//! stops it at the shutdown (`TEARDOWN_ORDER.host`, 90).
//!
//! How to add a channel: `crates/tauri-shell/tools/tauri-ipc.md`, "How to add a channel".
use super::{Context, Group};
use codebot_bridge::server::{Call, Registry};
use codebot_host::app::{HostApp, HostAppOptions};
use codebot_host::service::StatusListener;
use std::sync::Arc;

pub const GROUP: Group = Group {
    name: "host",
    requests: &[
        "host:get-status",
        "host:configure",
        "host:update-identity",
        "host:rotate-identity-key",
        "host:get-presence",
        "host:start",
        "host:stop",
        "host:recheck-screen-recording",
        "host:list-members",
        "host:create-invite",
        "host:list-invites",
        "host:revoke-invite",
        "host:update-member",
        "host:remove-member",
        "host:list-sessions",
        "host:revoke-session",
        "host:get-remote-control-policy",
        "host:set-remote-control-policy",
        "host:stop-remote-control",
        "host:get-locked-screen-access",
        "host:set-locked-screen-access",
    ],
    remote: &[],
    events: &["host:event"],
    register,
};

/// `TEARDOWN_ORDER.host` of `src/main/application-services.ts`.
const TEARDOWN_ORDER: f64 = 90.0;

/// The one host of the app (`context.shared`), for the `host` and `events` groups.
pub(super) struct AppHost(pub(super) Arc<HostApp>);

/// The host of the app, made at the first call: installed in the shared services, hung on the account, sending its
/// status as `host:event` to every app window (`forwardHostStatus`), and stopped at the shutdown.
/// The services of the Team API route groups (owner SRV3).
pub mod team_api_routes;
mod member_calls;
mod team_routes;
mod workspace_file;
#[cfg(test)]
pub(crate) mod capability_guard;
#[cfg(test)]
mod route_guard;

#[cfg(test)]
pub(crate) async fn account_applied(context: &Context) {
    let app = app_host(context);
    let applied = async {
        while !app.service.account_applied() {
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    };
    tokio::time::timeout(std::time::Duration::from_secs(60), applied).await.expect("the start applies the account to the host");
}

/// The team store of the app's host, from the moment the host is made.
#[derive(Default)]
struct HostStore(std::sync::OnceLock<codebot_team::store::SharedTeamStore>);

/// The one host of [`host_core`].
#[derive(Default)]
struct HostCore(std::sync::OnceLock<Arc<HostApp>>);

/// `ownerMemberId()` of the agent service. The agent host asks at each event, also while the host is made.
pub(super) fn owner_member_id(context: &Context) -> impl Fn() -> Option<String> + Send + Sync + 'static {
    let host = context.shared(|_| HostStore::default());
    move || host.0.get().and_then(codebot_team::store::SharedTeamStore::owner_member_id)
}

/// The app's host, without the services of its Team API routes: for a caller that needs the team store or the host
/// service only. Any thread may ask, also while the groups register (the Vault asks the rules for members from a
/// thread of its own). It is made once: a second host would take the first one's place in the shared services.
pub(crate) fn host_core(context: &Context) -> Arc<HostApp> {
    let cell = context.shared(|_| HostCore::default());
    Arc::clone(cell.0.get_or_init(|| {
        // The host starts tasks, and its start must run on the core's runtime.
        let _runtime = context.enter_runtime();
        let sender = context.clone();
        let on_status: StatusListener = Arc::new(move |status| sender.emit(codebot_host::rpc::EVENT, status.clone()));
        let options = HostAppOptions {
            app_version: context.app_version.clone(),
            local_server_child: context.local_server_child.is_some(),
            db: Some(Arc::clone(&context.db)),
            // `privateNetwork: () => remoteNetworkRoute.get().route === "private"`.
            private_network: Some({
                let route = super::app::network_route(context);
                Arc::new(move || is_private(&route))
            }),
            // `preferredSignalHome` and `signalHomeAnswers`: the choice of Server settings > Signal server.
            signal_home: Some({
                let (preferred, answers) = (super::host_admin::host_admin(context), super::host_admin::host_admin(context));
                codebot_host::webrtc::SignalHomeChoice {
                    preferred: Arc::new(move || {
                        preferred.signal_home_service().preferred().ok().and_then(|home| home.as_str().map(str::to_owned))
                    }),
                    answers: Arc::new(move |home| {
                        let admin = Arc::clone(&answers);
                        Box::pin(async move { admin.signal_home_service().answers(&home).await })
                    }),
                }
            }),
            guest_gateway: None,
            members: Some(super::host_admin::member_stores(context)),
        };
        let app = HostApp::with_options(&context.user_data, context.services.clone(), Some(on_status), options);
        let _ = context.shared(|_| HostStore::default()).0.set(app.service.store().clone());
        app.bind();
        let access = Arc::clone(super::host_admin::host_admin(context).access());
        app.set_agent_access_levels(Arc::new(move |server_id| match access.levels(server_id) {
            codebot_host_admin::access::Levels::Closed => serde_json::json!("closed"),
            codebot_host_admin::access::Levels::Open(state) => state.value(),
        }));
        app
    }))
}

fn is_private(route: &crate::app_prefs::Preference) -> bool {
    route.get().is_ok_and(|value| value["route"] == "private")
}

pub fn private_network_only(context: &Context) -> bool {
    is_private(&super::app::network_route(context))
}

/// The app's host with its Team API routes.
pub fn app_host(context: &Context) -> Arc<HostApp> {
    let shared = context.shared(|context| {
        let app = host_core(context);
        // The services of the Team API route groups (`options.vault`, `options.admin`, ...).
        let store = app.team_api().store();
        app.team_api().install_routes(|routes| team_api_routes::install(context, routes, store, Arc::clone(&app.service)));
        if let Some(chats) = app.team_api().routes().chat_agents() {
            app.guest_chats().set_push(team_api_routes::guest_push(context));
            app.guest_chats().set_chats(Arc::clone(chats));
            if app.guest_chats().available() {
                app.team_api().install_routes(|routes| {
                    routes.set_chat_guests();
                    routes.set_chat_invitations();
                });
            }
        }
        let stopping = Arc::clone(&app);
        context.on_shutdown(TEARDOWN_ORDER, "host", move || async move { stopping.shutdown().await });
        AppHost(app)
    });
    Arc::clone(&shared.0)
}

/// Called with each display state of the app's browser (`{ tabs, activeTabId }`).
pub type BrowserChanged = Arc<dyn Fn(&serde_json::Value) + Send + Sync>;

/// The app's browser for the Team API peers (`options.browser` and `options.browserView` of the TS host), installed by
/// the shell, which owns the browser: the browser routes and the live view answer, and their capabilities are
/// advertised. The returned function sends a display state change to the peers (`browser-changed`).
pub fn install_team_browser(
    context: &Context,
    browser: Arc<dyn codebot_host::api_routes::browser::TeamBrowser>,
) -> BrowserChanged {
    let app = app_host(context);
    app.team_api().install_routes(|routes| routes.set_browser(browser));
    let api = Arc::downgrade(app.team_api());
    Arc::new(move |display| {
        if let Some(api) = api.upgrade() {
            api.browser_changed(display);
        }
    })
}

/// Sends a `host-restart` event (`state`, `version`) to the Team API peers.
pub type HostRestartAnnouncer = Arc<dyn Fn(&str, Option<&str>) + Send + Sync>;

/// The app's updater for the Team API peers (`options.admin.update`, `release`, `restart`), installed by the shell:
/// an owner or admin of this server can update and restart this app from another computer. Not in a local server
/// child (the shell's updater belongs to the app). The returned function sends a `host-restart` event to the peers.
pub fn install_team_host_update(
    context: &Context,
    port: Arc<dyn codebot_host::api_routes::host_update::TeamHostUpdate>,
) -> HostRestartAnnouncer {
    let app = app_host(context);
    if context.local_server_child.is_none() {
        app.team_api().install_routes(|routes| routes.set_host_update(port));
    }
    let api = Arc::downgrade(app.team_api());
    Arc::new(move |state, version| {
        if let Some(api) = api.upgrade() {
            api.announce_host_restart(state, version);
        }
    })
}

/// Tells the Team API whether the agent service stands still ([`LoopbackTeamApi::set_agents_silent`]).
///
/// [`LoopbackTeamApi::set_agents_silent`]: codebot_host::api_server::LoopbackTeamApi::set_agents_silent
pub type AgentsSilentTeller = Arc<dyn Fn(bool) + Send + Sync>;

/// The function for the watch of the shell. It is made while the agent service answers, because the watch must not wait
/// for a lock of the core later.
pub fn agents_silent_teller(context: &Context) -> AgentsSilentTeller {
    let api = Arc::downgrade(app_host(context).team_api());
    Arc::new(move |silent| {
        if let Some(api) = api.upgrade() {
            api.set_agents_silent(silent);
        }
    })
}

/// The app's screen and input for the remote screen of the Team API peers, installed by the shell: the remote screen
/// routes answer and `remote-desktop` is advertised.
pub fn install_team_screen(context: &Context, port: Arc<dyn codebot_host::remote_screen::ScreenPort>) {
    let app = app_host(context);
    app.team_api().install_routes(|routes| {
        if let Some(screen) = routes.remote_screen() {
            screen.set_port(port);
        }
    });
}

/// The setup file of the host for the screen before sign-in (`codebot-preboot-host`): the host credential of this
/// computer's own server, its key and its owner. `None`: there is no server of an account yet, or the account service
/// gave it no credential. The bytes are secret.
pub async fn preboot_setup(context: &Context) -> Option<Vec<u8>> {
    // The host before sign-in trusts only the built-in account service, and the credential of another one must not
    // go there.
    let account_url = context.services.account().resolve_api_url("/").await.ok()?;
    if account_url.trim_end_matches('/') != codebot_account::settings::DEFAULT_URL {
        return None;
    }
    let app = app_host(context);
    let team = app.service.store().lock().owner_only_file()?;
    let host_id = team.hosts.first()?.server_id.clone();
    let credential = context.services.account().host_site_credential(&host_id).await?;
    let provision = codebot_preboot_host::Provision {
        version: codebot_preboot_host::PROVISION_VERSION,
        account_url: codebot_account::settings::DEFAULT_URL.to_string(),
        host_id,
        machine_token: credential.machine_token,
        private_network: private_network_only(context),
        team,
    };
    provision.check().ok()?;
    serde_json::to_vec(&provision).ok()
}

/// After access before sign-in is off: the copy of the computer's credential that the part outside the app held stops
/// working. A failure is written to the log; the next registration of the computer tries again.
pub async fn renew_host_credential(context: &Context) {
    let app = app_host(context);
    if let Err(error) = app.service.renew_host_credential().await {
        tracing::warn!("host: the computer's credential is not renewed yet: {error}");
    }
}

pub fn install_locked_access(context: &Context, access: Arc<dyn codebot_host::ports::LockedScreenAccess>) {
    let app = app_host(context);
    app.team_api().install_routes(|routes| {
        if let Some(screen) = routes.remote_screen() {
            screen.install_locked_access(access);
        }
    });
}

pub struct LoginWindowSeed {
    pub account_url: String,
    pub host_id: String,
    pub machine_token: String,
    pub public_key: String,
    pub private_network: bool,
    pub team: codebot_team::store::StoredTeamFile,
}

pub async fn login_window_seed(context: &Context) -> Result<LoginWindowSeed, String> {
    const NOT_PUBLISHED: &str = "Sign in to CodeBot as the owner of this computer and wait until it is online.";
    let app = app_host(context);
    let host_id = app.service.peer_account_host_id().await.ok_or(NOT_PUBLISHED)?;
    let account = context.services.account();
    let credential = account.host_site_credential(&host_id).await.ok_or(NOT_PUBLISHED)?;
    let account_url = account.resolve_api_url("/").await.map_err(|_| NOT_PUBLISHED)?;
    let team = app.service.store().lock().owner_only_file().ok_or(NOT_PUBLISHED)?;
    let public_key = app.service.store().lock().identity().ok_or(NOT_PUBLISHED)?.public_key;
    let private_network = private_network_only(context);
    Ok(LoginWindowSeed { account_url, host_id, machine_token: credential.machine_token, public_key, private_network, team })
}

fn register(registry: &mut Registry, context: &Context) {
    let app = app_host(context);
    for channel in GROUP.requests {
        let service = Arc::clone(&app.service);
        registry.register(channel, move |call: Call| {
            let service = Arc::clone(&service);
            async move {
                codebot_host::rpc::handle(&service, &call.method, &call.params).await.map_err(|error| error.to_rpc())
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_new_access_level_tells_the_connected_people() {
        use codebot_host_admin::access::Change;
        use std::sync::atomic::{AtomicUsize, Ordering};

        let (context, _folder) = super::capability_guard::test_context();
        let told = Arc::new(AtomicUsize::new(0));
        let count = Arc::clone(&told);
        app_host(&context).team_api().routes().on_access_change(Box::new(move || {
            count.fetch_add(1, Ordering::SeqCst);
        }));
        let access = Arc::clone(crate::channels::host_admin::host_admin(&context).access());
        let agents = ["agent-1".to_string()];
        let everyone = serde_json::Map::from_iter([("agent-1".to_string(), serde_json::json!("none"))]);
        let change = Change { revision: 0, everyone, roles: Vec::new() };
        let saved = tokio::task::spawn_blocking(move || access.set("server-1", &change, &agents, &agents).is_ok());
        assert!(saved.await.unwrap());
        assert_eq!(told.load(Ordering::SeqCst), 1);
    }

    /// The Vault writes the key copies of the agents on a thread of its own at the start, and it asks the rules for
    /// members there, which can be before the groups made the host.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_thread_without_a_runtime_can_ask_for_the_host_first() {
        let (context, _folder) = super::capability_guard::test_context();
        let asked = context.clone();
        std::thread::spawn(move || {
            use codebot_agent_host::member_rules::MemberRules as _;
            crate::member_rules::member_rules(&asked).member_of_agent("agent-1");
        })
        .join()
        .expect("no panic");
        let first = host_core(&context);
        assert!(Arc::ptr_eq(&first, &app_host(&context)), "the app has one host");
    }

    /// The renderer reads `host:get-status` at the start (`servers-context.tsx`) and `host:get-presence` for the
    /// local server: both answer through the registered core, with a status of an unconfigured host.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn get_status_and_presence_answer_through_the_core() {
        use codebot_bridge::server::{ServerConfig, serve};
        use serde_json::{Value, json};
        use std::time::Duration;
        use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

        crate::channels::use_test_keys(None);
        let data = tempfile::tempdir().unwrap();
        let config = crate::ServicesConfig::with_shared_folders(vec![]).with_user_data(data.path().to_path_buf());
        let services = crate::Services::register_with(config);
        let background = services.background.clone();
        let (client, server_side) = tokio::io::duplex(1 << 16);
        let (read, write) = tokio::io::split(server_side);
        let cancel = tokio_util::sync::CancellationToken::new();
        tokio::spawn(serve(BufReader::new(read), write, services.registry, ServerConfig::default(), cancel));
        let (client_read, mut client_write) = tokio::io::split(client);
        let mut lines = BufReader::new(client_read).lines();
        let mut answers = Vec::new();
        for (id, method) in [(1, "host:get-status"), (2, "host:get-presence")] {
            let request = json!({ "id": id, "method": method, "params": [] });
            client_write.write_all(format!("{request}\n").as_bytes()).await.unwrap();
            let answer = loop {
                let line = tokio::time::timeout(Duration::from_secs(10), lines.next_line())
                    .await
                    .expect("an answer within 10 s")
                    .unwrap()
                    .unwrap();
                let message: Value = serde_json::from_str(&line).unwrap();
                if message["id"] == id {
                    break message;
                }
            };
            answers.push(answer);
        }
        tokio::time::timeout(Duration::from_secs(10), background.shutdown()).await.expect("the background stops");
        let status = &answers[0]["result"];
        assert_eq!(status["configured"], json!(false), "{}", answers[0]);
        assert_eq!(status["phase"], json!("unconfigured"), "{}", answers[0]);
        assert_eq!(status["apiOnline"], json!(false), "{}", answers[0]);
        assert_eq!(answers[1]["result"]["serverId"], Value::Null, "{}", answers[1]);
    }

    #[test]
    fn the_requests_are_those_of_the_host_crate() {
        assert_eq!(GROUP.requests, codebot_host::rpc::REQUESTS);
        assert_eq!(GROUP.events, [codebot_host::rpc::EVENT]);
    }
}
