//! Tab sessions of the Tauri app's browser (W-10, `app/sessions.rs`) against the pinned test Chrome: an agent with its
//! own profile keeps its own cookies, `clearAgentSession` really clears them, a profile's proxy (with its sign-in) carries
//! the profile's tabs, a missing profile is refused, and a profile whose proxy is gone no longer uses it. Loopback pages
//! and a local fake proxy only; temp folders only (never a browser profile of the person).
mod common;
use codebot_browser::app::inputs;
use codebot_browser::app::sessions::{TabSessionOptions, sessions_root};
use codebot_browser::app::text::source_text;
use codebot_browser::app::{AppConfig, AppShell, BoxFuture, BrowserApp, FilePick, WindowMetrics};
use codebot_browser::profiles::{TabSession, agent_browser_session_key};
use codebot_browser::screencast::Frame;
use common::*;
use serde_json::{Value, json};
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

struct Quiet;

impl AppShell for Quiet {
    fn display_state(&self, _state: Value) {}
    fn live_view(&self, _owner: &str, _event: Value) {}
    fn live_frame(&self, _owner: &str, _tab_id: &str, _sequence: u64, _frame: Arc<Frame>) {}
    fn pick_files(&self, _owner: &str, _pick: FilePick) -> BoxFuture<Option<Vec<String>>> {
        Box::pin(async { None })
    }
    fn ask_browser_download(&self) -> BoxFuture<bool> {
        Box::pin(async { false })
    }
    fn view_window(&self, _target: inputs::ViewTarget) -> Option<WindowMetrics> {
        Some(WindowMetrics { zoom: 1.0, scale: 1.0 })
    }
    fn redact(&self, text: &str) -> String {
        text.to_string()
    }
    fn log(&self, what: &str, error: &str) {
        eprintln!("app log: {what}: {error}");
    }
}

const PROFILE: &str = "0123456789abcdef0123456789abcdef";
const GONE: &str = "fedcba9876543210fedcba9876543210";

/// The app's answers (the core's `Prefs` in the shell): agent-a has its own profile, agent-p the named profile
/// `PROFILE` with `proxy`, agent-gone a profile that no longer exists, every other agent the shared browser.
struct Options {
    proxy: Mutex<Option<Value>>,
    changed: Mutex<u32>,
}

impl TabSessionOptions for Options {
    fn browser_profile(&self, agent_id: &str) -> Result<Value, String> {
        Ok(match agent_id {
            "agent-a" => json!({"kind": "agent"}),
            "agent-p" => json!({"kind": "profile", "profileId": PROFILE}),
            "agent-gone" => json!({"kind": "profile", "profileId": GONE}),
            _ => json!({"kind": "shared"}),
        })
    }

    fn profile_exists(&self, profile_id: &str) -> Result<bool, String> {
        Ok(profile_id == PROFILE)
    }

    fn profile_proxy(&self, profile_id: &str) -> Result<Option<Value>, String> {
        Ok(if profile_id == PROFILE { self.proxy.lock().unwrap().clone() } else { None })
    }

    fn proxy_status_changed(&self) {
        *self.changed.lock().unwrap() += 1;
    }
}

fn config(root: &Path) -> AppConfig {
    let mut config = AppConfig::new(root.join("user-data"));
    config.env = [
        ("CODEBOT_BROWSER_SYSTEM", "0".to_string()),
        ("CODEBOT_CHROME_ROOT", chrome_root().display().to_string()),
        ("CODEBOT_BROWSER_COOKIE_IMPORT", "0".to_string()),
        ("CODEBOT_CHROME_DOWNLOAD", "0".to_string()),
    ]
    .into_iter()
    .map(|(key, value)| (key.to_string(), value))
    .collect();
    config.downloads_root = Some(root.join("downloads"));
    config
}

