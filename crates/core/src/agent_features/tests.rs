use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use codebot_agent_host::providers::AgentGitConfig;
use codebot_db::endpoints::MainDb;
use codebot_remote::cua::Endpoint;
use codebot_remote::mcp::{PermissionRead, PermissionReader};
use codebot_remote::permissions::ComputerUsePermission;
use codebot_remote::process::{SpawnSpec, Spawner};
use codebot_remote::supervisor::Options;
use serde_json::json;

use super::*;
use crate::channels::{App, Renderer};
use crate::{Services, ServicesConfig};

struct Rig {
    services: Services,
    context: Context,
    _folder: tempfile::TempDir,
}

impl Rig {
    fn new() -> Self {
        let folder = tempfile::tempdir().unwrap();
        let data = folder.path().to_path_buf();
        let services =
            Services::register_with(ServicesConfig::with_shared_folders(Vec::new()).with_user_data(data.clone()));
        let context = Context::new(
            App { user_data: data.clone(), ..App::default() },
            Arc::new(MainDb::new(Some(data))),
            services.background.app.clone().expect("the app's preference files"),
            services.background.clone(),
            Renderer::default(),
        );
        Self { services, context, _folder: folder }
    }

    fn host(&self) -> Arc<AgentHost> {
        crate::channels::agent::host(&self.context)
    }

    fn admin(&self) -> Arc<HostAdmin> {
        crate::channels::host_admin::host_admin(&self.context)
    }

    async fn stop(self) {
        tokio::time::timeout(Duration::from_secs(10), self.services.background.shutdown()).await.unwrap();
    }
}

