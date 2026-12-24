//! The page that the app lends to a server on this computer: the bridge of the server process works over the loopback
//! connection as with a page of its own.
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use codebot_team_webrtc::bridge::Bridge;
use codebot_team_webrtc::bridge::fake::{FakeHost, FakePage};
use codebot_team_webrtc::messages::{Channel, IcePolicy};
use codebot_team_webrtc::page::{PageHost, Payload};
use codebot_team_webrtc::relay::{PageRelay, RelayAddress, RelayPageHost, renew_lent_signals};
use serde_json::json;
use tokio::sync::mpsc::UnboundedReceiver;

async fn within<T>(what: &str, wait: impl Future<Output = T>) -> T {
    tokio::time::timeout(Duration::from_secs(10), wait).await.unwrap_or_else(|_| panic!("{what} did not come"))
}

async fn until(what: &str, done: impl Fn() -> bool) {
    within(what, async {
        while !done() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await;
}

struct App {
    relay: PageRelay,
    pages: UnboundedReceiver<FakePage>,
}

async fn app() -> App {
    let (host, pages) = FakeHost::new(true);
    let relay = PageRelay::listen(Arc::new(move || Arc::clone(&host) as Arc<dyn PageHost>)).await.unwrap();
    App { relay, pages }
}

fn server(address: Option<RelayAddress>) -> (Bridge, RelayPageHost) {
    let pages = RelayPageHost::default();
    pages.set_address(address);
    (Bridge::new(Arc::new(pages.clone()), IcePolicy::All), pages)
}

async fn open(app: &mut App, bridge: &Bridge) -> FakePage {
    let starting = bridge.clone();
    let start = tokio::spawn(async move { starting.start().await });
    let page = within("the page", app.pages.recv()).await.unwrap();
    page.ready();
    within("the start", start).await.unwrap().unwrap();
    page
}

#[tokio::test]
async fn a_server_uses_a_page_of_the_app() {
    let mut app = app().await;
    let (bridge, _) = server(Some(app.relay.address()));
    let mut page = open(&mut app, &bridge).await;
    let events = Arc::new(Mutex::new(Vec::new()));
    let heard = Arc::clone(&events);
    bridge.on(Arc::new(move |event| heard.lock().unwrap().push(event.clone())));

    let bytes: Vec<u8> = (0..300_000_u32).map(|n| n as u8).collect();
    let sending = bridge.clone();
    let data = Payload::Binary(bytes.clone());
    let sent = tokio::spawn(async move { sending.send("peer", Channel::Rpc, data).await });
    let command = within("the command", page.complete_next()).await;
    within("the answer", sent).await.unwrap().unwrap();
    assert_eq!((command.kind(), command.binary.as_ref()), (Some("send"), Some(&bytes)));

    page.post(json!({ "type": "data", "peerId": "peer", "channel": "rpc" }), Some(bytes));
    page.post(json!({ "type": "data", "peerId": "peer", "channel": "rpc", "data": "text" }), None);
    until("the messages of the page", || events.lock().unwrap().len() == 2).await;

    renew_lent_signals();
    assert_eq!(within("the renewal", page.complete_next()).await.kind(), Some("renew-signals"));

    let stopping = bridge.clone();
    let stop = tokio::spawn(async move { stopping.stop().await });
    assert_eq!(within("the close", page.complete_next()).await.kind(), Some("close"));
    within("the stop", stop).await.unwrap().unwrap();
    let closed = Arc::clone(&page.closed);
    until("the end of the page", || closed.load(Ordering::SeqCst)).await;
}

#[tokio::test]
async fn after_a_lost_page_the_next_start_gets_a_new_one() {
    let mut app = app().await;
    let (bridge, pages) = server(Some(app.relay.address()));
    let page = open(&mut app, &bridge).await;
    page.inbox.lost("crashed");
    until("the loss", || !bridge.is_open()).await;

    let page = open(&mut app, &bridge).await;
    assert!(bridge.is_open());
    pages.stop_page();
    until("the stop", || !bridge.is_open()).await;
    let closed = Arc::clone(&page.closed);
    until("the end of the page", || closed.load(Ordering::SeqCst)).await;
    open(&mut app, &bridge).await;
}

#[tokio::test]
async fn only_a_process_with_the_secret_gets_a_page() {
    let mut app = app().await;
    let address = app.relay.address();
    let wrong = RelayAddress { secret: "x".repeat(address.secret.len()), ..address.clone() };
    for address in [Some(wrong), None] {
        let (bridge, _) = server(address);
        assert!(within("the refusal", bridge.start()).await.is_err());
        assert!(app.pages.try_recv().is_err(), "no page opened");
    }
    assert_eq!(RelayAddress::from_value(&address.to_value()), Some(address));
}

#[tokio::test]
async fn the_app_stays_awake_while_a_server_serves() {
    static AWAKE: AtomicBool = AtomicBool::new(false);
    codebot_team_webrtc::set_serving_listener(|on| AWAKE.store(on, Ordering::SeqCst));
    let mut app = app().await;
    let (bridge, pages) = server(Some(app.relay.address()));
    pages.set_serving(true);
    let page = open(&mut app, &bridge).await;
    until("the serving before the page", || AWAKE.load(Ordering::SeqCst)).await;
    pages.set_serving(false);
    until("the end of the serving", || !AWAKE.load(Ordering::SeqCst)).await;
    pages.set_serving(true);
    until("the serving again", || AWAKE.load(Ordering::SeqCst)).await;
    page.inbox.lost("crashed");
    until("the end of the page", || !AWAKE.load(Ordering::SeqCst)).await;
}
