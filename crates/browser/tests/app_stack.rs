//! The app's browser calls fit in a small tokio worker stack in a debug build. QA-E2E `tauri-port-4`: the debug Tauri
//! shell overflowed a `tokio-rt-worker` stack (2 MiB) at `browser:open` of a local page. Each call runs in its own task
//! on a runtime whose workers have `STACK` bytes (`APP_STACK_KB` overrides it, to measure).
mod common;
use codebot_browser::app::inputs::{self, ViewTarget};
use codebot_browser::app::{AppConfig, AppShell, BoxFuture, BrowserApp, FilePick, WindowMetrics};
use codebot_browser::screencast::Frame;
use common::*;
use serde_json::{Value, json};
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

/// A quarter of tokio's default worker stack: the browser's share of the shell's 2 MiB stays small.
const STACK: usize = 512 * 1024;

struct Quiet;

impl AppShell for Quiet {
    fn display_state(&self, _: Value) {}
    fn live_view(&self, _: &str, _: Value) {}
    fn live_frame(&self, _: &str, _: &str, _: u64, _: Arc<Frame>) {}
    fn pick_files(&self, _: &str, _: FilePick) -> BoxFuture<Option<Vec<String>>> {
        Box::pin(async { None })
    }
    fn ask_browser_download(&self) -> BoxFuture<bool> {
        Box::pin(async { false })
    }
    fn view_window(&self, _: ViewTarget) -> Option<WindowMetrics> {
        Some(WindowMetrics { zoom: 1.0, scale: 1.0 })
    }
    fn redact(&self, text: &str) -> String {
        text.to_string()
    }
    fn log(&self, what: &str, error: &str) {
        eprintln!("app log: {what}: {error}");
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

#[test]
fn browser_calls_fit_a_small_worker_stack() {
    if chrome().is_none() {
        eprintln!("SKIP: no Chrome install found");
        return;
    }
    let stack = std::env::var("APP_STACK_KB").ok().and_then(|kb| kb.parse::<usize>().ok()).map_or(STACK, |kb| kb * 1024);
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .thread_stack_size(stack)
        .enable_all()
        .build()
        .unwrap();
    // `block_on` polls on the test thread; every call below is a task on a small-stack worker, as in the shell.
    runtime.block_on(async {
        let (port, _server) = serve().await;
        let root = temp_dir("app-stack");
        let app = tokio::spawn(BrowserApp::start(config(&root), Arc::new(Quiet))).await.unwrap();
        let call = |input: Value| {
            let app = app.clone();
            tokio::spawn(async move { app.open(inputs::parse_open(&input).unwrap()).await })
        };
        let page = format!("http://127.0.0.1:{port}/01-form.html");
        let tab = call(json!({"url": page, "focus": false})).await.unwrap().unwrap();
        assert_eq!(tab["title"], "01-form");
        let id = tab["id"].as_str().unwrap().to_string();
        let second = call(json!({"url": format!("http://127.0.0.1:{port}/02-links.html")})).await.unwrap().unwrap();
        let (a, b) = (app.clone(), id.clone());
        tokio::spawn(async move { a.navigate(inputs::parse_navigate(&json!({"tabId": b, "url": format!("http://127.0.0.1:{port}/12-actions.html")})).unwrap()).await })
            .await
            .unwrap()
            .unwrap();
        let (a, b) = (app.clone(), id.clone());
        let preview = tokio::spawn(async move { a.capture_preview(&b).await }).await.unwrap().unwrap();
        assert!(preview.is_object(), "{preview}");
        for tab in [id, second["id"].as_str().unwrap().to_string()] {
            let a = app.clone();
            tokio::spawn(async move { a.close(&tab).await }).await.unwrap().unwrap();
        }
        let a = app.clone();
        tokio::time::timeout(Duration::from_secs(10), tokio::spawn(async move { a.shutdown().await })).await.unwrap().unwrap();
    });
}
