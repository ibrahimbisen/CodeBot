//! The bridge's liveness check: a page that is slow (a busy computer) keeps its connections; a page that says nothing
//! is stopped. The clock is paused: the waits take no real time, and each wait has a limit ([`within`]).
use std::time::Duration;

use codebot_team_webrtc::bridge::fake::{FakeHost, FakePage};
use codebot_team_webrtc::bridge::{Bridge, COMMAND_TIMEOUT, LIVENESS_INTERVAL};
use codebot_team_webrtc::messages::{BridgeEvent, IcePolicy, LinkPath};
use serde_json::{Value, json};

/// The result of `wait`, or a failure after 60 s of the paused clock (at once in real time).
async fn within<T>(what: &str, wait: impl Future<Output = T>) -> T {
    tokio::time::timeout(Duration::from_secs(60), wait).await.unwrap_or_else(|_| panic!("{what} did not come in 60 s"))
}

async fn open() -> (Bridge, FakePage) {
    let (host, mut pages) = FakeHost::new(true);
    let bridge = Bridge::new(host, IcePolicy::All);
    let starter = tokio::spawn({
        let bridge = bridge.clone();
        async move { bridge.start().await }
    });
    let page = within("the page", pages.recv()).await.unwrap();
    page.ready();
    within("the start", starter).await.unwrap().unwrap();
    (bridge, page)
}

/// 10 checks, each with its full wait for an answer.
fn ten_checks() -> Duration {
    (LIVENESS_INTERVAL + COMMAND_TIMEOUT) * 10
}

#[tokio::test(start_paused = true)]
async fn a_page_that_answers_late_keeps_its_connections() {
    let (bridge, mut page) = open().await;
    let poster = page.poster();
    tokio::spawn(async move {
        while let Some(command) = page.commands.recv().await {
            let id = command.fields.get("commandId").cloned().unwrap_or(Value::Null);
            // 5 s after the check stopped to wait.
            tokio::time::sleep(COMMAND_TIMEOUT + Duration::from_secs(5)).await;
            poster.post(json!({ "type": "command-complete", "commandId": id }), None);
        }
    });
    tokio::time::sleep(ten_checks()).await;
    assert!(bridge.is_open(), "a slow page was stopped, with every connection on it");
}

#[tokio::test(start_paused = true)]
async fn a_page_that_sends_data_but_answers_nothing_is_stopped_after_four_checks() {
    let (bridge, page) = open().await;
    let poster = page.poster();
    tokio::spawn(async move {
        loop {
            tokio::time::sleep(Duration::from_secs(20)).await;
            poster.post(json!({ "type": "data", "peerId": "peer-1", "channel": "events", "data": "{}" }), None);
        }
    });
    let check = LIVENESS_INTERVAL + COMMAND_TIMEOUT;
    tokio::time::sleep(check * 3 + Duration::from_secs(1)).await;
    assert!(bridge.is_open(), "a page that sends data was stopped too early");
    tokio::time::sleep(check).await;
    assert!(!bridge.is_open(), "no command gets to this page, so no connection works");
}

#[tokio::test(start_paused = true)]
async fn a_page_that_says_nothing_is_stopped_after_two_checks() {
    let (bridge, _page) = open().await;
    tokio::time::sleep(LIVENESS_INTERVAL + COMMAND_TIMEOUT + Duration::from_secs(1)).await;
    assert!(bridge.is_open(), "one miss does not stop the page");
    tokio::time::sleep(LIVENESS_INTERVAL + COMMAND_TIMEOUT).await;
    assert!(!bridge.is_open(), "a page that hangs must be stopped, so that the next connection starts it again");
}

#[tokio::test(start_paused = true)]
async fn a_page_that_says_nothing_after_a_sleep_is_stopped_soon() {
    let (bridge, _page) = open().await;
    assert!(within("the end of the wait", bridge.renew_signals()).await.is_err());
    tokio::time::sleep(Duration::from_secs(1)).await;
    assert!(!bridge.is_open(), "this computer stays offline for the others until the checks see the silent page");
}

