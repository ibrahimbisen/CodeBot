use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use codebot_team_webrtc::bridge::Bridge;
use codebot_team_webrtc::messages::{BridgeEvent, Channel, ConnectInput, IcePolicy, PeerSide};
use codebot_team_webrtc::page::Payload;
use codebot_team_webrtc_native::NativePageHost;
use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use tokio::net::TcpListener;
use tokio::sync::mpsc;
use tokio_tungstenite::tungstenite::Message;

type Peers = Arc<Mutex<HashMap<&'static str, mpsc::UnboundedSender<Option<Value>>>>>;

async fn relay(peers: Peers) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("ws://127.0.0.1:{}/v1/signal", listener.local_addr().unwrap().port());
    tokio::spawn(async move {
        while let Ok((stream, _)) = listener.accept().await {
            let peers = peers.clone();
            tokio::spawn(async move {
                let mut socket = tokio_tungstenite::accept_async(stream).await.unwrap();
                let Some(Ok(Message::Text(hello))) = socket.next().await else { return };
                let hello: Value = serde_json::from_str(&hello).unwrap();
                let role = if hello["peer"] == "host" { "host" } else { "client" };
                let other = if role == "host" { "client" } else { "host" };
                let (sender, mut outgoing) = mpsc::unbounded_channel();
                peers.lock().unwrap().insert(role, sender.clone());
                let ready = |connection: Value| {
                    json!({ "type": "ready", "version": 1, "connectionId": connection, "resumeToken": "resume", "iceServers": [{ "urls": ["stun:127.0.0.1:3478"] }, {
                        "urls": [
                            "turn:127.0.0.1:3478?transport=udp", "turn:127.0.0.1:3478?transport=tcp",
                            "turns:127.0.0.1:5349?transport=tcp", "turn:127.0.0.1:80?transport=tcp",
                        ],
                        "username": "user", "credential": "credential",
                    }] })
                };
                if role == "host" {
                    sender.send(Some(ready(Value::Null))).unwrap();
                } else {
                    let host = peers.lock().unwrap().get("host").cloned().unwrap();
                    host.send(Some(json!({
                        "type": "peer-ready", "version": 1, "connectionId": "connection-1", "sessionId": "session-1",
                        "userId": "user-1", "membershipId": "member-1", "role": "owner",
                        "sessionExpiresAt": 4_000_000_000_i64, "resumed": false,
                    })))
                    .unwrap();
                    sender.send(Some(ready(json!("connection-1")))).unwrap();
                }
                loop {
                    tokio::select! {
                        message = outgoing.recv() => match message {
                            Some(Some(value)) => socket.send(Message::text(value.to_string())).await.unwrap(),
                            _ => return,
                        },
                        message = socket.next() => match message {
                            Some(Ok(Message::Text(text))) => {
                                let value: Value = serde_json::from_str(&text).unwrap();
                                if value["type"] == "turn-refresh" {
                                    sender.send(Some(ready(Value::Null))).unwrap();
                                } else if let Some(peer) = peers.lock().unwrap().get(other) {
                                    let _ = peer.send(Some(value));
                                }
                            }
                            Some(Ok(_)) => {}
                            _ => return,
                        },
                    }
                }
            });
        }
    });
    url
}

fn watch(bridge: &Bridge) -> mpsc::UnboundedReceiver<BridgeEvent> {
    let (sender, receiver) = mpsc::unbounded_channel();
    bridge.on(Arc::new(move |event| {
        if std::env::var("LINK_EVENTS").is_ok() {
            eprintln!("{:.300}", format!("{event:?}"));
        }
        let _ = sender.send(event.clone());
    }));
    receiver
}

async fn until<T>(
    events: &mut mpsc::UnboundedReceiver<BridgeEvent>,
    what: &str,
    mut pick: impl FnMut(BridgeEvent) -> Option<T>,
) -> T {
    tokio::time::timeout(Duration::from_secs(40), async {
        loop {
            if let Some(found) = pick(events.recv().await.expect("events")) {
                return found;
            }
        }
    })
    .await
    .unwrap_or_else(|_| panic!("{what} did not come"))
}

fn connect(peer_id: &str, url: &str, peer: PeerSide) -> ConnectInput {
    ConnectInput {
        peer_id: peer_id.into(),
        signal_url: url.into(),
        token: "token".into(),
        peer,
        private_network: None,
        wait_for_host: None,
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn two_native_peers_connect_and_exchange_data() {
    let _ = tracing_subscriber::fmt().with_env_filter(tracing_subscriber::EnvFilter::from_default_env()).with_test_writer().try_init();
    let url = relay(Peers::default()).await;
    let host = Bridge::new(Arc::new(NativePageHost), IcePolicy::All);
    let client = Bridge::new(Arc::new(NativePageHost), IcePolicy::All);
    let mut host_events = watch(&host);
    let mut client_events = watch(&client);

    host.connect(connect("host", &url, PeerSide::Host)).await.unwrap();
    until(&mut host_events, "the host signal", |event| matches!(event, BridgeEvent::SignalReady { .. }).then_some(())).await;
    client.connect(connect("client", &url, PeerSide::Client)).await.unwrap();

    let (child, connection) = until(&mut host_events, "the incoming device", |event| match event {
        BridgeEvent::Incoming { peer_id, connection } => Some((peer_id, connection)),
        _ => None,
    })
    .await;
    assert_eq!(connection.host_id, "host");
    let client_binding = until(&mut client_events, "the client connection", |event| match event {
        BridgeEvent::Connected { binding, .. } => binding,
        _ => None,
    })
    .await;
    let host_binding = until(&mut host_events, "the host connection", |event| match event {
        BridgeEvent::Connected { binding, .. } => binding,
        _ => None,
    })
    .await;
    assert_eq!(client_binding.local_fingerprint, host_binding.remote_fingerprint);
    assert_eq!(client_binding.remote_fingerprint, host_binding.local_fingerprint);

    let large: String = "agent ".repeat(200_000);
    client.send("client", Channel::Rpc, Payload::Text("ping".into())).await.unwrap();
    client.send("client", Channel::Files, Payload::Binary(vec![7; 1_500_000])).await.unwrap();
    for expected in [Payload::Text("ping".into()), Payload::Binary(vec![7; 1_500_000])] {
        let data = until(&mut host_events, "data at the host", |event| match event {
            BridgeEvent::Data { data, .. } => Some(data),
            _ => None,
        })
        .await;
        assert_eq!(data, expected);
    }
    host.send(&child, Channel::Events, Payload::Text(large.clone())).await.unwrap();
    let data = until(&mut client_events, "data at the client", |event| match event {
        BridgeEvent::Data { data, .. } => Some(data),
        _ => None,
    })
    .await;
    assert_eq!(data, Payload::Text(large));

    client.restart_ice("client").await.unwrap();
    until(&mut client_events, "the answer after the restart", |event| {
        matches!(event, BridgeEvent::Answered { .. }).then_some(())
    })
    .await;
    tokio::time::sleep(Duration::from_secs(3)).await;
    client.send("client", Channel::Rpc, Payload::Text("after restart".into())).await.unwrap();
    let data = until(&mut host_events, "data after the restart", |event| match event {
        BridgeEvent::Data { data, .. } => Some(data),
        _ => None,
    })
    .await;
    assert_eq!(data, Payload::Text("after restart".into()));

    client.disconnect("client").await.unwrap();
    until(&mut host_events, "the end of the device", |event| {
        matches!(event, BridgeEvent::Disconnected { .. }).then_some(())
    })
    .await;
    host.stop().await.unwrap();
    client.stop().await.unwrap();
}
