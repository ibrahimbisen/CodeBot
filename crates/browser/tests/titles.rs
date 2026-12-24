//! The title of a tab reaches the app: Chrome sends `Target.targetInfoChanged` for navigations only (its title then is
//! the address, `127.0.0.1:<port>/page.html`) and no event for a title. The host reads the title when the page has
//! loaded, and an observer in an isolated world of the tab's top frame reports every later `document.title`; each change
//! is a `tab.updated`. Nothing runs while nothing changes: an idle browser with open tabs sends no CDP command for 60 s.
//! Regression test for the e2e `browser` check (a hosted tab kept the address as its title). Uses the pinned test
//! Chrome only.
mod common;
use codebot_browser::host::Host;
use common::*;
use serde_json::{Value, json};
use std::time::Duration;
use tokio::sync::mpsc::Receiver;

/// The first `tab.updated` of `tab` whose title is `title`, within `ms`.
async fn title_event(rx: &mut Receiver<Value>, tab: &Value, title: &str, ms: u64) -> Option<Value> {
    let end = tokio::time::Instant::now() + Duration::from_millis(ms);
    loop {
        match tokio::time::timeout_at(end, rx.recv()).await {
            Ok(Some(v)) if v["payload"]["kind"] == "tab.updated" && v["payload"]["tabId"] == *tab && v["payload"]["title"] == title => {
                return Some(v["payload"].clone());
            }
            Ok(Some(_)) => {}
            _ => return None,
        }
    }
}

async fn listed_title(host: &std::sync::Arc<Host>, tab: &Value) -> String {
    let tabs = host.handle("tabs", json!({})).await.unwrap();
    tabs.as_array().unwrap().iter().find(|t| t["tabId"] == *tab).map(|t| t["title"].as_str().unwrap_or("").to_string()).unwrap_or_default()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_page_title_reaches_the_app_after_load_and_when_the_page_changes_it() {
    if chrome().is_none() {
        eprintln!("SKIP: no Chrome install found");
        return;
    }
    let (port, _server) = serve().await;
    let root = temp_dir("titles");
    let (tx, mut rx) = tokio::sync::mpsc::channel(512);
    let host = Host::new(tx);
    host.handle("launch", json!({"profile": root.join("profile"), "chromeRoot": chrome_root(), "downloadDir": root.join("dl"), "lazy": true}))
        .await
        .unwrap();
    // As the app opens a hosted tab: a blank tab first, then the page.
    let tab = host.handle("openTab", json!({"url": "about:blank"})).await.unwrap()["tabId"].clone();
    let url = format!("http://127.0.0.1:{port}/01-form.html");
    host.handle("navigate", json!({"tabId": tab, "url": url, "waitUntil": "load"})).await.unwrap();
    // Load: read at once.
    let loaded = title_event(&mut rx, &tab, "01-form", 1_500).await.expect("tab.updated with the page title after the load");
    assert_eq!(loaded["url"], url.as_str());
    assert_eq!(listed_title(&host, &tab).await, "01-form");

    // A title the page's script sets later (no navigation): reported by the observer at once.
    host.handle("eval", json!({"tabId": tab, "expression": "document.title = 'Set by the page'"})).await.unwrap();
    assert!(title_event(&mut rx, &tab, "Set by the page", 1_000).await.is_some(), "tab.updated after document.title changed");
    assert_eq!(listed_title(&host, &tab).await, "Set by the page");
    // Through the `<title>` element too, and back to empty (Chrome then shows the address).
    host.handle("eval", json!({"tabId": tab, "expression": "document.querySelector('title').textContent = 'Element text'"})).await.unwrap();
    assert!(title_event(&mut rx, &tab, "Element text", 1_000).await.is_some(), "tab.updated after the title element changed");
    host.handle("eval", json!({"tabId": tab, "expression": "document.title = ''"})).await.unwrap();
    let blank = title_event(&mut rx, &tab, url.trim_start_matches("http://"), 1_500).await;
    assert!(blank.is_some(), "an empty title shows the address, as Chrome shows it");
    // The page cannot see the observer or call it.
    let seen = host
        .handle("eval", json!({"tabId": tab, "expression": "typeof globalThis.codebotTitleChanged + ',' + typeof globalThis.__codebotTitleWatch"}))
        .await
        .unwrap();
    assert_eq!(seen["value"], "undefined,undefined", "{seen}");

    // The next page of the same tab.
    host.handle("navigate", json!({"tabId": tab, "url": format!("http://127.0.0.1:{port}/02-links.html"), "waitUntil": "load"}))
        .await
        .unwrap();
    assert!(title_event(&mut rx, &tab, "02-links", 1_500).await.is_some(), "tab.updated with the next page's title");

    // Nothing more while nothing changes (the reads report changes only).
    let quiet = tokio::time::timeout(Duration::from_millis(4_500), async {
        loop {
            match rx.recv().await {
                Some(v) if v["payload"]["kind"] == "tab.updated" => return v,
                Some(_) => {}
                None => std::future::pending::<()>().await,
            }
        }
    })
    .await;
    assert!(quiet.is_err(), "no tab.updated without a change: {quiet:?}");
    host.handle("close", json!({})).await.unwrap();
    let _ = std::fs::remove_dir_all(root);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_title_arrives_while_another_tab_changes_its_title_all_the_time() {
    if chrome().is_none() {
        eprintln!("SKIP: no Chrome install found");
        return;
    }
    let (port, _server) = serve().await;
    let root = temp_dir("titles-busy");
    let (tx, mut rx) = tokio::sync::mpsc::channel(65_536);
    let host = Host::new(tx);
    host.handle("launch", json!({"profile": root.join("profile"), "chromeRoot": chrome_root(), "downloadDir": root.join("dl"), "lazy": true}))
        .await
        .unwrap();
    let busy = host.handle("openTab", json!({"url": "about:blank"})).await.unwrap()["tabId"].clone();
    host.handle("navigate", json!({"tabId": busy, "url": format!("http://127.0.0.1:{port}/02-links.html"), "waitUntil": "load"})).await.unwrap();
    let tab = host.handle("openTab", json!({"url": "about:blank"})).await.unwrap()["tabId"].clone();
    let url = format!("http://127.0.0.1:{port}/01-form.html");
    host.handle("navigate", json!({"tabId": tab, "url": url, "waitUntil": "load"})).await.unwrap();
    let run = "(() => {
      const turn = new MessageChannel();
      let [count, last] = [0, 0];
      turn.port1.onmessage = () => {
        const now = performance.now();
        if (now - last > 0.4) { last = now; document.title = `busy ${++count}`; }
        turn.port2.postMessage(0);
      };
      turn.port2.postMessage(0);
    })()";
    host.handle("eval", json!({"tabId": busy, "expression": run})).await.unwrap();
    for round in 0..20 {
        host.handle("eval", json!({"tabId": tab, "expression": format!("document.title = 'round {round}'")})).await.unwrap();
        assert!(title_event(&mut rx, &tab, &format!("round {round}"), 1_500).await.is_some(), "round {round}");
        host.handle("eval", json!({"tabId": tab, "expression": "document.title = ''"})).await.unwrap();
        let blank = title_event(&mut rx, &tab, url.trim_start_matches("http://"), 1_500).await;
        assert!(blank.is_some(), "round {round}: an empty title shows the address");
    }
    host.handle("close", json!({})).await.unwrap();
    let _ = std::fs::remove_dir_all(root);
}

