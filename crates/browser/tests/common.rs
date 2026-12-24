//! Shared helpers for browser tests: find Chrome, tiny static HTTP server, launch.
#![allow(dead_code)]
use codebot_browser::{
    download,
    launch::LaunchOpts,
    tab::{Browser, BrowserOpts, DialogPolicy},
};
use std::{
    path::PathBuf,
    sync::atomic::{AtomicU32, Ordering},
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
    task::JoinHandle,
};

pub fn chrome_root() -> PathBuf {
    // `CB_BROWSER_ROOT`, else `~/Developer/browser-test-root` (a pinned Chrome for Testing for the tests, never the
    // person's own browser or profile).
    let base: PathBuf = std::env::var_os("CB_BROWSER_ROOT").map(PathBuf::from).unwrap_or_else(|| {
        let home = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE")).unwrap_or_default();
        PathBuf::from(home).join("Developer").join("browser-test-root")
    });
    base.join("chrome")
}

pub fn chrome() -> Option<PathBuf> {
    download::find_chrome(&chrome_root())
}

pub fn fixtures() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("fixtures")
}

pub fn file_url(name: &str) -> String {
    format!("file://{}/{name}.html", fixtures().display())
}

/// Serves the fixtures folder on 127.0.0.1. The task ends when the handle is aborted.
pub async fn serve() -> (u16, JoinHandle<()>) {
    let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = l.local_addr().unwrap().port();
    let h = tokio::spawn(async move {
        loop {
            let Ok((mut s, _)) = l.accept().await else {
                break;
            };
            tokio::spawn(async move {
                let mut buf = vec![0u8; 4096];
                let n = s.read(&mut buf).await.unwrap_or(0);
                let req = String::from_utf8_lossy(&buf[..n]).to_string();
                let path = req
                    .split_whitespace()
                    .nth(1)
                    .unwrap_or("/")
                    .split(['?', '#'])
                    .next()
                    .unwrap_or("/")
                    .trim_start_matches('/')
                    .to_string();
                let file = fixtures().join(if path.contains("..") {
                    "none".into()
                } else {
                    path
                });
                let (status, body) = match tokio::fs::read(&file).await {
                    Ok(b) => ("200 OK", b),
                    Err(_) => ("404 Not Found", b"not found".to_vec()),
                };
                let head = format!(
                    "HTTP/1.1 {status}\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                let _ = s.write_all(head.as_bytes()).await;
                let _ = s.write_all(&body).await;
            });
        }
    });
    (port, h)
}

static N: AtomicU32 = AtomicU32::new(0);

pub fn temp_dir(tag: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!(
        "cb-browser-test-{}-{}-{tag}",
        std::process::id(),
        N.fetch_add(1, Ordering::Relaxed)
    ));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

pub async fn launch(tag: &str, policy: DialogPolicy) -> (Browser, PathBuf) {
    launch_with(tag, policy, LaunchOpts::default()).await
}

/// `launch` with a DevTools port on top of the pipe, for the developer tools that connect a second client
/// (`examples/golden*.rs`, `Browser::cdp_ws_url`).
pub async fn launch_with_port(tag: &str, policy: DialogPolicy) -> (Browser, PathBuf) {
    launch_with(tag, policy, LaunchOpts { debug_port: true, ..LaunchOpts::default() }).await
}

pub async fn launch_with(tag: &str, policy: DialogPolicy, launch: LaunchOpts) -> (Browser, PathBuf) {
    let root = temp_dir(tag);
    let b = Browser::launch(BrowserOpts {
        exe: chrome().unwrap(),
        profile: root.join("profile"),
        launch,
        download_dir: Some(root.join("dl")),
        dialog_policy: policy,
        proxy_sign_in: None,
    })
    .await
    .unwrap();
    (b, root)
}

/// A SOCKS5 server that wants user/password `u`/`p` and connects to the asked address.
pub async fn socks_server(user: &'static str, pass: &'static str) -> u16 {
    let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = l.local_addr().unwrap().port();
    tokio::spawn(async move {
        loop {
            let Ok((mut s, _)) = l.accept().await else {
                break;
            };
            tokio::spawn(async move {
                let mut b = [0u8; 3];
                s.read_exact(&mut b).await.unwrap();
                s.write_all(&[5, 2]).await.unwrap();
                let mut h = [0u8; 2];
                s.read_exact(&mut h).await.unwrap();
                let mut u = vec![0u8; h[1] as usize];
                s.read_exact(&mut u).await.unwrap();
                let mut pl = [0u8; 1];
                s.read_exact(&mut pl).await.unwrap();
                let mut p = vec![0u8; pl[0] as usize];
                s.read_exact(&mut p).await.unwrap();
                if u != user.as_bytes() || p != pass.as_bytes() {
                    s.write_all(&[1, 1]).await.unwrap();
                    return;
                }
                s.write_all(&[1, 0]).await.unwrap();
                let mut r = [0u8; 4];
                s.read_exact(&mut r).await.unwrap();
                let host = match r[3] {
                    1 => {
                        let mut a = [0u8; 4];
                        s.read_exact(&mut a).await.unwrap();
                        std::net::Ipv4Addr::from(a).to_string()
                    }
                    3 => {
                        let mut n = [0u8; 1];
                        s.read_exact(&mut n).await.unwrap();
                        let mut d = vec![0u8; n[0] as usize];
                        s.read_exact(&mut d).await.unwrap();
                        String::from_utf8(d).unwrap()
                    }
                    _ => return,
                };
                let mut pt = [0u8; 2];
                s.read_exact(&mut pt).await.unwrap();
                let Ok(mut up) = TcpStream::connect((host.as_str(), u16::from_be_bytes(pt))).await
                else {
                    s.write_all(&[5, 4, 0, 1, 0, 0, 0, 0, 0, 0]).await.unwrap();
                    return;
                };
                s.write_all(&[5, 0, 0, 1, 127, 0, 0, 1, 0, 0])
                    .await
                    .unwrap();
                let _ = tokio::io::copy_bidirectional(&mut s, &mut up).await;
            });
        }
    });
    port
}

/// Target: echoes the first request head it gets back as the body of a 200 reply, or echoes bytes in a tunnel.
pub async fn target_server() -> u16 {
    let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = l.local_addr().unwrap().port();
    tokio::spawn(async move {
        loop {
            let Ok((mut s, _)) = l.accept().await else {
                break;
            };
            tokio::spawn(async move {
                let mut buf = vec![0u8; 4096];
                let n = s.read(&mut buf).await.unwrap_or(0);
                let got = String::from_utf8_lossy(&buf[..n]).to_string();
                if got.starts_with("GET ") {
                    let body = got.lines().next().unwrap_or("").to_string();
                    let _ = s.write_all(format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).as_bytes()).await;
                } else {
                    let _ = s.write_all(&buf[..n]).await;
                }
            });
        }
    });
    port
}

