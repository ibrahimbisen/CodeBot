use codebot_agent_host::host::HostHooks;
use codebot_agent_host::providers::runtime::ProviderRuntimeOptions;
use codebot_agent_host::providers::ProviderContext;
use codebot_agent_host::{AgentHost, AgentHostConfig};
use codebot_app_services::AppServices;
use codebot_db::endpoints::MainDb;
use codebot_provider_admin::manager::{ManagerOptions, ProviderRuntimeManager, RuntimeHooks};
use std::sync::Arc;

struct Defaults;
impl RuntimeHooks for Defaults {}

struct Copies(ProviderRuntimeManager);
impl ProviderContext for Copies {
    fn bundled_executable(&self, provider: &str) -> Option<String> {
        self.0.agent_executable(provider).map(|path| path.display().to_string())
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_real_download_is_found_and_its_sign_in_page_is_captured() {
    let folder = tempfile::tempdir().unwrap();
    let manager = ProviderRuntimeManager::new(ManagerOptions::new(folder.path().join("provider-runtimes"), None, Arc::new(Defaults)));
    manager.initialize().await.unwrap();
    for provider in ["claude", "codex"] {
        manager.download_and_wait(provider).await.unwrap_or_else(|error| panic!("{provider}: {}", error.message));
        eprintln!("TMP {provider} {:?}", manager.agent_executable(provider));
    }
    let host = AgentHost::with_hooks(
        AgentHostConfig {
            user_data: folder.path().join("userData"),
            home: folder.path().join("home"),
            app_version: "0.0.0".into(),
            db: Arc::new(MainDb::new(None)),
            services: AppServices::not_ready(),
        },
        HostHooks { providers: ProviderRuntimeOptions::default(), ..HostHooks::default() },
    );
    host.providers().set_context(Arc::new(Copies(manager.clone())));
    for provider in ["claude", "codex"] {
        host.run(move |host| async move { host.providers().cli_installed(provider).await }).await.unwrap();
        let status = host.providers().status();
        let row = status["providers"].as_array().unwrap().iter().find(|row| row["id"] == provider).unwrap().clone();
        eprintln!("TMP {provider} state={} version={} source={} message={}", row["state"], row["version"], row["cliSource"], row["message"]);
        assert_eq!(row["state"], "sign-in-required", "{row}");
    }
    let opened = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
    let pages = Arc::clone(&opened);
    let open: codebot_agent_host::providers::runtime::OpenPage = Arc::new(move |url| {
        pages.lock().unwrap().push(url);
        Box::pin(async { Ok(()) })
    });
    host.run(move |host| async move { host.providers().connect_provider("claude", open, "global").await.map(|_| ()).map_err(|e| e.message()) })
        .await
        .unwrap()
        .unwrap();
    for _ in 0..120 {
        if !opened.lock().unwrap().is_empty() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(250)).await;
    }
    let page = opened.lock().unwrap().first().cloned().expect("Connect opens the sign-in page");
    let url = url::Url::parse(&page).unwrap();
    eprintln!("TMP page host={} path={} parameters={}", url.host_str().unwrap(), url.path(), url.query_pairs().count());
    let state = url.query_pairs().any(|(name, value)| name == "state" && !value.is_empty());
    assert!(state, "the whole address arrives");
    host.run(|host| async move { host.providers().cancel_provider_sign_in("claude").await.map(|_| ()).map_err(|e| e.message()) })
        .await
        .unwrap()
        .unwrap();
    if cfg!(windows) {
        let link = host
            .run(|host| async move { host.providers().start_provider_code_login("claude", true).await.map_err(|e| e.message()) })
            .await
            .unwrap()
            .unwrap();
        eprintln!("TMP link kind={} flow={}", link["kind"], link["flow"]);
        assert!(link["verificationUrl"].as_str().unwrap().starts_with("https://"));
        host.run(|host| async move { host.providers().cancel_provider_code_login("claude").await.map(|_| ()).map_err(|e| e.message()) })
            .await
            .unwrap()
            .unwrap();
    }
    if cfg!(windows) {
        installed_programs_are_found(folder.path(), &manager.agent_executable("claude").unwrap()).await;
    }
    manager.stop().await;
}

struct Nothing;
impl ProviderContext for Nothing {}

async fn installed_programs_are_found(folder: &std::path::Path, real: &std::path::Path) {
    let home = folder.join("user");
    let data = home.join("AppData").join("Roaming");
    let npm = data.join("npm");
    std::fs::create_dir_all(&npm).unwrap();
    std::fs::create_dir_all(home.join(".local").join("bin")).unwrap();
    #[allow(unsafe_code)]
    unsafe {
        std::env::set_var("USERPROFILE", &home);
        std::env::set_var("APPDATA", &data);
        std::env::set_var("LOCALAPPDATA", home.join("AppData").join("Local"));
    }
    let none = codebot_agent_host::providers::cli::resolve_cli("claude", None, None).await.unwrap_err();
    assert_eq!(none.code, "missing");
    let script = "@echo off\r\nif \"%1\"==\"auth\" goto login\r\necho 2.1.999 (Claude Code)\r\nexit /b 0\r\n:login\r\ncall \"%BROWSER%\" \"https://example.com/sign-in?a=1&state=xyz\"\r\nping -n 20 127.0.0.1 >nul\r\n";
    std::fs::write(npm.join("claude.cmd"), script).unwrap();
    let cli = codebot_agent_host::providers::cli::resolve_cli("claude", None, None).await.unwrap();
    eprintln!("TMP npm {} {}", cli.executable, cli.version);
    assert!(cli.executable.ends_with("claude.cmd") && cli.version == "2.1.999");
    let host = AgentHost::with_hooks(
        AgentHostConfig {
            user_data: folder.join("userData2"),
            home: folder.join("home2"),
            app_version: "0.0.0".into(),
            db: Arc::new(MainDb::new(None)),
            services: AppServices::not_ready(),
        },
        HostHooks { providers: ProviderRuntimeOptions::default(), ..HostHooks::default() },
    );
    host.providers().set_context(Arc::new(Nothing));
    let link = host
        .run(|host| async move { host.providers().start_provider_code_login("claude", true).await.map_err(|e| e.message()) })
        .await
        .unwrap()
        .unwrap();
    eprintln!("TMP npm sign-in {link}");
    assert_eq!(link["verificationUrl"], "https://example.com/sign-in?a=1&state=xyz");
    host.run(|host| async move { host.providers().cancel_provider_code_login("claude").await.map(|_| ()).map_err(|e| e.message()) })
        .await
        .unwrap()
        .unwrap();
    std::fs::remove_file(npm.join("claude.cmd")).unwrap();
    std::fs::copy(real, home.join(".local").join("bin").join("claude.exe")).unwrap();
    let cli = codebot_agent_host::providers::cli::resolve_cli("claude", None, None).await.unwrap();
    eprintln!("TMP installed {} {}", cli.executable, cli.version);
    assert!(cli.executable.ends_with("claude.exe"));
}
