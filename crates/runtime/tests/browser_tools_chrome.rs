//! The `codebot_browser` router on a real Chrome page: the browser port of this test drives the Rust browser host
//! (`codebot-browser-host`, line JSON over stdio, as the TS bridge does) with the pinned Chrome for Testing, and the
//! router answers `screenshot` (with the file saved in the workspace), `snapshot` and `list_tabs` (with the person's
//! shared Chrome tabs) from it.
//!
//! Needs `CB_BROWSER_ROOT` (the folder with `chrome/`, as for the browser crate's tests) and `CB_BROWSER_HOST` (the
//! host binary, built by `cargo build -p codebot-browser --bin codebot-browser-host`); without them the test says SKIP.

use codebot_runtime::tools::ToolError;
use codebot_runtime::tools::net::browser::client::{
    ClientAgent, ClientBrowser, ClientBrowserFailed, ClientBrowserResult, SharedChrome,
};
use codebot_runtime::tools::net::browser::router::{
    BrowserAttention, BrowserHostPort, BrowserPrimer, BrowserRouter, BrowserToolsHost, CardVault,
    ChannelBrowser, DynamicToolHooks, KnownAgent, RequestedByPerson, TurnDelivery,
};
use codebot_runtime::tools::net::{BoxFuture, NetOutcome};
use serde_json::{Map, Value, json};
use std::io::{BufRead, BufReader, Write};
use std::path::PathBuf;
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::sync::{Arc, Mutex};
use tokio_util::sync::CancellationToken;

/// The line-JSON browser host.
struct Host {
    child: Mutex<Child>,
    io: Mutex<(ChildStdin, BufReader<ChildStdout>, u64)>,
}

impl Host {
    fn start(binary: &str) -> Host {
        let mut child = Command::new(binary)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .expect("browser host");
        let stdin = child.stdin.take().unwrap();
        let stdout = BufReader::new(child.stdout.take().unwrap());
        Host {
            child: Mutex::new(child),
            io: Mutex::new((stdin, stdout, 0)),
        }
    }

    /// One request; events (lines without our id) are skipped.
    fn call(&self, method: &str, params: Value) -> Result<Value, String> {
        let mut io = self.io.lock().unwrap();
        io.2 += 1;
        let id = io.2;
        let line = format!(
            "{}\n",
            json!({ "id": id, "method": method, "params": params })
        );
        io.0.write_all(line.as_bytes()).map_err(|e| e.to_string())?;
        io.0.flush().map_err(|e| e.to_string())?;
        loop {
            let mut reply = String::new();
            if io.1.read_line(&mut reply).map_err(|e| e.to_string())? == 0 {
                return Err("the browser host ended".into());
            }
            let Ok(reply) = serde_json::from_str::<Value>(&reply) else {
                continue;
            };
            if reply["id"] != json!(id) {
                continue;
            }
            return if reply["ok"] == json!(true) {
                Ok(reply["result"].clone())
            } else {
                Err(reply["error"]["message"]
                    .as_str()
                    .unwrap_or("failed")
                    .to_string())
            };
        }
    }
}

impl Drop for Host {
    fn drop(&mut self) {
        let _ = self.call("close", json!({}));
        let _ = self.child.lock().unwrap().kill();
    }
}

struct Ports {
    host: Host,
    workspace: PathBuf,
    shared_tab: Map<String, Value>,
}

fn failed(message: String) -> ToolError {
    ToolError::failed(message)
}

impl BrowserHostPort for Ports {
    fn user_control_tab_for(&self, _params: &Value) -> Option<String> {
        None
    }
    fn await_user_control_release<'a>(
        &'a self,
        _tab_id: &'a str,
    ) -> BoxFuture<'a, Result<(), ToolError>> {
        Box::pin(async { Ok(()) })
    }
    /// `BrowserHost.handleDynamicTool` for the tools of this test, on the Rust browser host.
    fn handle_dynamic_tool<'a>(
        &'a self,
        params: &'a Value,
        _hooks: DynamicToolHooks,
    ) -> BoxFuture<'a, Result<Value, ToolError>> {
        Box::pin(async move {
            let tab_id = params["arguments"]["tabId"].clone();
            let text = |text: String| json!({ "success": true, "contentItems": [{ "type": "inputText", "text": text }] });
            match params["tool"].as_str().unwrap_or_default() {
                "screenshot" => {
                    let shot = self
                        .host
                        .call("screenshot", json!({ "tabId": tab_id, "format": "png" }))
                        .map_err(failed)?;
                    let data = shot["data"].as_str().unwrap_or_default();
                    Ok(
                        json!({ "success": true, "contentItems": [{ "type": "inputImage", "imageUrl": format!("data:image/png;base64,{data}") }] }),
                    )
                }
                "snapshot" => {
                    let snapshot = self
                        .host
                        .call("snapshot", json!({ "tabId": tab_id }))
                        .map_err(failed)?;
                    Ok(text(snapshot.to_string()))
                }
                "list_tabs" => {
                    let tabs = self.host.call("tabs", json!({})).map_err(failed)?;
                    Ok(text(json!({ "tabs": tabs }).to_string()))
                }
                tool => Err(ToolError::failed(format!("not in this test: {tool}"))),
            }
        })
    }
    fn end_control(&self, _thread_id: &str, _turn_id: &str) {}
    fn upload_files<'a>(
        &'a self,
        _agent_id: &'a str,
        _params: &'a Value,
    ) -> BoxFuture<'a, Result<Value, ToolError>> {
        Box::pin(async { Err(ToolError::failed("not in this test")) })
    }
}

