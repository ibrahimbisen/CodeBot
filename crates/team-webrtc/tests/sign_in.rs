mod support;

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
async fn browser_traffic_before_the_sign_in_ends_the_connection() {
    let mut host = Host::open("sign-in-egress").await;
    host.announce().await;
    host.connect("first");
    host.post(json!({ "type": "egress-open", "peerId": PEER }));
    host.no_command().await;
    host.post(json!({ "type": "egress-data", "peerId": PEER, "data": "{}" }));
    assert_eq!(host.next_command().await.fields["type"], "disconnect-peer");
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
