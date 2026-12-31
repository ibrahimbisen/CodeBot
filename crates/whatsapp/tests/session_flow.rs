//! The session (reconnects, close decisions, the send queue with the server ack, LID addressing) against
//! the local mock server. No WhatsApp server is involved.
mod support;

use codebot_whatsapp::binary::Node;
use codebot_whatsapp::compose;
use codebot_whatsapp::session::{Outgoing, SendError, SessionEvent, SessionOptions, SessionState, Timings, WhatsAppSession};
use codebot_whatsapp::store::DeviceStore;
use codebot_whatsapp::ws::WsDialer;
use std::sync::Arc;
use std::time::Duration;
use support::{link, FakeDevice, Linked, MockServer, ServerConn, CONTACT, WAIT};
use tokio::sync::mpsc;

const CONTACT_LID: &str = "777000111@lid";

fn session(server: &MockServer, store: Arc<DeviceStore>, read_only: bool) -> Arc<WhatsAppSession> {
    let timings = Timings {
        backoff_scale: 0.01,
        chat_pacing: Duration::from_millis(1),
        ack_wait: Duration::from_secs(5),
        ..Timings::default()
    };
    let session = WhatsAppSession::new(SessionOptions {
        store,
        dialer: Arc::new(WsDialer::local(server.address.clone())),
        pairing: false,
        fetch_version: None,
        read_only: Arc::new(move |_| read_only),
        timings,
        cert_root: server.root.public,
        media: Default::default(),
    });
    // The session's loop (pattern D7): the test owns it.
    tokio::spawn(Arc::clone(&session).run(tokio_util::sync::CancellationToken::new()));
    session
}

async fn state(events: &mut mpsc::UnboundedReceiver<SessionEvent>, wanted: SessionState) {
    loop {
        let event = tokio::time::timeout(WAIT, events.recv())
            .await
            .unwrap_or_else(|_| panic!("timed out waiting for {wanted:?}"))
            .expect("events");
        if let SessionEvent::State(state) = event
            && state == wanted {
                return;
            }
    }
}

/// Lets a session log in on a new server connection.
async fn login(server: &mut MockServer) -> ServerConn {
    let mut conn = server.next_conn().await;
    conn.send(Node::new("success").attr("t", "1700000000").attr("lid", support::ME_LID));
    conn.serve_login(50).await;
    conn
}

fn device_list(jid: &str, ids: &[u32]) -> Node {
    Node::new("user").attr("jid", jid).children(vec![Node::new("devices").children(vec![Node::new("device-list")
        .children(
            ids.iter()
                .map(|id| {
                    let device = Node::new("device").attr("id", id.to_string());
                    if *id == 0 { device } else { device.attr("key-index", "1") }
                })
                .collect(),
        )])])
}

/// Serves a 1:1 post to the contact by its LID; returns the message stanza.
async fn serve_post(conn: &mut ServerConn, contact: &FakeDevice, phone: &FakeDevice, first: bool) -> Node {
    if first {
        // The LID of the contact (usync, `lid` protocol).
        let lid = conn.wait_iq("usync").await;
        let usync = lid.child("usync").unwrap();
        assert_eq!(usync.get_attr("context"), Some("background"));
        conn.reply(&lid, vec![Node::new("usync").children(vec![Node::new("list").children(vec![
            Node::new("user").attr("jid", CONTACT).children(vec![Node::new("lid").attr("val", CONTACT_LID)]),
        ])])]);
        let devices = conn.wait_iq("usync").await;
        let users: Vec<&str> = devices.child("usync").unwrap().child("list").unwrap().all_children().iter()
            .map(|u| u.get_attr("jid").unwrap()).collect();
        assert_eq!(users, vec!["999888777666555@lid", CONTACT_LID], "both by LID");
        conn.reply(&devices, vec![Node::new("usync").children(vec![Node::new("list").children(vec![
            device_list("999888777666555@lid", &[0, 7]),
            device_list(CONTACT_LID, &[0]),
        ])])]);
        let keys = conn.wait_iq("encrypt").await;
        conn.reply(&keys, vec![Node::new("list").children(vec![
            phone.bundle_node("999888777666555@lid"),
            contact.bundle_node(CONTACT_LID),
        ])]);
    }
    let stanza = conn.wait_for("the post", |n| n.tag == "message").await;
    assert_eq!(stanza.get_attr("to"), Some(CONTACT_LID));
    if first {
        // The privacy token is issued after a new post, not after an edit (a protocol message).
        let privacy = conn.wait_iq("privacy").await;
        conn.reply(&privacy, vec![]);
    }
    stanza
}

