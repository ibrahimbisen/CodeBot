mod support;

use std::sync::atomic::Ordering;

use serde_json::json;
use support::{Host, PEER, SESSION, unsigned_data, until};

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_connection_that_never_signed_in_carries_no_data() {
    for (channel, data) in unsigned_data() {
        let mut host = Host::open(&format!("sign-in-never-{channel}")).await;
        host.announce().await;
        host.connect("first");
        host.data(channel, &data);
        assert_eq!(host.next_command().await.fields["type"], "disconnect-peer", "{channel}");
        host.no_command().await;
        assert!(host.requests.lock().unwrap().is_empty(), "{channel}");
        host.peer.dispose().await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_second_connection_of_a_signed_in_session_signs_in_itself() {
    for (channel, data) in unsigned_data() {
        let mut host = Host::open(&format!("sign-in-second-{channel}")).await;
        host.announce().await;
        host.sign_in("first").await;
        assert_eq!(host.member(), host.session_member());
        host.announce().await;
        host.connect("second");
        host.data(channel, &data);
        assert_eq!(host.next_command().await.fields["type"], "disconnect-peer", "{channel}");
        host.no_command().await;
        assert!(host.requests.lock().unwrap().is_empty(), "{channel}");
        assert_eq!(host.member(), None, "{channel}");
        host.peer.dispose().await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn browser_traffic_never_ends_the_connection() {
    let mut host = Host::open("sign-in-egress").await;
    host.announce().await;
    let binding = host.connect("first");
    let egress = json!({ "type": "egress-data", "peerId": PEER, "data": "{}" });
    host.post(egress.clone());
    host.no_command().await;
    host.sign_in_on(&binding).await;
    host.post(egress);
    host.data("rpc", support::request("request-1", "/v1/missing"));
    assert_eq!(host.next_send().await.1["requestId"], "request-1");
    host.no_command().await;
    host.peer.dispose().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_unreadable_file_frame_keeps_the_session_for_the_next_connection() {
    let mut host = Host::open("sign-in-bad-file").await;
    host.announce().await;
    host.sign_in("first").await;
    host.data("files", "no file frame");
    assert_eq!(host.next_command().await.fields["type"], "disconnect-peer");
    host.post(json!({ "type": "peer-disconnected", "peerId": PEER }));
    host.no_command().await;
    assert!(host.hooks.closed.lock().unwrap().is_empty());
    host.announce().await;
    host.sign_in("second").await;
    host.peer.dispose().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_closed_connection_is_replaced_by_one_with_its_own_sign_in() {
    let mut host = Host::open("sign-in-replaced").await;
    host.announce().await;
    host.sign_in("first").await;
    host.post(json!({ "type": "peer-path-lost", "peerId": PEER }));
    host.post(json!({ "type": "peer-connection-closed", "peerId": PEER, "reason": "identity-changed" }));
    until("the session did not end", || host.member().is_none()).await;
    host.sign_in("second").await;
    assert_eq!(*host.hooks.paths.lock().unwrap(), [true, false]);
    assert!(host.hooks.closed.lock().unwrap().is_empty());
    host.data("rpc", support::request("request-1", "/v1/missing"));
    let command = host.next_command().await;
    assert_eq!((&command.fields["type"], &command.fields["connection"]), (&json!("send"), &json!("client-second")));
    host.peer.dispose().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn many_sign_ins_at_once_start_one_check_at_a_time() {
    let mut host = Host::open("sign-in-many").await;
    host.announce().await;
    let binding = host.connect("first");
    let inits: Vec<_> = (0..20).map(|_| host.auth_init(&binding)).collect();
    inits.iter().for_each(|init| host.data("rpc", init));
    let last = &inits[19];
    let ready = loop {
        let (_, ready) = host.next_send().await;
        if ready["clientNonce"] == last["clientNonce"] {
            break ready;
        }
    };
    assert_eq!(host.hooks.checks_at_once.load(Ordering::SeqCst), 1);
    host.data("rpc", support::auth_complete(&ready));
    assert_eq!(host.next_send().await.1["type"], "auth-confirmed");
    host.peer.dispose().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_proof_of_one_connection_does_not_count_for_another() {
    let mut host = Host::open("sign-in-other-proof").await;
    host.announce().await;
    let first = host.connect("first");
    let init = host.auth_init(&first);
    host.connect("second");
    host.data("rpc", init);
    assert_eq!(host.next_command().await.fields["type"], "disconnect-peer");
    host.peer.dispose().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_signal_reconnect_keeps_the_signed_in_connection() {
    let mut host = Host::open("sign-in-signal-reconnect").await;
    host.announce().await;
    host.sign_in("first").await;
    host.announce().await;
    host.connect("first");
    host.data("rpc", support::request("request-1", "/v1/missing"));
    let (channel, response) = host.next_send().await;
    assert_eq!((channel.as_str(), &response["requestId"]), ("rpc", &json!("request-1")));
    assert_eq!(host.member(), host.session_member());
    assert!(host.hooks.closed.lock().unwrap().is_empty());
    host.data("rpc", support::request("request-2", "/v1/missing"));
    host.next_send().await;
    host.peer.revoke_session(SESSION).await;
    until("the session did not end", || host.member().is_none()).await;
}