async fn respond(mut s: tokio::net::TcpStream, head: &str, body: &str) {
    let _ = s
        .write_all(format!("{head}Content-Type: text/html\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).as_bytes())
        .await;
}

async fn request(s: &mut tokio::net::TcpStream) -> String {
    let mut buf = vec![0u8; 8192];
    let n = s.read(&mut buf).await.unwrap_or(0);
    String::from_utf8_lossy(&buf[..n]).to_string()
}

/// `/set` sets the lasting cookie `who=a`; every other page shows the cookies it got in its title.
async fn cookie_site() -> u16 {
    let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = l.local_addr().unwrap().port();
    tokio::spawn(async move {
        while let Ok((mut s, _)) = l.accept().await {
            tokio::spawn(async move {
                let req = request(&mut s).await;
                let path = req.split_whitespace().nth(1).unwrap_or("/").to_string();
                let cookie = req.lines().find_map(|l| l.strip_prefix("Cookie: ")).unwrap_or("").to_string();
                if path == "/set" {
                    respond(s, "HTTP/1.1 200 OK\r\nSet-Cookie: who=a; Max-Age=3600; Path=/\r\n", "<title>set</title>set").await;
                } else {
                    respond(s, "HTTP/1.1 200 OK\r\n", &format!("<title>cookies:{cookie}</title>shown")).await;
                }
            });
        }
    });
    port
}

/// An HTTP proxy that wants `u` / `p@ss` and answers every page itself (`via-proxy`); `seen` counts the signed-in requests.
async fn fake_proxy(seen: Arc<Mutex<Vec<String>>>) -> u16 {
    let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = l.local_addr().unwrap().port();
    tokio::spawn(async move {
        while let Ok((mut s, _)) = l.accept().await {
            let seen = seen.clone();
            tokio::spawn(async move {
                let req = request(&mut s).await;
                // u:p@ss
                if !req.contains("Proxy-Authorization: Basic dTpwQHNz") {
                    respond(s, "HTTP/1.1 407 Proxy Authentication Required\r\nProxy-Authenticate: Basic realm=\"fake\"\r\n", "sign in").await;
                    return;
                }
                seen.lock().unwrap().push(req.lines().next().unwrap_or("").to_string());
                respond(s, "HTTP/1.1 200 OK\r\n", "<title>via-proxy</title>proxied").await;
            });
        }
    });
    port
}

fn open(url: &str, agent: Option<&str>) -> inputs::OpenInput {
    let mut v = json!({"url": url, "ownerThreadId": "thread-1"});
    if let Some(a) = agent {
        v["ownerAgentId"] = json!(a);
    }
    inputs::parse_open(&v).unwrap()
}

async fn title(app: &BrowserApp, id: &str, want: &str) -> String {
    let end = tokio::time::Instant::now() + Duration::from_secs(10);
    loop {
        let found = app.list_tabs().as_array().unwrap().iter().find(|t| t["id"] == id).map(|t| t["title"].as_str().unwrap_or("").to_string()).unwrap_or_default();
        if found == want || tokio::time::Instant::now() >= end {
            return found;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

fn id(tab: &Value) -> String {
    tab["id"].as_str().unwrap().to_string()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn agents_profiles_keep_their_own_cookies_and_proxy_and_clear_for_real() {
    if chrome().is_none() {
        eprintln!("SKIP: no Chrome install found");
        return;
    }
    let (site, seen) = (cookie_site().await, Arc::new(Mutex::new(vec![])));
    let proxy_port = fake_proxy(seen.clone()).await;
    let root = temp_dir("app-sessions");
    let config = config(&root);
    let options = Arc::new(Options {
        proxy: Mutex::new(Some(json!({"kind": "address", "proxyId": "1".repeat(32), "scheme": "http", "host": "127.0.0.1", "port": proxy_port, "username": "u", "password": "p@ss"}))),
        changed: Mutex::new(0),
    });
    let app = BrowserApp::start_with(config.clone(), Arc::new(Quiet), Some(options.clone())).await;
    let page = |path: &str| format!("http://127.0.0.1:{site}{path}");

    // 1. The agent's tabs share its own cookies; the shared browser does not get them.
    let a1 = id(&app.open(open(&page("/set"), Some("agent-a"))).await.unwrap());
    assert_eq!(title(&app, &a1, "set").await, "set");
    let shared = id(&app.open(open(&page("/show"), None)).await.unwrap());
    assert_eq!(title(&app, &shared, "cookies:").await, "cookies:", "the shared browser has no cookie of the agent");
    let a2 = id(&app.open(open(&page("/show"), Some("agent-a"))).await.unwrap());
    assert_eq!(title(&app, &a2, "cookies:who=a").await, "cookies:who=a");
    let agent = TabSession::Agent { key: agent_browser_session_key("agent-a") };
    assert_eq!(app.tab_ids_in_session(&agent), vec![a1.clone(), a2.clone()]);
    assert_eq!(app.list_tabs().as_array().unwrap().len(), 3);
    let folder = sessions_root(&config.user_data).join(format!("codebot-browser-agent-{}", agent_browser_session_key("agent-a")));
    assert!(folder.is_dir(), "the agent's Chrome profile is its own folder");

    // 2. Clearing is refused while a tab uses the session, then it empties the profile.
    let refused = app.clear_agent_session("agent-a").await.unwrap_err();
    assert_eq!(refused.message, source_text("error.backend.browserSessionInUse", &[]));
    app.close(&a1).await.unwrap();
    app.close(&a2).await.unwrap();
    app.clear_agent_session("agent-a").await.unwrap();
    let left: Vec<String> = std::fs::read_dir(&folder).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().to_string()).collect();
    assert_eq!(left, vec![codebot_browser::cookie_import::MARKER.to_string()], "only the marker that stops a new cookie import");
    let a3 = id(&app.open(open(&page("/show"), Some("agent-a"))).await.unwrap());
    assert_eq!(title(&app, &a3, "cookies:").await, "cookies:", "the cleared session has no cookie");
    app.close(&a3).await.unwrap();

    // 3. A named profile's tabs go through its proxy, signed in with its password.
    let p1 = id(&app.open(open("http://site.test/", Some("agent-p"))).await.unwrap());
    assert_eq!(title(&app, &p1, "via-proxy").await, "via-proxy");
    assert!(seen.lock().unwrap().iter().any(|l| l.starts_with("GET http://site.test/")), "{:?}", seen.lock().unwrap());
    assert_eq!(app.list_tab_sessions(), vec![(p1.clone(), TabSession::Profile { profile_id: PROFILE.into() })]);

    // 4. An agent whose profile is gone gets the TS refusal.
    let gone = app.open(open(&page("/show"), Some("agent-gone"))).await.unwrap_err();
    assert_eq!(gone.message, source_text("error.backend.browserProfileMissing", &[]));

    // 5. The proxy is removed from the profile: with a tab open nothing changes; once it is closed the session drops
    // the proxy, and the profile's next tab goes direct (no fake proxy: the made-up site does not exist).
    *options.proxy.lock().unwrap() = None;
    app.release_profile_proxy(PROFILE).await.unwrap();
    app.close(&p1).await.unwrap();
    app.release_profile_proxy(PROFILE).await.unwrap();
    let before = seen.lock().unwrap().len();
    let direct = app.open(open("http://site.test/", Some("agent-p"))).await;
    assert!(direct.is_err(), "{direct:?}");
    assert_eq!(seen.lock().unwrap().len(), before, "the old proxy got no request");

    app.shutdown().await;
    let _ = std::fs::remove_dir_all(&root);
}

fn proxy(port: u16, password: &str) -> Option<Value> {
    Some(json!({"kind": "address", "proxyId": "1".repeat(32), "scheme": "http", "host": "127.0.0.1", "port": port, "username": "u", "password": password}))
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_proxy_that_fails_is_named_to_the_person_and_its_state_follows_the_loads() {
    if chrome().is_none() {
        eprintln!("SKIP: no Chrome install found");
        return;
    }
    let seen = Arc::new(Mutex::new(vec![]));
    let good = fake_proxy(seen.clone()).await;
    let dead = {
        let gone = TcpListener::bind("127.0.0.1:0").await.unwrap();
        gone.local_addr().unwrap().port()
    };
    let root = temp_dir("app-proxy-failure");
    let config = config(&root);
    let options = Arc::new(Options { proxy: Mutex::new(proxy(dead, "p@ss")), changed: Mutex::new(0) });
    let app = BrowserApp::start_with(config.clone(), Arc::new(Quiet), Some(options.clone())).await;
    let proxy_id = "1".repeat(32);

    let error = app.open(open("http://site.test/", Some("agent-p"))).await.unwrap_err();
    assert_eq!(error.message, source_text("error.backend.browserProxyUnreachable", &[("name", "127.0.0.1")]));
    assert_eq!(app.proxy_failure(&proxy_id).as_deref(), Some("unreachable"));
    assert_eq!(*options.changed.lock().unwrap(), 1);

    *options.proxy.lock().unwrap() = proxy(good, "wrong");
    let refused = id(&app.open(open("http://site.test/", Some("agent-p"))).await.unwrap());
    assert_eq!(app.proxy_failure(&proxy_id).as_deref(), Some("signIn"));
    assert_eq!(*options.changed.lock().unwrap(), 2);
    assert!(seen.lock().unwrap().is_empty());

    *options.proxy.lock().unwrap() = proxy(good, "p@ss");
    let works = id(&app.open(open("http://site.test/", Some("agent-p"))).await.unwrap());
    assert_eq!(title(&app, &works, "via-proxy").await, "via-proxy");
    assert_eq!(app.proxy_failure(&proxy_id), None);
    assert_eq!(*options.changed.lock().unwrap(), 3);
    app.reload(&works).await.unwrap();
    assert_eq!(*options.changed.lock().unwrap(), 3);
    app.close(&refused).await.unwrap();

    app.shutdown().await;
    let _ = std::fs::remove_dir_all(&root);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_browser_switch_closes_the_tabs_but_not_a_private_sign_in() {
    if chrome().is_none() {
        eprintln!("SKIP: no Chrome install found");
        return;
    }
    let site = cookie_site().await;
    let root = temp_dir("app-close-all");
    let config = config(&root);
    let app = BrowserApp::start_with(config.clone(), Arc::new(Quiet), None).await;
    let page = format!("http://127.0.0.1:{site}/show");
    app.open(open(&page, None)).await.unwrap();
    app.open(open(&page, Some("agent-a"))).await.unwrap();
    std::fs::write(config.user_data.join("codebot-browser-switch-v1.json"), r#"{"version":1,"enabled":false}"#).unwrap();
    let private = id(&app.open_private(&page).await.unwrap());
    app.close_all().await.unwrap();
    let left: Vec<String> = app.private_tab_ids();
    assert_eq!(left, vec![private]);
    assert_eq!(app.list_tabs().as_array().unwrap().iter().filter(|tab| tab["ownerThreadId"] == "thread-1").count(), 0);
    let refused = app.open(open(&page, None)).await.unwrap_err();
    assert_eq!(refused.message, source_text("error.advanced.browserOff", &[]));

    app.shutdown().await;
    let _ = std::fs::remove_dir_all(&root);
}