impl BrowserToolsHost for Ports {
    fn browser_allowed(&self) -> bool {
        true
    }
    fn agent_for_thread(&self, thread_id: &str) -> Option<String> {
        (thread_id == "thread-1").then(|| "agent-1".to_string())
    }
    fn public_thread_id(&self, _agent_id: &str, thread_id: &str) -> String {
        thread_id.to_string()
    }
    fn known_agent(&self, _agent_id: &str) -> Option<KnownAgent> {
        Some(KnownAgent {
            name: "Ada".into(),
            workspace_path: self.workspace.to_string_lossy().into_owned(),
        })
    }
    fn is_execution_thread(&self, _thread_id: &str) -> bool {
        false
    }
    fn is_person_thread(&self, _agent_id: &str, _thread_id: &str) -> bool {
        true
    }
    fn messaging_link_for_thread(&self, _thread_id: &str) -> bool {
        false
    }
    fn channel_for_thread(&self, _thread_id: &str) -> Option<String> {
        None
    }
    fn channel_browser(&self, _channel_id: &str) -> Option<ChannelBrowser> {
        None
    }
    fn channel_agent_name(&self, _agent_id: &str) -> Option<String> {
        None
    }
    fn remote_person(&self, _member_id: &str) -> bool {
        false
    }
    fn deliveries_by_turn(&self, _agent_id: &str, _turn_id: &str) -> Vec<TurnDelivery> {
        vec![TurnDelivery {
            id: "d1".into(),
            message_id: "m1".into(),
            from_user: true,
        }]
    }
    fn sender_member(&self, _message_id: &str) -> Option<String> {
        Some("member-1".into())
    }
    fn delivery_from_chrome(&self, _delivery_id: &str) -> bool {
        true
    }
    fn has_vault_items(&self) -> bool {
        false
    }
    fn reload_vault<'a>(&'a self) -> BoxFuture<'a, Result<(), ToolError>> {
        Box::pin(async { Ok(()) })
    }
}

impl BrowserAttention for Ports {
    fn browser_takeover_blocks(
        &self,
        _agent_id: &str,
        _thread_id: &str,
        _tab_id: Option<&str>,
    ) -> bool {
        false
    }
    fn surface_browser_takeover<'a>(
        &'a self,
        _client: &'a str,
        _request: &'a Value,
    ) -> BoxFuture<'a, Value> {
        unreachable!()
    }
    fn request_vault_item<'a>(
        &'a self,
        _c: &'a str,
        _r: &'a Value,
        _p: &'a Value,
    ) -> BoxFuture<'a, Result<Option<Value>, ToolError>> {
        unreachable!()
    }
    fn list_vault_logins<'a>(
        &'a self,
        _params: &'a Value,
    ) -> BoxFuture<'a, Result<Value, ToolError>> {
        unreachable!()
    }
    fn list_vault_items<'a>(
        &'a self,
        _params: &'a Value,
    ) -> BoxFuture<'a, Result<Value, ToolError>> {
        unreachable!()
    }
    fn save_vault_item<'a>(
        &'a self,
        _params: &'a Value,
        _r: RequestedByPerson<'a>,
    ) -> BoxFuture<'a, Result<Value, ToolError>> {
        unreachable!()
    }
    fn delete_vault_item<'a>(
        &'a self,
        _client: &'a str,
        _request: &'a Value,
        _cancel: &'a CancellationToken,
        _params: &'a Value,
    ) -> BoxFuture<'a, Result<Value, ToolError>> {
        unreachable!()
    }
    fn card_vault(
        &self,
        _c: &str,
        _r: &Value,
        _p: &Value,
        _cancel: &CancellationToken,
    ) -> Option<Arc<dyn CardVault>> {
        None
    }
}

impl ClientBrowser for Ports {
    fn tabs(&self, member_id: &str) -> Option<Vec<SharedChrome>> {
        (member_id == "member-1").then(|| {
            vec![SharedChrome {
                chrome: "c1".into(),
                tabs: vec![self.shared_tab.clone()],
            }]
        })
    }
    fn call<'a>(
        &'a self,
        _m: &'a str,
        _c: &'a str,
        _a: &'a ClientAgent,
        _command: &'a Value,
    ) -> BoxFuture<'a, Result<ClientBrowserResult, ClientBrowserFailed>> {
        unreachable!()
    }
}

