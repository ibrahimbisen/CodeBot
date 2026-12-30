//! `whatsapp_inbound` and the chat state against the TypeScript: `tests/fixtures/app_events.json` was recorded from
//! the real `whatsAppInbound` and `WhatsAppChatState` (`tools/record-events.ts`, bun, no network). Each case is a
//! received message in the transport's journal form, the event the TypeScript made of it and what it changed in the
//! chat state; the cases run in order on one chat state, as the recording did, and the whole state is compared after
//! each.
use std::collections::HashMap;

use async_trait::async_trait;
use codebot_messaging::types::{HistoryFilter, MessageButton};
use codebot_whatsapp::app::chats::{MenuPost, WhatsAppChats};
use codebot_whatsapp::app::events::{whatsapp_inbound, InboundContext, InboundLookups, WhatsAppEvent};
use codebot_whatsapp::app::number::WhatsAppIdentity;
use codebot_whatsapp::app::senders::SenderRules;
use codebot_whatsapp::message::decode_journal;
use serde::Deserialize;
use serde_json::{json, Map, Value};

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Fixture {
    setup: Setup,
    cases: Vec<Case>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Setup {
    me: Me,
    now: i64,
    own_posts: Vec<String>,
    threads: HashMap<String, String>,
    lids: HashMap<String, String>,
    menus: Vec<Menu>,
    chats: Vec<String>,
    names: Vec<String>,
    files: Vec<String>,
}

#[derive(Deserialize)]
struct Me {
    number: String,
    lid: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Menu {
    message_id: String,
    chat_jid: String,
    thread_key: String,
    buttons: Vec<MessageButton>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Rules {
    own_number: bool,
    contacts: Vec<(String, String)>,
    groups: Vec<String>,
    read_only: Vec<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Case {
    name: String,
    journal: String,
    rules: Rules,
    history_only: bool,
    event: Value,
    state: Value,
}

struct Lookups<'a> {
    setup: &'a Setup,
}

#[async_trait]
impl InboundLookups for Lookups<'_> {
    fn is_own_post(&self, message_id: &str) -> bool {
        self.setup.own_posts.iter().any(|id| id == message_id)
    }

    fn thread_of(&self, message_id: &str) -> Option<String> {
        self.setup.threads.get(message_id).cloned()
    }

    async fn number_for_lid(&self, lid: &str) -> Option<String> {
        self.setup.lids.get(lid).cloned()
    }
}

/// The TypeScript `WhatsAppEvent` of a Rust event.
fn event_json(event: Option<WhatsAppEvent>) -> Value {
    match event {
        None => Value::Null,
        Some(WhatsAppEvent::Message { message, chat_jid, is_group }) => {
            json!({ "type": "message", "message": message, "chatJid": chat_jid, "isGroup": is_group })
        }
        Some(WhatsAppEvent::Action(action)) => json!({ "type": "action", "action": action }),
        Some(WhatsAppEvent::Pairing { chat_jid, sender_id, name }) => {
            json!({ "type": "pairing", "chatJid": chat_jid, "senderId": sender_id, "name": name })
        }
        Some(WhatsAppEvent::OtherCodeBot { chat_jid }) => json!({ "type": "otherCodeBot", "chatJid": chat_jid }),
    }
}

/// The chat state as the recorder reads it: recent messages per chat, key facts, names and remembered media.
fn state_json(chats: &WhatsAppChats, setup: &Setup, ids: &[String]) -> Value {
    let recent: Map<String, Value> = setup
        .chats
        .iter()
        .map(|chat| (chat.clone(), json!(chats.recent(chat, None, 500, &HistoryFilter::default()))))
        .collect();
    let keys: Map<String, Value> = ids
        .iter()
        .map(|id| {
            let facts = chats.key_of(id).map(|facts| {
                json!({ "fromMe": facts.from_me, "participant": facts.participant, "text": facts.text })
            });
            (id.clone(), facts.unwrap_or(Value::Null))
        })
        .collect();
    let names: Map<String, Value> = setup.names.iter().map(|user| (user.clone(), json!(chats.name(user)))).collect();
    let media: Vec<&String> = setup.files.iter().filter(|file| chats.media(file).is_some()).collect();
    json!({ "recent": recent, "keys": keys, "names": names, "media": media })
}

/// The recorded state after a case: the changes of the case on top of the state before it.
fn apply_changes(expected: &mut Value, changes: &Value) {
    for part in ["recent", "keys"] {
        let target = expected[part].as_object_mut().expect("an object");
        for (name, value) in changes[part].as_object().expect("an object") {
            target.insert(name.clone(), value.clone());
        }
    }
    expected["names"] = changes["names"].clone();
    expected["media"] = changes["media"].clone();
}

#[tokio::test]
async fn an_answer_that_quotes_another_message_does_not_answer_the_latest_menu() {
    let fixture: Fixture = serde_json::from_str(include_str!("fixtures/app_events.json")).expect("the fixture");
    let setup = &fixture.setup;
    let me = WhatsAppIdentity { number: setup.me.number.clone(), lid: setup.me.lid.clone() };
    let chats = WhatsAppChats::new();
    for menu in &setup.menus {
        let post = MenuPost { chat_jid: menu.chat_jid.clone(), thread_key: menu.thread_key.clone(), buttons: menu.buttons.clone() };
        chats.remember_menu(&menu.message_id, post);
    }
    let case = fixture.cases.iter().find(|case| case.name == "a decline quoting the menu").expect("the case");
    let mut message = decode_journal(&case.journal).expect("the journal entry decodes");
    let quote = message
        .message
        .as_mut()
        .and_then(|content| content.extended_text_message.as_mut())
        .and_then(|text| text.context_info.as_mut())
        .expect("the quote");
    quote.stanza_id = Some("ANOTHER".to_string());
    let rules = SenderRules {
        own_number: case.rules.own_number,
        contacts: case.rules.contacts.iter().cloned().collect(),
        groups: case.rules.groups.iter().cloned().collect(),
        read_only: case.rules.read_only.iter().cloned().collect(),
    };
    let context = InboundContext {
        me: &me,
        now: setup.now,
        rules: &rules,
        chats: &chats,
        lookups: &Lookups { setup },
        history_only: false,
    };
    let event = whatsapp_inbound(&message, &context).await;
    assert!(matches!(event, Some(WhatsAppEvent::Message { .. })));
}

#[tokio::test]
async fn inbound_messages_match_the_typescript() {
    let fixture: Fixture = serde_json::from_str(include_str!("fixtures/app_events.json")).expect("the fixture");
    let setup = &fixture.setup;
    assert!(fixture.cases.len() >= 40, "the recording has its cases");
    let me = WhatsAppIdentity { number: setup.me.number.clone(), lid: setup.me.lid.clone() };
    let chats = WhatsAppChats::new();
    for menu in &setup.menus {
        let post = MenuPost { chat_jid: menu.chat_jid.clone(), thread_key: menu.thread_key.clone(), buttons: menu.buttons.clone() };
        chats.remember_menu(&menu.message_id, post);
    }
    let lookups = Lookups { setup };
    let mut ids: Vec<String> = Vec::new();
    let mut expected = json!({ "recent": {}, "keys": {}, "names": {}, "media": [] });
    for case in &fixture.cases {
        let message = decode_journal(&case.journal).unwrap_or_else(|| panic!("{}: the journal entry decodes", case.name));
        let rules = SenderRules {
            own_number: case.rules.own_number,
            contacts: case.rules.contacts.iter().cloned().collect(),
            groups: case.rules.groups.iter().cloned().collect(),
            read_only: case.rules.read_only.iter().cloned().collect(),
        };
        let context = InboundContext {
            me: &me,
            now: setup.now,
            rules: &rules,
            chats: &chats,
            lookups: &lookups,
            history_only: case.history_only,
        };
        let event = event_json(whatsapp_inbound(&message, &context).await);
        assert_eq!(event, case.event, "event of `{}`", case.name);
        if !ids.contains(&message.key.id) {
            ids.push(message.key.id.clone());
        }
        apply_changes(&mut expected, &case.state);
        assert_eq!(state_json(&chats, setup, &ids), expected, "chat state after `{}`", case.name);
    }
}