#[tokio::test(start_paused = true)]
async fn the_old_messages_of_a_silent_page_do_not_keep_it_after_a_sleep() {
    let (bridge, page) = open().await;
    let poster = page.poster();
    tokio::spawn(async move {
        for _ in 0..5 {
            tokio::time::sleep(Duration::from_secs(1)).await;
            poster.post(json!({ "type": "data", "peerId": "peer-1", "channel": "events", "data": "{}" }), None);
        }
    });
    assert!(within("the end of the wait", bridge.renew_signals()).await.is_err());
    tokio::time::sleep(Duration::from_secs(1)).await;
    assert!(!bridge.is_open(), "the messages from before the sleep hide a silent page");
}

#[tokio::test(start_paused = true)]
async fn a_page_that_is_only_slow_after_a_sleep_stays() {
    let (bridge, mut page) = open().await;
    let poster = page.poster();
    tokio::spawn(async move {
        while let Some(command) = page.commands.recv().await {
            let id = command.fields.get("commandId").cloned().unwrap_or(Value::Null);
            tokio::time::sleep(Duration::from_secs(14)).await;
            poster.post(json!({ "type": "command-complete", "commandId": id }), None);
        }
    });
    assert!(within("the end of the wait", bridge.renew_signals()).await.is_err());
    tokio::time::sleep(Duration::from_secs(1)).await;
    assert!(bridge.is_open(), "a slow page was stopped, with every connection on it");
}

#[tokio::test(start_paused = true)]
async fn the_answer_of_the_host_is_an_event() {
    let (bridge, page) = open().await;
    let (sender, mut events) = tokio::sync::mpsc::unbounded_channel();
    bridge.on(std::sync::Arc::new(move |event| {
        let _ = sender.send(event.clone());
    }));
    page.post(json!({ "type": "peer-answered", "peerId": "peer-1" }), None);
    assert_eq!(within("the event of the answer", events.recv()).await, Some(BridgeEvent::Answered { peer_id: "peer-1".into() }));
}

#[tokio::test(start_paused = true)]
async fn a_part_of_a_large_answer_and_a_broken_path_are_events() {
    let (bridge, page) = open().await;
    let (sender, mut events) = tokio::sync::mpsc::unbounded_channel();
    bridge.on(std::sync::Arc::new(move |event| {
        let _ = sender.send(event.clone());
    }));
    let peer_id = || "peer-1".to_string();
    for (kind, expected) in [
        ("peer-heard", BridgeEvent::Heard { peer_id: peer_id() }),
        ("peer-path-lost", BridgeEvent::PathLost { peer_id: peer_id() }),
        ("peer-path-restored", BridgeEvent::PathRestored { peer_id: peer_id() }),
    ] {
        page.post(json!({ "type": kind, "peerId": "peer-1" }), None);
        assert_eq!(within("the event of the page", events.recv()).await, Some(expected));
    }
}

#[tokio::test(start_paused = true)]
async fn the_path_of_a_connection_follows_the_reports_of_the_page() {
    let (bridge, page) = open().await;
    let poster = page.poster();
    assert_eq!(bridge.link_path("peer-1"), None);
    for (path, tailscale, expected) in [
        ("p2p", json!(false), LinkPath::Direct),
        ("p2p", json!(true), LinkPath::Tailscale),
        ("relay", json!(true), LinkPath::Relay),
        ("p2p", Value::Null, LinkPath::Direct),
    ] {
        let mut report = json!({ "type": "ice-path", "peerId": "peer-1", "side": "client", "path": path });
        if !tailscale.is_null() {
            report["tailscale"] = tailscale;
        }
        poster.post(report, None);
        tokio::time::sleep(Duration::from_secs(1)).await;
        assert_eq!(bridge.link_path("peer-1"), Some(expected));
    }
}