/// With tabs open and nothing happening, the host sends the browser nothing (no polling): the CDP command count stays
/// the same for 60 s, and no tab event comes. Launched as the app launches it (lazy, site sign-in on).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_idle_browser_with_open_tabs_costs_no_cdp_call() {
    if chrome().is_none() {
        eprintln!("SKIP: no Chrome install found");
        return;
    }
    let (port, _server) = serve().await;
    let root = temp_dir("titles-idle");
    let (tx, mut rx) = tokio::sync::mpsc::channel(512);
    let host = Host::new(tx);
    host.handle(
        "launch",
        json!({"profile": root.join("profile"), "chromeRoot": chrome_root(), "downloadDir": root.join("dl"), "lazy": true, "siteSignIn": true}),
    )
    .await
    .unwrap();
    for page in ["01-form.html", "02-links.html", "12-actions.html"] {
        let tab = host.handle("openTab", json!({"url": "about:blank"})).await.unwrap()["tabId"].clone();
        host.handle("navigate", json!({"tabId": tab, "url": format!("http://127.0.0.1:{port}/{page}"), "waitUntil": "load"}))
            .await
            .unwrap();
    }
    // Let the loads finish their reads.
    tokio::time::sleep(Duration::from_secs(3)).await;
    while rx.try_recv().is_ok() {}
    let cdp = host.browser().await.unwrap().cdp().clone();
    let before = cdp.calls();
    assert!(before > 0, "the counter counts the commands of the launch and the loads");
    tokio::time::sleep(Duration::from_secs(60)).await;
    assert_eq!(cdp.calls(), before, "CDP commands were sent while nothing happened");
    let mut events = vec![];
    while let Ok(v) = rx.try_recv() {
        events.push(v["payload"]["kind"].clone());
    }
    assert!(events.is_empty(), "events while idle: {events:?}");
    assert!(host.handle("tabs", json!({})).await.unwrap().as_array().map(Vec::len).unwrap_or(0) >= 3);
    host.handle("close", json!({})).await.unwrap();
    let _ = std::fs::remove_dir_all(root);
}