#[tokio::test]
async fn sends_by_lid_reconnects_and_stops_when_logged_out() {
    let mut server = MockServer::start().await;
    let Linked { store, client, _dir, .. } = link(&mut server).await;
    client.close(codebot_whatsapp::socket::CloseReason::new(428, "test done"));
    drop(client);

    let session = session(&server, Arc::clone(&store), false);
    let mut events = session.subscribe();
    session.start(false);
    state(&mut events, SessionState::Connecting).await;
    let mut conn = login(&mut server).await;
    state(&mut events, SessionState::Open).await;
    assert!(session.client().is_some());

    // A post goes to the contact's LID and waits for the server ack.
    let contact = FakeDevice::new(CONTACT);
    let phone = FakeDevice::new("15550001111@s.whatsapp.net");
    let send = {
        let session = Arc::clone(&session);
        tokio::spawn(async move {
            session
                .send(CONTACT, Outgoing { message: compose::text("hello", &[]), quoted: None, message_id: None, media: None })
                .await
        })
    };
    let stanza = serve_post(&mut conn, &contact, &phone, true).await;
    let id = stanza.get_attr("id").unwrap().to_string();
    conn.send(Node::new("ack").attr("class", "message").attr("id", id.clone()));
    let sent = send.await.unwrap().expect("confirmed");
    assert_eq!(sent.id, id);
    assert!(session.is_own_post(&id));
    assert!(store.has_outbound(&id).unwrap(), "kept for retry receipts");
    let secret = sent.message.message_context_info.as_ref().and_then(|c| c.message_secret.as_ref());
    assert_eq!(secret.map(Vec::len), Some(32));

    // An edit of that post goes to the same LID chat, with edit=1; a server error is a refusal.
    let edit = {
        let session = Arc::clone(&session);
        let key = codebot_whatsapp::message::MessageKey {
            remote_jid: CONTACT.into(),
            from_me: true,
            id: id.clone(),
            ..Default::default()
        };
        tokio::spawn(async move {
            session
                .send(CONTACT, Outgoing { message: compose::edit(&key, "hello again", 1), quoted: None, message_id: None, media: None })
                .await
        })
    };
    let stanza = serve_post(&mut conn, &contact, &phone, false).await;
    assert_eq!(stanza.get_attr("edit"), Some("1"));
    conn.send(Node::new("ack").attr("class", "message").attr("id", stanza.get_attr("id").unwrap()).attr("error", "479"));
    assert_eq!(edit.await.unwrap().unwrap_err(), SendError::Refused("479".into()));

    // The server drops the connection: the session comes back by itself.
    conn.hang_up();
    state(&mut events, SessionState::Reconnecting).await;
    let conn = login(&mut server).await;
    state(&mut events, SessionState::Open).await;

    // A restart request (515) reconnects at once.
    conn.send(Node::new("stream:error").attr("code", "515"));
    state(&mut events, SessionState::Reconnecting).await;
    let conn = login(&mut server).await;
    state(&mut events, SessionState::Open).await;

    // Logged out on the phone: the session stops for good.
    conn.send(Node::new("failure").attr("reason", "401"));
    state(&mut events, SessionState::LoggedOut).await;
    assert!(session.client().is_none());
    let refused = session
        .send(CONTACT, Outgoing { message: compose::text("late", &[]), quoted: None, message_id: None, media: None })
        .await;
    assert_eq!(refused.unwrap_err(), SendError::NotConnected);
}