fn answer(outcome: NetOutcome) -> Value {
    match outcome {
        NetOutcome::Answer(answer) => answer,
        other => panic!("no answer: {other:?}"),
    }
}

fn texts(answer: &Value) -> Vec<String> {
    answer["contentItems"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|i| i["text"].as_str().map(str::to_string))
        .collect()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn screenshot_snapshot_and_tabs_of_a_real_page() {
    let (Ok(root), Ok(binary)) = (
        std::env::var("CB_BROWSER_ROOT"),
        std::env::var("CB_BROWSER_HOST"),
    ) else {
        eprintln!(
            "SKIP: set CB_BROWSER_ROOT and CB_BROWSER_HOST to run the router on a real Chrome page"
        );
        return;
    };
    let dir = std::env::temp_dir().join(format!("cb-browser-tools-chrome-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("workspace")).unwrap();
    let page = dir.join("page.html");
    std::fs::write(
        &page,
        "<!doctype html><title>Router page</title><h1>Hello router</h1><button>Press me</button>",
    )
    .unwrap();
    let host = Host::start(&binary);
    let launched = host.call(
        "launch",
        json!({ "profile": dir.join("profile"), "chromeRoot": PathBuf::from(&root).join("chrome"), "downloadDir": dir.join("downloads") }),
    );
    launched.expect("launch Chrome");
    let opened = host
        .call(
            "openTab",
            json!({ "url": format!("file://{}", page.display()) }),
        )
        .expect("open the page");
    let tab_id = opened["tabId"].as_str().expect("tab id").to_string();
    let ports = Arc::new(Ports {
        host,
        workspace: dir.join("workspace"),
        shared_tab: json!({ "id": "t7", "url": "https://shared.example/", "title": "Shared", "active": true }).as_object().unwrap().clone(),
    });
    let router = BrowserRouter::new(
        ports.clone(),
        ports.clone(),
        ports.clone(),
        Some(ports.clone()),
        BrowserPrimer::default(),
    );
    let cancel = CancellationToken::new();
    let call = |tool: &str, arguments: Value| json!({ "id": 1, "method": "item/tool/call", "params": { "threadId": "thread-1", "turnId": "turn-1", "callId": "c", "namespace": "codebot_browser", "tool": tool, "arguments": arguments } });

    // The screenshot: saved as a PNG file of the workspace, with the note first and the primer last.
    let shot = answer(
        router
            .call(
                "client-1",
                &call("screenshot", json!({ "tabId": tab_id, "save": true })),
                &cancel,
            )
            .await,
    );
    let notes = texts(&shot);
    let note = &notes[0];
    let prefix = format!(
        "Saved as {}/browser-screenshots/screenshot-",
        dir.join("workspace").display()
    );
    assert!(
        note.starts_with(&prefix) && note.contains(".png. To show it to the user"),
        "{note}"
    );
    assert!(
        notes.last().unwrap().starts_with("{\"browserTools\":"),
        "the primer comes with the first answer"
    );
    let path = note
        .trim_start_matches("Saved as ")
        .split(". To show")
        .next()
        .unwrap();
    let saved = std::fs::read(path).expect("the screenshot file");
    assert_eq!(&saved[..8], b"\x89PNG\r\n\x1a\n");
    let image = shot["contentItems"][1]["imageUrl"].as_str().unwrap();
    assert_eq!(
        saved,
        codebot_runtime::tools::net::browser::screenshot::node_base64_decode(
            image.trim_start_matches("data:image/png;base64,")
        )
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            std::fs::metadata(path).unwrap().permissions().mode() & 0o777,
            0o600
        );
    }

    // The snapshot of the page, without a second primer.
    let snapshot = answer(
        router
            .call(
                "client-1",
                &call("snapshot", json!({ "tabId": tab_id })),
                &cancel,
            )
            .await,
    );
    let snapshot_texts = texts(&snapshot);
    assert_eq!(snapshot_texts.len(), 1);
    assert!(
        snapshot_texts[0].contains("Press me"),
        "{}",
        snapshot_texts[0]
    );

    // The tabs of the CodeBot browser, then the shared tab of the person's Chrome.
    let tabs = answer(
        router
            .call("client-1", &call("list_tabs", json!({})), &cancel)
            .await,
    );
    let tab_texts = texts(&tabs);
    assert!(tab_texts[0].contains("page.html"), "{}", tab_texts[0]);
    let shared: Value = serde_json::from_str(&tab_texts[1]).unwrap();
    let key = codebot_runtime::tools::net::browser::client::member_key("member-1");
    assert_eq!(
        shared["chromeTabs"][0]["id"],
        json!(format!("chrome:{key}:c1:t7"))
    );

    drop(router);
    drop(ports);
    let _ = std::fs::remove_dir_all(&dir);
}
