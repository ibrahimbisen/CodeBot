//! Idle sleep and freeze through the host in a real Chrome, with an injected clock (`nowMs`), plus the sweep timer on a
//! paused tokio clock. The held/in-use signal from the caller decides what may sleep.
mod common;
use codebot_browser::host::{Host, sweep_loop};
use base64::Engine;
use common::*;
use serde_json::{Value, json};
use std::{
    sync::{Arc, Mutex},
    time::Duration,
};

const MIN: u64 = 60_000;

async fn open(host: &Arc<Host>, url: &str, now: u64) -> String {
    host.handle("openTab", json!({"url": url, "ownerThreadId": "t1", "nowMs": now})).await.unwrap()["tabId"].as_str().unwrap().to_string()
}

async fn state(host: &Arc<Host>, tab: &str) -> Value {
    host.handle("tabSleepState", json!({"tabId": tab})).await.unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn idle_tabs_freeze_sleep_and_wake() {
    if chrome().is_none() {
        eprintln!("SKIP: no Chrome install found");
        return;
    }
    let (port, server) = serve().await;
    let (host, _root, mut rx) = host("sleep", json!({})).await;
    let page = |name: &str| format!("http://127.0.0.1:{port}/{name}.html");

    // Two minutes idle: frozen. Fifteen minutes idle: unloaded (about:blank) with a saved preview and title.
    let a = open(&host, &page("01-form"), 1_000).await;
    let r = host.handle("tabsSleepSweep", json!({"nowMs": 2 * MIN})).await.unwrap();
    assert_eq!((r["frozen"].clone(), r["slept"].clone()), (json!([]), json!([])), "not yet two minutes");
    let r = host.handle("tabsSleepSweep", json!({"nowMs": 2 * MIN + 1_000})).await.unwrap();
    assert_eq!(r["frozen"], json!([a.clone()]));
    assert_eq!(state(&host, &a).await["frozen"], true);
    let r = host.handle("tabsSleepSweep", json!({"nowMs": 15 * MIN + 1_000})).await.unwrap();
    assert_eq!(r["slept"], json!([a.clone()]));
    let s = state(&host, &a).await;
    assert_eq!((s["sleeping"].clone(), s["frozen"].clone()), (json!(true), json!(false)));
    assert!(s["title"].as_str().is_some());
    let preview = host.handle("tabPreview", json!({"tabId": a})).await.unwrap();
    assert_eq!(preview["format"], "jpeg");
    assert!(preview["data"].as_str().unwrap().starts_with("/9j/"));
    let mut got_event = false;
    while let Ok(ev) = rx.try_recv() {
        if ev["payload"]["kind"] == "tab.sleep" && ev["payload"]["sleeping"] == true && ev["payload"]["tabId"] == json!(a) {
            got_event = true;
        }
    }
    assert!(got_event, "tab.sleep event");
    // The tab shows as blank while it sleeps (memory is free), and a second sweep does nothing to it.
    assert_eq!(host.handle("tabsSleepSweep", json!({"nowMs": 16 * MIN})).await.unwrap()["slept"], json!([]));

    // Using the tab wakes it: the saved address loads again and the use is counted.
    let u = host.handle("url", json!({"tabId": a, "nowMs": 20 * MIN})).await.unwrap();
    assert_eq!(u["url"], json!(page("01-form")));
    assert_eq!(state(&host, &a).await["sleeping"], false);
    let r = host.handle("tabsSleepSweep", json!({"nowMs": 21 * MIN})).await.unwrap();
    assert_eq!((r["frozen"].clone(), r["slept"].clone()), (json!([]), json!([])), "touched at 20 minutes");

    // A frozen tab is thawed by the next use.
    host.handle("tabsSleepSweep", json!({"nowMs": 22 * MIN + 1_000})).await.unwrap();
    assert_eq!(state(&host, &a).await["frozen"], true);
    let t = host.handle("eval", json!({"tabId": a, "expression": "document.title", "nowMs": 23 * MIN})).await.unwrap();
    assert!(t["value"].is_string());
    assert_eq!(state(&host, &a).await["frozen"], false);

    // IN USE (held: shown to the user, busy, signing in, teach recording): never frozen, never slept, touched instead.
    let held = open(&host, &page("02-links"), 30 * MIN).await;
    host.handle("tabsHold", json!({"tabId": held, "held": true})).await.unwrap();
    let r = host.handle("tabsSleepSweep", json!({"nowMs": 90 * MIN})).await.unwrap();
    assert!(!r["slept"].as_array().unwrap().contains(&json!(held)) && !r["frozen"].as_array().unwrap().contains(&json!(held)), "{r}");
    // Released: the touch of that sweep (90 min) starts the idle time again.
    host.handle("tabsHold", json!({"tabId": held, "held": false})).await.unwrap();
    let r = host.handle("tabsSleepSweep", json!({"nowMs": 90 * MIN + 14 * MIN})).await.unwrap();
    assert!(!r["slept"].as_array().unwrap().contains(&json!(held)), "{r}");
    let r = host.handle("tabsSleepSweep", json!({"nowMs": 90 * MIN + 15 * MIN})).await.unwrap();
    assert!(r["slept"].as_array().unwrap().contains(&json!(held)), "{r}");

    // Never sleeps: a tab with a shared browsing context or uploads, a tab that opened another tab.
    let shared = open(&host, &page("02-links"), 200 * MIN).await;
    host.handle("tabsFlags", json!({"tabId": shared, "sharedContext": true})).await.unwrap();
    let uploads = open(&host, &page("02-links"), 200 * MIN).await;
    host.handle("tabsFlags", json!({"tabId": uploads, "uploads": true})).await.unwrap();
    let r = host.handle("tabsSleepSweep", json!({"nowMs": 400 * MIN})).await.unwrap();
    assert!(!r["slept"].as_array().unwrap().iter().any(|id| id == &json!(shared) || id == &json!(uploads)), "{r}");

    // Low memory: five minutes. Release: tabs of owners whose threads do not run.
    let low = open(&host, &page("02-links"), 500 * MIN).await;
    host.handle("tabsSleepSweep", json!({"nowMs": 500 * MIN + 6 * MIN})).await.unwrap();
    assert_eq!(state(&host, &low).await["sleeping"], false);
    host.handle("tabsMemory", json!({"low": true})).await.unwrap();
    host.handle("tabsSleepSweep", json!({"nowMs": 500 * MIN + 6 * MIN})).await.unwrap();
    assert_eq!(state(&host, &low).await["sleeping"], true);
    host.handle("tabsMemory", json!({"low": false})).await.unwrap();
    let rel = open(&host, &page("02-links"), 600 * MIN).await;
    let r = host.handle("tabsRelease", json!({"runningThreadIds": ["t1"]})).await.unwrap();
    assert!(!r["slept"].as_array().unwrap().contains(&json!(rel)), "the owner thread is running: {r}");
    let r = host.handle("tabsRelease", json!({"runningThreadIds": []})).await.unwrap();
    assert!(r["slept"].as_array().unwrap().contains(&json!(rel)), "{r}");

    // More than three awake tabs: the older ones sleep after two minutes without waiting for fifteen.
    let (host2, _r2, _rx2) = self::host("sleep2", json!({})).await;
    let mut ids = vec![];
    for i in 0..5u64 {
        ids.push(open(&host2, &page("02-links"), 10_000 + i * 1_000).await);
    }
    let r = host2.handle("tabsSleepSweep", json!({"nowMs": 10_000 + 2 * MIN + 1_500})).await.unwrap();
    assert_eq!(r["slept"], json!([ids[1].clone(), ids[0].clone()]), "{r}");
    host2.shutdown().await;
    host.shutdown().await;
    server.abort();
}

async fn picture_of(rx: &mut tokio::sync::mpsc::Receiver<Value>, tab: &str, ms: u64) -> Option<(u16, u16)> {
    let end = tokio::time::Instant::now() + Duration::from_millis(ms);
    while let Ok(Some(ev)) = tokio::time::timeout_at(end, rx.recv()).await {
        let frame = &ev["payload"];
        if frame["kind"] == "screencast.frame" && frame["tabId"] == tab {
            let bytes = base64::engine::general_purpose::STANDARD.decode(frame["data"].as_str().unwrap()).unwrap();
            return jpeg_size(&bytes);
        }
    }
    None
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn each_tab_in_use_is_visible_and_sends_new_pictures() {
    if chrome().is_none() {
        eprintln!("SKIP: no Chrome install found");
        return;
    }
    let (port, server) = serve().await;
    let (host, _root, mut rx) = host("rest", json!({"sweepMs": 3_600_000})).await;
    let mut ids = vec![];
    for _ in 0..3 {
        ids.push(open(&host, &format!("http://127.0.0.1:{port}/02-links.html"), 1_000).await);
    }
    let run = |id: String, expression: &'static str, now: u64| {
        let host = host.clone();
        async move { host.handle("eval", json!({"tabId": id, "expression": expression, "nowMs": now})).await.unwrap()["value"].clone() }
    };
    for id in &ids {
        assert_eq!(run(id.clone(), "document.visibilityState", 1_000).await, "visible");
    }
    let middle = ids[1].clone();
    host.handle("viewport", json!({"tabId": middle, "width": 900, "height": 500, "nowMs": 1_000})).await.unwrap();
    host.handle("screencastStart", json!({"tabId": middle, "maxWidth": 900, "maxHeight": 500, "nowMs": 1_000})).await.unwrap();
    while picture_of(&mut rx, &middle, 700).await.is_some() {}
    run(middle.clone(), "document.body.style.background = 'red'", 1_000).await;
    assert_eq!(picture_of(&mut rx, &middle, 5_000).await, Some((900, 500)), "a change of the page is a new picture");

    assert_eq!(host.rest_idle_tabs(MIN).await, Vec::<String>::new(), "all tabs were used less than a minute ago");
    assert_eq!(host.rest_idle_tabs(MIN + 1_000).await, vec![ids[0].clone(), ids[2].clone()], "a tab with a live view does not rest");
    assert_eq!(run(ids[2].clone(), "document.visibilityState", 2 * MIN).await, "visible", "a use ends the rest");
    assert_eq!(host.rest_idle_tabs(2 * MIN).await, Vec::<String>::new());
    host.handle("screencastStop", json!({"tabId": middle, "nowMs": 1_000})).await.unwrap();
    assert_eq!(host.rest_idle_tabs(2 * MIN).await, vec![middle]);
    host.shutdown().await;
    server.abort();
}

#[tokio::test(start_paused = true)]
async fn sweep_loop_runs_on_the_tokio_clock() {
    let seen: Arc<Mutex<Vec<u64>>> = Arc::default();
    let s2 = seen.clone();
    let h = tokio::spawn(sweep_loop(Duration::from_secs(60), 1_000_000, move |now| {
        let s = s2.clone();
        async move {
            s.lock().unwrap().push(now);
            s.lock().unwrap().len() < 3
        }
    }));
    tokio::task::yield_now().await; // the loop task starts and reads its start time
    tokio::time::advance(Duration::from_secs(59)).await;
    tokio::task::yield_now().await;
    assert!(seen.lock().unwrap().is_empty(), "first tick after a full interval");
    tokio::time::advance(Duration::from_secs(2)).await;
    tokio::task::yield_now().await;
    let first = seen.lock().unwrap().clone();
    assert!(first.len() == 1 && (1_060_000..=1_061_000).contains(&first[0]), "{first:?}");
    tokio::time::advance(Duration::from_secs(120)).await;
    h.await.unwrap();
    let all = seen.lock().unwrap().clone();
    assert_eq!(all.len(), 3);
    assert!(all.windows(2).all(|w| w[1] - w[0] >= 59_000), "ticks are about 60 s apart on the paused clock: {all:?}");
}