#[tokio::test]
async fn read_only_chats_get_nothing_and_messages_wait_for_a_listener() {
    let mut server = MockServer::start().await;
    let Linked { store, client, upload, _dir, .. } = link(&mut server).await;
    client.close(codebot_whatsapp::socket::CloseReason::new(428, "test done"));
    drop(client);
    let session = session(&server, Arc::clone(&store), true);
    session.start(false);
    let mut conn = login(&mut server).await;

    // A message before anyone listens is kept for the first listener.
    let mut contact = FakeDevice::new(CONTACT);
    let bundle = support::bundle_from_upload(&upload);
    let encrypted = contact.encrypt_to("client", Some(&bundle), &support::padded(&codebot_whatsapp::proto::Message {
        conversation: Some("early".into()),
        ..Default::default()
    }));
    conn.send(
        Node::new("message").attr("from", CONTACT).attr("id", "E1").attr("t", "1700000100").attr("type", "text")
            .children(vec![Node::new("enc").attr("v", "2").attr("type", "pkmsg").bytes(encrypted.ciphertext)]),
    );
    conn.wait_for("the receipt", |n| n.tag == "receipt").await;
    let mut events = session.subscribe();
    let message = loop {
        match tokio::time::timeout(WAIT, events.recv()).await.unwrap().unwrap() {
            SessionEvent::Messages { messages, append } => {
                assert!(!append);
                break messages.into_iter().next().unwrap();
            }
            _ => continue,
        }
    };
    assert_eq!(message.message.unwrap().conversation.as_deref(), Some("early"));

    let refused = session
        .send(CONTACT, Outgoing { message: compose::text("no", &[]), quoted: None, message_id: None, media: None })
        .await;
    assert_eq!(refused.unwrap_err(), SendError::ReadOnly);
    session.stop();
    assert_eq!(session.state(), SessionState::Stopped);
}

async fn serve_until_post(conn: &mut ServerConn, contact: &FakeDevice, phone: &FakeDevice) -> Node {
    loop {
        let node = conn.recv().await.expect("the post");
        if node.tag == "message" {
            return node;
        }
        if node.tag != "iq" {
            continue;
        }
        let wants_devices = node
            .child("usync")
            .and_then(|usync| usync.child("query"))
            .is_some_and(|query| query.child("devices").is_some());
        match node.get_attr("xmlns") {
            Some("usync") if wants_devices => conn.reply(&node, vec![Node::new("usync").children(vec![
                Node::new("list").children(vec![
                    device_list("999888777666555@lid", &[0, 7]),
                    device_list(CONTACT_LID, &[0]),
                ]),
            ])]),
            Some("usync") => conn.reply(&node, vec![Node::new("usync").children(vec![Node::new("list").children(vec![
                Node::new("user").attr("jid", CONTACT).children(vec![Node::new("lid").attr("val", CONTACT_LID)]),
            ])])]),
            Some("encrypt") => conn.reply(&node, vec![Node::new("list").children(vec![
                phone.bundle_node("999888777666555@lid"),
                contact.bundle_node(CONTACT_LID),
            ])]),
            _ => conn.reply(&node, vec![]),
        }
    }
}

#[tokio::test]
async fn a_post_without_a_confirmation_goes_out_again_with_the_same_id() {
    let mut server = MockServer::start().await;
    let Linked { store, client, _dir, .. } = link(&mut server).await;
    client.close(codebot_whatsapp::socket::CloseReason::new(428, "test done"));
    drop(client);
    let session = session(&server, Arc::clone(&store), false);
    session.start(false);
    let mut silent = login(&mut server).await;

    let contact = FakeDevice::new(CONTACT);
    let phone = FakeDevice::new("15550001111@s.whatsapp.net");
    let send = {
        let session = Arc::clone(&session);
        tokio::spawn(async move { session.send(CONTACT, Outgoing::new(compose::text("hello", &[]))).await })
    };
    let first = serve_until_post(&mut silent, &contact, &phone).await;

    let mut conn = login(&mut server).await;
    let second = serve_until_post(&mut conn, &contact, &phone).await;
    let id = second.get_attr("id").unwrap().to_string();
    assert_eq!(first.get_attr("id"), Some(id.as_str()));
    conn.send(Node::new("ack").attr("class", "message").attr("id", id.clone()));
    assert_eq!(send.await.unwrap().expect("confirmed").id, id);
    session.stop();
}
