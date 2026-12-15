//! The `app` channels against `app-handlers.ts`, `app-inputs.ts`, `setup-store.ts`, `installed-fonts.ts` and
//! `private-network-detection.ts`.
use super::*;
use async_trait::async_trait;
use codebot_app_services::{AgentService, HostService, ServiceError, ShellEffects};
use std::sync::Mutex;

#[derive(Default)]
struct Fake {
    calls: Mutex<Vec<String>>,
    apply_fails: bool,
    feed: Option<String>,
}

impl Fake {
    fn calls(&self) -> Vec<String> {
        self.calls.lock().unwrap().clone()
    }
    fn note(&self, call: String) {
        self.calls.lock().unwrap().push(call);
    }
}

#[async_trait]
impl AgentService for Fake {
    async fn set_preferred_provider(&self, provider: &str, model: Option<&str>) -> Result<(), ServiceError> {
        self.note(format!("provider {provider} {model:?}"));
        Ok(())
    }
    async fn initialize_agent(&self) -> Result<(), ServiceError> {
        self.note("initialize".to_owned());
        Ok(())
    }
}

#[async_trait]
impl HostService for Fake {
    async fn apply_network_route(&self) -> Result<(), ServiceError> {
        self.note("apply".to_owned());
        if self.apply_fails { Err(ServiceError::not_ready()) } else { Ok(()) }
    }
}

#[async_trait]
impl ShellEffects for Fake {
    async fn open_link(&self, url: &str) -> Result<(), ServiceError> {
        self.note(format!("link {url}"));
        Ok(())
    }
    async fn installer_download_url(&self) -> Option<String> {
        self.feed.clone()
    }
    async fn open_html_in_browser(&self, html: &str) -> Result<(), ServiceError> {
        self.note(format!("html {html}"));
        Ok(())
    }
}

fn services(fake: &Arc<Fake>) -> AppServices {
    let services = AppServices::not_ready();
    services.install_agents(fake.clone());
    services.install_host(fake.clone());
    services.install_shell(fake.clone());
    services
}

fn text(error: &RpcError) -> String {
    format!("{error:?}")
}

#[test]
fn the_setup_input_is_that_of_parse_setup() {
    assert_eq!(
        parse_setup(&json!({ "preferredProvider": "codex", "preferredModel": null })),
        Ok(("codex".to_owned(), None))
    );
    assert_eq!(parse_setup(&json!([])), Err("Setup input is required.".to_owned()));
    assert_eq!(parse_setup(&json!({ "preferredProvider": "nope" })), Err("Unknown provider.".to_owned()));
    assert_eq!(
        parse_setup(&json!({ "preferredProvider": "codex" })),
        Err("Unknown model.".to_owned()),
        "a missing model is undefined, not null"
    );
    assert_eq!(
        parse_setup(&json!({ "preferredProvider": "codex", "preferredModel": 3 })),
        Err("Unknown model.".to_owned())
    );
}

#[tokio::test]
async fn save_setup_writes_the_file_then_sets_the_provider_and_starts_the_agent() {
    let folder = tempfile::tempdir().unwrap();
    let fake = Arc::new(Fake::default());
    let input = json!({ "preferredProvider": "claude", "preferredModel": null });
    let state = save_setup(folder.path().to_path_buf(), services(&fake), input).await.unwrap();
    assert_eq!(state, json!({ "completed": true, "preferredProvider": "claude", "preferredModel": null }));
    assert_eq!(fake.calls(), ["provider claude None", "initialize"]);
    let file: Value =
        serde_json::from_str(&std::fs::read_to_string(folder.path().join(app_prefs::SETUP_FILE)).unwrap()).unwrap();
    assert_eq!(file["version"], 2);
    assert_eq!(file["preferredProvider"], "claude");
    assert!(file.get("preferredModel").is_none(), "a null model is left out: {file}");
    assert!(file["completedAt"].as_str().unwrap().ends_with('Z'));
    assert_eq!(app_prefs::read_setup_state(folder.path()).unwrap(), state, "readSetupState reads it back");

    let refused = save_setup(folder.path().to_path_buf(), services(&fake), json!({})).await.unwrap_err();
    assert!(text(&refused).contains("Unknown provider."), "{}", text(&refused));
    assert_eq!(fake.calls().len(), 2, "a refused input changes nothing");
}

