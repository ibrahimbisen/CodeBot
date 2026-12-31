//! The client against a local mock server: QR pairing, the restart, login, prekey upload, receiving and
//! sending 1:1 and group text, receipts, acks and close codes. No WhatsApp server is involved.
mod support;

use codebot_whatsapp::binary::Node;
use codebot_whatsapp::client::{Client, ClientEvent, RelayOptions};
use codebot_whatsapp::crypto::generate_key_pair;
use codebot_whatsapp::proto;
use codebot_whatsapp::repository::SignalRepository;
use codebot_whatsapp::signal::group_cipher::{
    create_distribution_message, create_own_sender_key, decrypt_group_message, encrypt_group_message,
    process_distribution_message,
};
use codebot_whatsapp::socket::reason;
use codebot_whatsapp::store::{system_clock, DeviceStore};
use codebot_whatsapp::ws::WsDialer;
use std::sync::Arc;
use support::{bundle_from_upload, config, link, next_event, padded, unpadded, FakeDevice, Linked, MockServer, CONTACT};

fn text_of(message: &proto::Message) -> String {
    message
        .conversation
        .clone()
        .or_else(|| message.extended_text_message.as_ref().and_then(|e| e.text.clone()))
        .unwrap_or_default()
}

#[tokio::test]
async fn pairs_logs_in_and_exchanges_text() {
    let mut server = MockServer::start().await;
    let Linked {
        store,
        repo,
        client,
        mut events,
        mut conn,
        upload,
        _dir,
    } = link(&mut server).await;

    // A contact writes first (pkmsg to the uploaded prekeys).
    let mut contact = FakeDevice::new(CONTACT);
    let bundle = bundle_from_upload(&upload);
    let hello = proto::Message {
        conversation: Some("hi bot".into()),
        ..Default::default()
    };
    let encrypted = contact.encrypt_to("client", Some(&bundle), &padded(&hello));
    assert_eq!(encrypted.kind.as_str(), "pkmsg");
    conn.send(
        Node::new("message")
            .attr("from", CONTACT)
            .attr("id", "M1")
            .attr("t", "1700000100")
            .attr("type", "text")
            .attr("notify", "Ann")
            .children(vec![Node::new("enc").attr("v", "2").attr("type", "pkmsg").bytes(encrypted.ciphertext)]),
    );
    let ClientEvent::Message(message) = next_event(&mut events, "the message", |e| matches!(e, ClientEvent::Message(_))).await else {
        unreachable!()
    };
    assert_eq!(text_of(message.message.as_ref().unwrap()), "hi bot");
    assert_eq!(message.key.remote_jid, CONTACT);
    assert_eq!(message.push_name.as_deref(), Some("Ann"));
    assert!(!message.key.from_me);
    let receipt = conn.wait_for("the receipt", |n| n.tag == "receipt" && n.get_attr("id") == Some("M1")).await;
    assert_eq!(receipt.get_attr("to"), Some(CONTACT));
    assert_eq!(receipt.get_attr("type"), Some("inactive"));
    // The one-time prekey was used up.
    assert!(store.get_key("pre-key", &bundle.pre_key.as_ref().unwrap().key_id.to_string()).unwrap().is_none());

    // A second message on the same session (`msg`).
    let second = contact.encrypt_to("client", None, &padded(&proto::Message {
        conversation: Some("second".into()),
        ..Default::default()
    }));
    // Until the contact hears back, its messages stay prekey messages (Signal keeps the pending prekey).
    assert_eq!(second.kind.as_str(), "pkmsg");
    conn.send(
        Node::new("message")
            .attr("from", CONTACT)
            .attr("id", "M2")
            .attr("t", "1700000101")
            .attr("type", "text")
            .children(vec![Node::new("enc").attr("v", "2").attr("type", second.kind.as_str()).bytes(second.ciphertext)]),
    );
    let ClientEvent::Message(message) = next_event(&mut events, "the second message", |e| matches!(e, ClientEvent::Message(_))).await else {
        unreachable!()
    };
    assert_eq!(text_of(message.message.as_ref().unwrap()), "second");

    // The bot answers: device list, a key fetch for the own phone, then the message.
    let mut own_phone = FakeDevice::new("15550001111@s.whatsapp.net");
    let send = {
        let client = Arc::clone(&client);
        tokio::spawn(async move {
            let message = proto::Message {
                extended_text_message: Some(Box::new(proto::message::ExtendedTextMessage {
                    text: Some("hello Ann".into()),
                    ..Default::default()
                })),
                ..Default::default()
            };
            client.relay_message(CONTACT, &message, RelayOptions {
                use_user_devices_cache: true,
                ..Default::default()
            }).await
        })
    };
    let usync = conn.wait_iq("usync").await;
    let users: Vec<String> = usync.child("usync").unwrap().child("list").unwrap().all_children().iter()
        .map(|u| u.get_attr("jid").unwrap().to_string()).collect();
    assert_eq!(users, vec!["15550001111@s.whatsapp.net".to_string(), CONTACT.to_string()]);
    let device_list = |jid: &str, ids: &[u32]| {
        Node::new("user").attr("jid", jid).children(vec![Node::new("devices").children(vec![
            Node::new("device-list").children(ids.iter().map(|id| {
                let mut device = Node::new("device").attr("id", id.to_string());
                if *id != 0 { device = device.attr("key-index", "1"); }
                device
            }).collect()),
        ])])
    };
    conn.send(Node::new("iq").attr("id", usync.get_attr("id").unwrap()).attr("type", "result").children(vec![
        Node::new("usync").children(vec![Node::new("list").children(vec![
            device_list("15550001111@s.whatsapp.net", &[0, 7]),
            device_list(CONTACT, &[0]),
        ])]),
    ]));
    let key_fetch = conn.wait_iq("encrypt").await;
    let wanted: Vec<String> = key_fetch.child("key").unwrap().all_children().iter()
        .map(|u| u.get_attr("jid").unwrap().to_string()).collect();
    assert_eq!(wanted, vec!["999888777666555@lid".to_string()], "the own phone, by its LID");
    conn.send(Node::new("iq").attr("id", key_fetch.get_attr("id").unwrap()).attr("type", "result").children(vec![
        Node::new("list").children(vec![own_phone.bundle_node("999888777666555@lid")]),
    ]));
    let stanza = conn.wait_for("the message stanza", |n| n.tag == "message").await;
    // After a 1:1 post the client issues its privacy token to the contact and keeps the answer.
    let privacy = conn.wait_iq("privacy").await;
    let token = privacy.child("tokens").unwrap().child("token").unwrap();
    assert_eq!(token.get_attr("jid"), Some(CONTACT));
    assert_eq!(token.get_attr("type"), Some("trusted_contact"));
    conn.reply(&privacy, vec![]);
    let id = send.await.unwrap().expect("sent");
    let stored = tokio::time::timeout(support::WAIT, async {
        loop {
            if let Some(stored) = store.get_key("tctoken", CONTACT).unwrap() {
                return stored;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("the sender timestamp is kept");
    assert!(stored.get("senderTimestamp").is_some());
    assert_eq!(stanza.get_attr("id"), Some(id.as_str()));
    assert_eq!(stanza.get_attr("to"), Some(CONTACT));
    assert_eq!(stanza.get_attr("type"), Some("text"));
    let participants = stanza.child("participants").expect("participants");
    let mut seen_contact = false;
    let mut seen_phone = false;
    for to in participants.all_children() {
        let enc = &to.all_children()[0];
        let kind = enc.get_attr("type").unwrap();
        let bytes = enc.content_bytes().unwrap();
        match to.get_attr("jid").unwrap() {
            CONTACT => {
                assert_eq!(kind, "msg");
                let plain = unpadded(&contact.decrypt("client", kind, bytes));
                assert_eq!(text_of(&plain), "hello Ann");
                seen_contact = true;
            }
            "15550001111@s.whatsapp.net" => {
                assert_eq!(kind, "pkmsg");
                let plain = unpadded(&own_phone.decrypt("client", kind, bytes));
                let dsm = plain.device_sent_message.expect("own devices get the device-sent copy");
                assert_eq!(dsm.destination_jid.as_deref(), Some(CONTACT));
                assert_eq!(text_of(dsm.message.as_ref().unwrap()), "hello Ann");
                seen_phone = true;
            }
            other => panic!("unexpected device {other}"),
        }
    }
    assert!(seen_contact && seen_phone);
    assert!(stanza.child("device-identity").is_some(), "a pkmsg carries the device identity");

    // The server acks it.
    conn.send(Node::new("ack").attr("class", "message").attr("id", id.clone()).attr("from", CONTACT));
    let ClientEvent::MessageAck { id: acked, error } = next_event(&mut events, "the ack", |e| matches!(e, ClientEvent::MessageAck { .. })).await else {
        unreachable!()
    };
    assert_eq!(acked, id);
    assert_eq!(error, None);
    let _ = repo;

    // A delivery receipt from the contact is reported and acked.
    conn.send(Node::new("receipt").attr("from", CONTACT).attr("id", id.clone()).attr("t", "1700000200"));
    let ClientEvent::Receipt(receipt) = next_event(&mut events, "the receipt", |e| matches!(e, ClientEvent::Receipt(_))).await else {
        unreachable!()
    };
    assert_eq!(receipt.ids, vec![id.clone()]);
    conn.wait_for("the receipt ack", |n| n.tag == "ack" && n.get_attr("class") == Some("receipt")).await;

    // A failure closes with its code.
    conn.send(Node::new("failure").attr("reason", "401"));
    let ClientEvent::Closed(why) = next_event(&mut events, "close", |e| matches!(e, ClientEvent::Closed(_))).await else {
        unreachable!()
    };
    assert_eq!(why.code, reason::LOGGED_OUT);
}

#[tokio::test]
async fn group_messages_use_sender_keys() {
    let mut server = MockServer::start().await;
    let Linked {
        client,
        mut events,
        mut conn,
        upload,
        _dir,
        ..
    } = link(&mut server).await;
    const GROUP: &str = "120363000000000001@g.us";
    let mut contact = FakeDevice::new(CONTACT);

    // The contact sends to the group: its sender key goes in a pkmsg, the text in an skmsg.
    let bundle = bundle_from_upload(&upload);
    let mut their_key = create_own_sender_key(None).unwrap();
    let skdm = create_distribution_message(&mut their_key).unwrap();
    let distribution = proto::Message {
        sender_key_distribution_message: Some(proto::message::SenderKeyDistributionMessage {
            group_id: Some(GROUP.into()),
            axolotl_sender_key_distribution_message: Some(skdm),
        }),
        ..Default::default()
    };
    let pairwise = contact.encrypt_to("client", Some(&bundle), &padded(&distribution));
    let group_text = encrypt_group_message(&mut their_key, &padded(&proto::Message {
        conversation: Some("hello group".into()),
        ..Default::default()
    })).unwrap();
    conn.send(
        Node::new("message")
            .attr("from", GROUP)
            .attr("participant", CONTACT)
            .attr("id", "G1")
            .attr("t", "1700000300")
            .attr("type", "text")
            .children(vec![
                Node::new("enc").attr("v", "2").attr("type", "pkmsg").bytes(pairwise.ciphertext),
                Node::new("enc").attr("v", "2").attr("type", "skmsg").bytes(group_text),
            ]),
    );
    let ClientEvent::Message(message) = next_event(&mut events, "the group message", |e| matches!(e, ClientEvent::Message(_))).await else {
        unreachable!()
    };
    assert_eq!(message.key.remote_jid, GROUP);
    assert_eq!(message.key.participant.as_deref(), Some(CONTACT));
    assert_eq!(text_of(message.message.as_ref().unwrap()), "hello group");
    let receipt = conn.wait_for("the group receipt", |n| n.tag == "receipt" && n.get_attr("id") == Some("G1")).await;
    assert_eq!(receipt.get_attr("participant"), Some(CONTACT));

    // The bot posts to the group: metadata, devices, its sender key to each device, the skmsg.
    let send = {
        let client = Arc::clone(&client);
        tokio::spawn(async move {
            let message = proto::Message {
                conversation: Some("answer to the group".into()),
                ..Default::default()
            };
            client.relay_message(GROUP, &message, RelayOptions { use_user_devices_cache: true, ..Default::default() }).await
        })
    };
    let metadata = conn.wait_iq("w:g2").await;
    assert_eq!(metadata.get_attr("to"), Some(GROUP));
    conn.send(Node::new("iq").attr("id", metadata.get_attr("id").unwrap()).attr("type", "result").children(vec![
        Node::new("group").attr("id", "120363000000000001").attr("subject", "Team").attr("addressing_mode", "pn")
            .attr("creation", "1700000000").attr("creator", CONTACT)
            .children(vec![
                Node::new("participant").attr("jid", CONTACT).attr("type", "admin"),
                Node::new("participant").attr("jid", "15550001111@s.whatsapp.net"),
            ]),
    ]));
    let usync = conn.wait_iq("usync").await;
    conn.send(Node::new("iq").attr("id", usync.get_attr("id").unwrap()).attr("type", "result").children(vec![
        Node::new("usync").children(vec![Node::new("list").children(vec![
            Node::new("user").attr("jid", CONTACT).children(vec![Node::new("devices").children(vec![
                Node::new("device-list").children(vec![Node::new("device").attr("id", "0")]),
            ])]),
            Node::new("user").attr("jid", "15550001111@s.whatsapp.net").children(vec![Node::new("devices").children(vec![
                Node::new("device-list").children(vec![Node::new("device").attr("id", "7").attr("key-index", "1")]),
            ])]),
        ])]),
    ]));
    let stanza = conn.wait_for("the group stanza", |n| n.tag == "message").await;
    send.await.unwrap().expect("sent");
    assert_eq!(stanza.get_attr("to"), Some(GROUP));
    assert_eq!(stanza.get_attr("addressing_mode"), Some("pn"));
    let participants = stanza.child("participants").expect("the sender key goes out");
    assert_eq!(participants.all_children().len(), 1, "only the contact's phone; this device is left out");
    let to = &participants.all_children()[0];
    assert_eq!(to.get_attr("jid"), Some(CONTACT));
    let enc = &to.all_children()[0];
    let plain = unpadded(&contact.decrypt("client", enc.get_attr("type").unwrap(), enc.content_bytes().unwrap()));
    let skdm = plain.sender_key_distribution_message.expect("a sender key distribution");
    assert_eq!(skdm.group_id.as_deref(), Some(GROUP));
    let mut our_key = process_distribution_message(None, skdm.axolotl_sender_key_distribution_message.as_deref().unwrap()).unwrap();
    let skmsg = stanza.all_children().iter().find(|c| c.tag == "enc").expect("the skmsg");
    assert_eq!(skmsg.get_attr("type"), Some("skmsg"));
    let text = unpadded(&decrypt_group_message(&mut our_key, skmsg.content_bytes().unwrap()).unwrap());
    assert_eq!(text_of(&text), "answer to the group");

    // The sender key is remembered: a second post sends no distribution.
    let send = {
        let client = Arc::clone(&client);
        tokio::spawn(async move {
            let message = proto::Message { conversation: Some("again".into()), ..Default::default() };
            client.relay_message(GROUP, &message, RelayOptions { use_user_devices_cache: true, ..Default::default() }).await
        })
    };
    let metadata = conn.wait_iq("w:g2").await;
    conn.send(Node::new("iq").attr("id", metadata.get_attr("id").unwrap()).attr("type", "result").children(vec![
        Node::new("group").attr("id", "120363000000000001").attr("subject", "Team").attr("addressing_mode", "pn")
            .children(vec![
                Node::new("participant").attr("jid", CONTACT),
                Node::new("participant").attr("jid", "15550001111@s.whatsapp.net"),
            ]),
    ]));
    // This device is the only one of its user, so that user is never cached (as in Baileys): asked again.
    let usync = conn.wait_iq("usync").await;
    conn.send(Node::new("iq").attr("id", usync.get_attr("id").unwrap()).attr("type", "result").children(vec![
        Node::new("usync").children(vec![Node::new("list").children(vec![
            Node::new("user").attr("jid", "15550001111@s.whatsapp.net").children(vec![Node::new("devices").children(vec![
                Node::new("device-list").children(vec![Node::new("device").attr("id", "7").attr("key-index", "1")]),
            ])]),
        ])]),
    ]));
    let stanza = conn.wait_for("the second group stanza", |n| n.tag == "message").await;
    send.await.unwrap().expect("sent");
    assert!(stanza.child("participants").is_none());
    let skmsg = stanza.child("enc").unwrap();
    let text = unpadded(&decrypt_group_message(&mut our_key, skmsg.content_bytes().unwrap()).unwrap());
    assert_eq!(text_of(&text), "again");
}

#[tokio::test]
async fn stream_conflict_is_connection_replaced() {
    let mut server = MockServer::start().await;
    let Linked { mut events, conn, _dir, .. } = link(&mut server).await;
    conn.send(Node::new("stream:error").children(vec![Node::new("conflict").attr("type", "replaced")]));
    let ClientEvent::Closed(why) = next_event(&mut events, "close", |e| matches!(e, ClientEvent::Closed(_))).await else {
        unreachable!()
    };
    assert_eq!(why.code, reason::CONNECTION_REPLACED);
}

#[tokio::test]
async fn a_bad_certificate_is_refused() {
    let mut server = MockServer::start().await;
    let dir = tempfile::tempdir().unwrap();
    let store = Arc::new(DeviceStore::open(&dir.path().join("s.db"), &[1u8; 32], system_clock()).unwrap());
    let repo = Arc::new(SignalRepository::new(Arc::clone(&store)));
    let mut config = config(&server);
    config.socket.cert_root = generate_key_pair().public;
    let dialer = WsDialer::local(server.address.clone());
    let result = Client::connect(&dialer, store, repo, config).await;
    let error = result.err().expect("the chain is not signed by this root");
    assert!(error.to_string().contains("signature"), "{error}");
    let _ = &mut server;
}