async fn until(what: &str, ready: impl Fn() -> bool) {
    for _ in 0..200 {
        if ready() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    panic!("{what}");
}

fn server_names(host: &AgentHost) -> Vec<String> {
    mcp::gateway(host).built_in().unwrap().into_iter().map(|server| server.name).collect()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_feature_switches_and_the_browser_switch_open_and_close_the_agent_tools() {
    let rig = Rig::new();
    let (host, admin) = (rig.host(), rig.admin());
    let gate = host.tools().gate();
    assert!(!gate.features["routines"] && gate.features["remoteDesktop"] && gate.browser, "{gate:?}");

    admin.stores().advanced_features.set(json!({ "routines": true, "channels": true, "remoteDesktop": false })).unwrap();
    admin.stores().browser_switch.set(json!({ "enabled": false })).unwrap();
    let gate = host.tools().gate();
    assert!(gate.features["routines"] && gate.features["channels"], "{gate:?}");
    assert!(!gate.features["marketplace"] && !gate.features["remoteDesktop"] && !gate.browser, "{gate:?}");
    rig.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn agents_get_the_choice_of_the_user_for_opening_threads() {
    let rig = Rig::new();
    let host = rig.host();
    assert!(host.tools().gate().threads_on_request);
    let saved = json!({ "serverId": "local", "payload": { "opening": "when-helpful" } });
    Prefs::shared(&rig.context).answer("replies:set-thread-opening", &saved, &|_, _| {}).unwrap().unwrap();
    assert!(!host.tools().gate().threads_on_request);
    rig.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_turn_limit_and_the_time_zone_come_from_the_server_settings() {
    let rig = Rig::new();
    let admin = rig.admin();
    let stores = admin.stores();
    assert_eq!(turn_limit(stores), Value::Null);
    assert_eq!(chosen_timezone(stores), None);
    stores.host_turn_limits.set(json!({ "turnLimit": 3, "agentTaskLimit": null })).unwrap();
    stores.server_timezone.set(json!({ "timezone": "Asia/Tokyo" })).unwrap();
    assert_eq!(turn_limit(stores), json!(3));
    assert_eq!(chosen_timezone(stores).as_deref(), Some("Asia/Tokyo"));
    rig.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_agents_and_the_picker_follow_the_hidden_and_the_renamed_models() {
    let rig = Rig::new();
    let folder = rig.context.user_data.clone();
    std::fs::write(
        folder.join("codebot-model-visibility-v1.json"),
        r#"{"version":1,"providers":{"codex":{"hidden":["model-b"]}}}"#,
    )
    .unwrap();
    std::fs::write(
        folder.join("codebot-model-names-v1.json"),
        r#"{"version":1,"providers":{"codex":{"names":{"model-a":"My model"}}}}"#,
    )
    .unwrap();
    let host = rig.host();
    let visibility = host.providers().model_visibility();
    let models = vec![
        json!({ "provider": "codex", "id": "model-a", "name": "Model A" }),
        json!({ "provider": "codex", "id": "model-b", "name": "Model B" }),
    ];
    assert_eq!(visibility.hidden_in("codex"), Some(HashSet::from(["model-b".to_owned()])));
    assert_eq!(visibility.hidden_in("claude"), None);
    assert_eq!(visibility.model_name("codex", "model-a").as_deref(), Some("My model"));
    assert_eq!(visibility.named(models.clone())[0]["name"], "My model");
    let asked = Arc::clone(&host);
    let picked = host.run(move |_| async move { asked.providers().model_visibility().picker(models).await });
    let picked = tokio::time::timeout(Duration::from_secs(10), picked).await.expect("the agent thread waits").unwrap();
    assert_eq!(picked.iter().map(|model| model["id"].as_str().unwrap()).collect::<Vec<_>>(), ["model-a"]);
    rig.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_connected_github_gives_the_agents_its_tools_and_its_git_sign_in() {
    use codebot_connectors::github::http::{Http, HttpError, HttpRequest, HttpResponse};
    use codebot_connectors::github::{GitHubParts, tools::MCP_SERVER_URL};
    use codebot_connectors::{ConnectorsConfig, GITHUB_CONNECTOR_FILE};
    use codebot_services::connectors::{ConnectorStore, GitHubAppConfig, GitHubRecord};

    struct Offline;
    impl Http for Offline {
        fn send(
            &self,
            _request: HttpRequest,
            _cancel: tokio_util::sync::CancellationToken,
        ) -> codebot_connectors::effects::Pending<Result<HttpResponse, HttpError>> {
            Box::pin(async { Err(HttpError::Failed("offline".into())) })
        }
    }

    let rig = Rig::new();
    let cipher = rig.context.cipher(crate::channels::SECRET_STORAGE_UNAVAILABLE);
    let record = GitHubRecord {
        access_token: "ghu_test_token".into(),
        access_token_expires_at: None,
        refresh_token: None,
        refresh_token_expires_at: None,
        login: "octo".into(),
        user_id: 7.0,
        avatar_url: None,
        mcp_proxy: None,
    };
    let file = rig.context.user_data.join(GITHUB_CONNECTOR_FILE);
    ConnectorStore::<GitHubRecord>::new(file, Box::new(cipher.clone())).write(record, || true).unwrap();
    let connectors = rig.context.shared(|context| {
        let mut config = ConnectorsConfig::new(context.user_data.clone());
        config.cipher = Some(cipher);
        config.github_parts = Some(GitHubParts {
            app: Some(GitHubAppConfig { client_id: "Iv1.test".into(), slug: "test-app".into() }),
            http: Arc::new(Offline),
            proxy: false,
            ..GitHubParts::system("http://127.0.0.1:9".into())
        });
        Connectors::build(config)
    });
    let host = rig.host();
    connectors.start().await;

    assert_eq!(server_names(&host), ["github"]);
    let server = mcp::gateway(&host).built_in().unwrap().remove(0);
    assert_eq!(server.url, MCP_SERVER_URL);
    assert_eq!(AppGitHub(Arc::clone(&connectors)).mcp_authorization().await.unwrap().as_deref(), Some("ghu_test_token"));
    let shell = shell_environment(&connectors);
    assert!(shell["GIT_CONFIG_PARAMETERS"].as_str().is_some_and(|value| value.contains("credential")), "{shell}");
    let names = |git| -> Vec<String> {
        let environment = crate::agent_wiring::agent_environment(&rig.context, git);
        environment.into_iter().map(|(name, _)| name).filter(|name| name.starts_with("GIT_CONFIG_")).collect()
    };
    assert_eq!(names(AgentGitConfig::Parameters), ["GIT_CONFIG_PARAMETERS"]);
    let counted = names(AgentGitConfig::Count);
    assert!(counted.iter().any(|name| name == "GIT_CONFIG_COUNT"), "{counted:?}");
    assert!(!counted.iter().any(|name| name == "GIT_CONFIG_PARAMETERS"), "{counted:?}");
    rig.stop().await;
}

#[cfg(unix)]
struct FakeDriver;

#[cfg(unix)]
impl Spawner for FakeDriver {
    fn spawn(&self, spec: &SpawnSpec) -> std::io::Result<tokio::process::Child> {
        let listener = tokio::net::UnixListener::bind(&spec.args[2])?;
        tokio::spawn(async move {
            let mut connections = Vec::new();
            while let Ok((connection, _)) = listener.accept().await {
                connections.push(connection);
            }
        });
        tokio::process::Command::new("sleep").arg("60").kill_on_drop(true).spawn()
    }
}

#[cfg(unix)]
struct Permissions(Arc<AtomicBool>);

#[cfg(unix)]
impl PermissionReader for Permissions {
    fn read<'a>(
        &'a self,
        _command: &'a Path,
        _args: &'a [String],
        _platform: &'a str,
        _wayland: bool,
    ) -> std::pin::Pin<Box<dyn Future<Output = Result<PermissionRead, String>> + Send + 'a>> {
        let accessibility = self.0.load(Ordering::SeqCst);
        Box::pin(async move {
            Ok(PermissionRead {
                permissions: vec![
                    ComputerUsePermission { id: MacPermissionId::ScreenRecording, granted: true },
                    ComputerUsePermission { id: MacPermissionId::Accessibility, granted: accessibility },
                ],
                wayland_input_refused: false,
            })
        })
    }
}

#[cfg(unix)]
fn fake_computer_use(rig: &Rig, accessibility: &Arc<AtomicBool>) -> Arc<ComputerUse> {
    let accessibility = Arc::clone(accessibility);
    rig.context.shared(|context| {
        let directory = context.user_data.join("cua").to_string_lossy().into_owned();
        let options = Options::new(
            Some(context.user_data.join("driver")),
            Endpoint::UnixSocket { directory },
            "darwin",
            true,
            "com.example.host",
        );
        ComputerUse::new(options, Arc::new(FakeDriver), Arc::new(Permissions(accessibility)), &context.user_data)
    })
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn computer_use_reaches_the_agents_when_its_switch_goes_on_and_leaves_them_when_it_goes_off() {
    let rig = Rig::new();
    let driver = fake_computer_use(&rig, &Arc::new(AtomicBool::new(true)));
    let (host, admin) = (rig.host(), rig.admin());
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert!(driver.mcp_server().is_none(), "the driver runs although the switch is off");
    assert!(server_names(&host).is_empty());

    admin.stores().advanced_features.set(json!({ "computerUse": true })).unwrap();
    until("the driver did not start", || driver.mcp_server().is_some()).await;
    assert_eq!(server_names(&host), ["computer_use"]);
    assert!(host.tools().missing_permissions().is_empty());

    admin.stores().advanced_features.set(json!({ "computerUse": false })).unwrap();
    assert!(server_names(&host).is_empty());
    driver.stop().await;
    rig.stop().await;
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn computer_use_starts_with_the_app_and_names_the_permission_it_does_not_have() {
    let rig = Rig::new();
    let accessibility = Arc::new(AtomicBool::new(false));
    let driver = fake_computer_use(&rig, &accessibility);
    rig.admin().stores().advanced_features.set(json!({ "computerUse": true })).unwrap();
    let host = rig.host();
    until("the permissions were not read", || !host.tools().missing_permissions().is_empty()).await;
    assert_eq!(host.tools().missing_permissions(), ["Accessibility"]);
    assert!(server_names(&host).is_empty());

    accessibility.store(true, Ordering::SeqCst);
    driver.state().await;
    assert_eq!(server_names(&host), ["computer_use"]);
    driver.stop().await;
    rig.stop().await;
}