/// A host in this process with a quiet event sink; the profile and downloads live in a temp folder.
pub async fn host(tag: &str, extra: serde_json::Value) -> (std::sync::Arc<codebot_browser::host::Host>, PathBuf, tokio::sync::mpsc::Receiver<serde_json::Value>) {
    let root = temp_dir(tag);
    let (tx, rx) = tokio::sync::mpsc::channel(512);
    let host = codebot_browser::host::Host::new(tx);
    let mut p = serde_json::json!({"profile": root.join("profile"), "chromeRoot": chrome_root(), "downloadDir": root.join("dl")});
    for (k, v) in extra.as_object().cloned().unwrap_or_default() {
        p[k] = v;
    }
    host.handle("launch", p).await.unwrap();
    (host, root, rx)
}

/// Poll `expression` in the tab until it is `true` (or the time is up).
pub async fn wait_true(host: &std::sync::Arc<codebot_browser::host::Host>, tab: &str, expression: &str, ms: u64) -> bool {
    let end = std::time::Instant::now() + std::time::Duration::from_millis(ms);
    loop {
        let v = host.handle("eval", serde_json::json!({"tabId": tab, "expression": expression})).await;
        if matches!(&v, Ok(v) if v["value"] == serde_json::json!(true)) {
            return true;
        }
        if std::time::Instant::now() > end {
            return false;
        }
        tokio::time::sleep(std::time::Duration::from_millis(40)).await;
    }
}

pub fn jpeg_size(bytes: &[u8]) -> Option<(u16, u16)> {
    let mut at = 2;
    while at + 9 < bytes.len() {
        if bytes[at] != 0xff {
            return None;
        }
        let marker = bytes[at + 1];
        let length = u16::from_be_bytes([bytes[at + 2], bytes[at + 3]]) as usize;
        if (0xc0..=0xc3).contains(&marker) {
            let height = u16::from_be_bytes([bytes[at + 5], bytes[at + 6]]);
            let width = u16::from_be_bytes([bytes[at + 7], bytes[at + 8]]);
            return Some((width, height));
        }
        at += 2 + length;
    }
    None
}
