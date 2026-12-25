//! Replays `tests/fixtures/env-proxy.json` (recorded by `tools/record-env-proxy.ts` from Node 24's own `fetch`): with
//! the same proxy variables, the Rust fetch (`codebot_mcp::fetch::with_env`) must send each request the same way:
//! straight to the target, or through the proxy. Both servers are local (127.0.0.1). The one known difference: undici
//! asks the proxy for a tunnel (`CONNECT host:port`) also for an `http:` address, where reqwest sends `GET <absolute
//! url>` to the proxy; the replay counts both as "through the proxy to host:port".
//! Run: `$OBC/tools/heavy.sh cargo test -p codebot-mcp --test env_proxy_replay`.

use codebot_mcp::fetch::{FetchRequest, with_env};
use serde_json::Value;
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

/// A local server that answers every request with `body` (or refuses a tunnel) and notes each request line.
async fn serve(body: &'static str, seen: Arc<Mutex<Vec<String>>>) -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let port = listener.local_addr().expect("address").port();
    tokio::spawn(async move {
        loop {
            let Ok((mut socket, _)) = listener.accept().await else { return };
            let seen = Arc::clone(&seen);
            tokio::spawn(async move {
                let mut head = Vec::new();
                let mut byte = [0u8; 1];
                while !head.ends_with(b"\r\n\r\n") {
                    match socket.read(&mut byte).await {
                        // A TLS hello (or other bytes that are not HTTP): the connection is dropped, as Node's
                        // server closes it after its parse error.
                        Ok(1) if head.is_empty() && !byte[0].is_ascii_alphabetic() => return,
                        Ok(1) => head.push(byte[0]),
                        _ => return,
                    }
                }
                let line = String::from_utf8_lossy(&head).lines().next().unwrap_or_default().to_owned();
                seen.lock().unwrap().push(line.clone());
                let answer = if line.starts_with("CONNECT ") {
                    "HTTP/1.1 403 Forbidden\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_owned()
                } else {
                    format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len())
                };
                let _ = socket.write_all(answer.as_bytes()).await;
                let _ = socket.shutdown().await;
            });
        }
    });
    port
}

/// The way a request went, in the fixture's words; an absolute-form request to the proxy is written as its tunnel.
fn outcome(proxy_lines: &[String], body: Result<String, String>) -> String {
    if let Some(line) = proxy_lines.first() {
        let target = line.split(' ').nth(1).unwrap_or_default();
        if line.starts_with("CONNECT ") {
            return format!("proxy CONNECT {target}");
        }
        let url = url::Url::parse(target).expect("absolute-form request");
        let port = url.port_or_known_default().unwrap_or(0);
        return format!("proxy CONNECT {}:{port}", url.host_str().unwrap_or_default());
    }
    match body {
        Ok(body) if body == "direct" => "direct".to_owned(),
        Ok(body) => format!("unexpected body {body}"),
        Err(error) => format!("failed: {error}"),
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_proxy_choice_matches_node() {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/env-proxy.json");
    let fixture: Value = serde_json::from_str(&std::fs::read_to_string(path).expect("fixture")).expect("json");
    let proxy_seen = Arc::new(Mutex::new(Vec::new()));
    let target = serve("direct", Arc::new(Mutex::new(Vec::new()))).await;
    let proxy = serve("proxied", Arc::clone(&proxy_seen)).await;
    let place = |text: &str| text.replace("TARGET", &target.to_string()).replace("PROXY", &proxy.to_string());
    let unplace = |text: &str| text.replace(&target.to_string(), "TARGET").replace(&proxy.to_string(), "PROXY");
    let mut failures = Vec::new();
    let cases = fixture["cases"].as_array().expect("cases");
    for case in cases {
        if cfg!(windows) && case["name"] == "http default port skipped" {
            continue;
        }
        let env: HashMap<String, String> = case["env"]
            .as_object()
            .expect("env")
            .iter()
            .map(|(key, value)| (key.clone(), place(value.as_str().unwrap_or_default())))
            .collect();
        let fetch = with_env(|name| env.get(name).cloned());
        proxy_seen.lock().unwrap().clear();
        let url = place(case["url"].as_str().expect("url"));
        let body = match fetch.fetch(FetchRequest::get(&url)).await {
            Ok(mut response) => response.text().await.map_err(|failure| failure.message),
            Err(failure) => Err(failure.message),
        };
        let lines = proxy_seen.lock().unwrap().clone();
        let got = unplace(&outcome(&lines, body));
        let want = case["outcome"].as_str().unwrap_or_default();
        if got != want {
            failures.push(format!("{}: want {want:?}, got {got:?}", case["name"]));
        }
    }
    assert!(failures.is_empty(), "{} of {} cases differ:\n{}", failures.len(), cases.len(), failures.join("\n"));
}