#[test]
fn the_route_input_and_the_tailnet_address_are_those_of_electron() {
    assert_eq!(network::parse_route(&json!({ "route": "private" })), Ok(json!({ "route": "private" })));
    assert_eq!(network::parse_route(&json!({ "route": "other" })), Err("The network route is required.".to_owned()));
    assert_eq!(network::parse_route(&json!("codebot")), Err("The network route is required.".to_owned()));
    assert!(network::has_tailnet_address("utun4: flags=8051\n\tinet6 FD7A:115C:A1E0::1234 prefixlen 48\n"));
    assert!(network::has_tailnet_address("    inet6 fd7a:115c:a1e0:ab12::1/128 scope global\n"));
    assert!(network::has_tailnet_address("   Link-local IPv6 Address . . . : fd7a:115c:a1e0::5%12\n"));
    assert!(!network::has_tailnet_address("inet6 fd7a:115c:a1e1::1 prefixlen 48\ninet 100.64.0.1\n"));
}

#[tokio::test]
async fn the_route_is_saved_and_put_back_when_the_host_cannot_apply_it() {
    let folder = tempfile::tempdir().unwrap();
    let route = Arc::new(Preference::new(&REMOTE_NETWORK_ROUTE, folder.path()));
    let read = network::get_route(Arc::clone(&route)).await.unwrap();
    assert_eq!(read["route"], "codebot");
    assert!(read["tailscaleConnected"].is_boolean());

    let fake = Arc::new(Fake::default());
    let saved = network::set_route(Arc::clone(&route), services(&fake), json!({ "route": "private" })).await.unwrap();
    assert_eq!(saved["route"], "private");
    let file = std::fs::read_to_string(folder.path().join(REMOTE_NETWORK_ROUTE.file)).unwrap();
    assert_eq!(file, "{\"version\":1,\"route\":\"private\"}\n");

    let failing = Arc::new(Fake { apply_fails: true, ..Fake::default() });
    let error = network::set_route(Arc::clone(&route), services(&failing), json!({ "route": "codebot" })).await;
    assert!(error.is_err());
    assert_eq!(failing.calls(), ["apply"]);
    assert_eq!(route.get().unwrap(), json!({ "route": "private" }), "the previous route is back");
    let file = std::fs::read_to_string(folder.path().join(REMOTE_NETWORK_ROUTE.file)).unwrap();
    assert!(file.contains("\"private\""), "{file}");

    std::fs::write(folder.path().join(REMOTE_NETWORK_ROUTE.file), "{\"version\":2,\"route\":\"private\"}").unwrap();
    let other = Arc::new(Preference::new(&REMOTE_NETWORK_ROUTE, folder.path()));
    assert_eq!(other.get().unwrap(), json!({ "route": "codebot" }), "another version keeps the default");
}

#[tokio::test]
async fn open_external_opens_the_page_of_the_destination() {
    assert_eq!(
        external_destination(&json!("opencode-auth"), String::new),
        Ok(Some("https://opencode.ai/auth".to_owned()))
    );
    assert_eq!(external_destination(&json!("download"), String::new), Ok(None));
    assert_eq!(external_destination(&json!("nope"), String::new), Err("Unknown external destination.".to_owned()));
    assert_eq!(external_destination(&json!(3), String::new), Err("Unknown external destination.".to_owned()));

    let fake = Arc::new(Fake::default());
    let facts = Facts { version: Some("1.2.3".to_owned()), packaged: true };
    open_external(services(&fake), facts.clone(), json!("changelog")).await.unwrap();
    open_external(services(&fake), facts.clone(), json!("report-problem")).await.unwrap();
    let error = open_external(services(&fake), facts.clone(), json!("download")).await.unwrap_err();
    assert!(text(&error).contains("No update server is set."), "{}", text(&error));
    let calls = fake.calls();
    assert_eq!(calls[0], "link https://github.com/ibrahimbisen/CodeBot/releases");
    assert!(calls[1].starts_with("link https://github.com/") && calls[1].contains("version=1.2.3"), "{}", calls[1]);
    assert!(!calls[1].contains("install-source"), "a packaged app is not built from source");
    assert_eq!(calls.len(), 2);

    let feed = Arc::new(Fake { feed: Some("https://updates.example/CodeBot.dmg".to_owned()), ..Fake::default() });
    open_external(services(&feed), facts, json!("download")).await.unwrap();
    assert_eq!(feed.calls(), ["link https://updates.example/CodeBot.dmg"]);
}

#[tokio::test]
async fn open_html_in_browser_checks_the_text_as_require_string() {
    assert_eq!(html_input(&json!("<p>x</p>")), Ok("<p>x</p>"));
    assert_eq!(html_input(&json!(" \n")), Err("HTML is required.".to_owned()));
    assert_eq!(html_input(&json!(null)), Err("HTML is required.".to_owned()));
    assert_eq!(html_input(&json!("x".repeat(4 * 1024 * 1024 + 1))), Err("HTML is too long.".to_owned()));
    let fake = Arc::new(Fake::default());
    open_html_in_browser(services(&fake), json!("<b>hi</b>")).await.unwrap();
    assert_eq!(fake.calls(), ["html <b>hi</b>"]);
    assert!(open_html_in_browser(AppServices::not_ready(), json!("<b>hi</b>")).await.is_err());
}

#[test]
fn the_font_list_is_parsed_as_parse_font_families() {
    let output = "Zapfino\r\n.SF NS\nArial\n  Helvetica Neue  \nArial\nbad;name\n\nä Font\nalpha\n";
    // Electron's order (`localeCompare` in Node 24: the space sorts before letters, so "ä Font" comes first).
    assert_eq!(fonts::parse_font_families(output), ["ä Font", "alpha", "Arial", "Helvetica Neue", "Zapfino"]);
    assert!(fonts::is_app_font_family("Noto Sans"));
    assert!(!fonts::is_app_font_family(" Noto"));
    assert!(!fonts::is_app_font_family(""));
    assert!(!fonts::is_app_font_family(&"x".repeat(129)));
    assert!(!fonts::is_app_font_family("a\u{7}b"));
}

#[tokio::test]
async fn the_installed_fonts_of_this_computer_are_listed() {
    let families = fonts::list().await;
    let mut sorted = families.clone();
    sorted.dedup();
    assert_eq!(sorted.len(), families.len());
    if cfg!(target_os = "macos") {
        assert!(families.iter().any(|family| family == "Helvetica"), "{families:?}");
    }
}

#[test]
fn the_privacy_pages_are_external_destinations() {
    assert_eq!(
        external_destination(&json!("mac-full-disk-access"), String::new),
        Ok(Some("x-apple.systempreferences:com.apple.preference.security?Privacy_AllFiles".to_owned()))
    );
    assert_eq!(
        external_destination(&json!("mac-files-and-folders"), String::new),
        Ok(Some("x-apple.systempreferences:com.apple.preference.security?Privacy_FilesAndFolders".to_owned()))
    );
}

#[test]
fn the_folder_check_lists_only_refused_folders() {
    let folder = tempfile::tempdir().unwrap();
    let readable = folder.path().to_string_lossy().into_owned();
    let missing = folder.path().join("gone").to_string_lossy().into_owned();
    let answer = check_folder_access(folder.path(), &json!({ "folders": [readable, missing, "relative/path"] })).unwrap();
    assert_eq!(answer, json!({ "blocked": [] }));
    assert_eq!(check_folder_access(folder.path(), &json!({})), Err("Folders are required.".to_owned()));
    assert_eq!(check_folder_access(folder.path(), &json!({ "folders": [3] })), Err("Invalid folders.".to_owned()));
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let locked = folder.path().join("locked");
        std::fs::create_dir(&locked).unwrap();
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o000)).unwrap();
        let root = std::fs::read_dir(&locked).is_ok();
        let path = locked.to_string_lossy().into_owned();
        let answer = check_folder_access(folder.path(), &json!({ "folders": [path.clone(), path.clone()] }));
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o755)).unwrap();
        if !root {
            let blocked = answer.unwrap()["blocked"].as_array().cloned().unwrap();
            assert_eq!(blocked.len(), 1);
            assert_eq!(blocked[0]["path"], json!(path));
            assert_eq!(blocked[0]["appData"], json!(false));
            assert_eq!(blocked[0]["pane"], json!("mac-full-disk-access"));
        }
    }
}
