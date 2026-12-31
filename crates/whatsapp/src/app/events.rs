//! Port of `whatsapp-events.ts`: a received WhatsApp message becomes an inbound message, an approval, a pairing
//! request of an unknown sender, or a post of another CodeBot in the owner's own chat. Same order of checks and the
//! same side effects on the chat state as the TypeScript (the recorded fixtures in `tests/fixtures/app_events.json`
//! compare both).
use async_trait::async_trait;
use codebot_messaging::js::{iso_from_ms, is_js_space, js_trim, now_ms, prefix_utf16};
use codebot_messaging::types::{
    ActionBase, ButtonAction, Decision, InboundAction, InboundFile, InboundMessage, InboundQuote, MessageTarget,
};

use super::chats::{MessageKeyFacts, RecentMessage, WhatsAppChats};
use super::number::{user_jid, WhatsAppIdentity, WHATSAPP_DIRECT_THREAD};
use super::senders::{sender_decision, SenderDecision, SenderFacts, SenderRules};
use super::texts::is_other_codebot_post;
use crate::binary::jid::{
    is_jid_broadcast, is_jid_group, is_jid_newsletter, is_jid_status_broadcast, is_lid_user, is_pn_user, jid_decode,
    jid_normalized_user,
};
use crate::message::{normalize_message_content, MessageKey, WaMessage, STUB_CIPHERTEXT};
use crate::proto;
use crate::proto::message::protocol_message::Type as ProtocolType;
use crate::proto::message_association::AssociationType;

/// `APPEND_GRACE_MS`.
const APPEND_GRACE_MS: i64 = 60_000;
/// `HELD_MAX_AGE_MS`.
const HELD_MAX_AGE_MS: i64 = 20 * 60_000;
/// `MESSAGE_MAX_AGE_MS`.
const MESSAGE_MAX_AGE_MS: i64 = 24 * 60 * 60_000;
/// `CONTACT_LIMIT`.
const CONTACT_LIMIT: usize = 20;
/// `CONTACT_PHONE_LIMIT`.
const CONTACT_PHONE_LIMIT: usize = 5;
/// `CONTACT_FIELD_LIMIT` (UTF-16 units).
const CONTACT_FIELD_LIMIT: usize = 128;
/// The largest time `Date#toISOString` takes (ms).
const MAX_DATE_MS: i64 = 8_640_000_000_000_000;

/// What the inbound conversion asks of the connection (`WhatsAppInboundContext` callbacks).
#[async_trait]
pub trait InboundLookups: Send + Sync {
    /// `isOwnPost`: a message this connection sent.
    fn is_own_post(&self, message_id: &str) -> bool;
    /// `threadOf`: the conversation of a post (from the device store).
    fn thread_of(&self, message_id: &str) -> Option<String>;
    /// `numberForLid`: the phone number of a LID user (`None` when unknown).
    async fn number_for_lid(&self, lid: &str) -> Option<String>;
}

/// `WhatsAppInboundContext`.
pub struct InboundContext<'a> {
    pub me: &'a WhatsAppIdentity,
    pub now: i64,
    pub rules: &'a SenderRules,
    pub chats: &'a WhatsAppChats,
    pub lookups: &'a dyn InboundLookups,
    pub history_only: bool,
}

/// `WhatsAppEvent`. The message is boxed: it is much larger than the other events.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WhatsAppEvent {
    Message { message: Box<InboundMessage>, chat_jid: String, is_group: bool },
    Action(InboundAction),
    Pairing { chat_jid: String, sender_id: String, name: String },
    OtherCodeBot { chat_jid: String },
}

/// `WhatsAppUpsertWindow`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct UpsertWindow {
    pub opened_at: i64,
    pub synced: bool,
    pub now: i64,
}

/// `sentAt`: the send time in ms (0 without a time).
pub fn sent_at(message: &WaMessage) -> i64 {
    i64::try_from(message.timestamp).unwrap_or(i64::MAX).saturating_mul(1000)
}

/// `freshUpsert`: `append` is Baileys' `type: "append"`; every other upsert the session reports is `notify`.
pub fn fresh_upsert(append: bool, message: &WaMessage, window: UpsertWindow) -> bool {
    if !append {
        return true;
    }
    let sent = sent_at(message);
    sent >= window.opened_at - APPEND_GRACE_MS || (window.synced && sent >= window.now - HELD_MAX_AGE_MS)
}

/// `whatsAppDedupKey`.
pub fn whatsapp_dedup_key(message: &WaMessage) -> Option<String> {
    let chat = &message.key.remote_jid;
    let id = &message.key.id;
    (!chat.is_empty() && !id.is_empty()).then(|| format!("{}:{id}", jid_normalized_user(chat)))
}

/// `whatsAppThreadKey`.
pub fn whatsapp_thread_key(target: &MessageTarget) -> String {
    let reply = target.reply_thread_id.as_deref().unwrap_or(WHATSAPP_DIRECT_THREAD);
    reply.split(':').next().unwrap_or(WHATSAPP_DIRECT_THREAD).to_string()
}

/// `whatsAppQuoteId`.
pub fn whatsapp_quote_id(target: &MessageTarget) -> Option<String> {
    let reply = target.reply_thread_id.as_deref()?;
    let mut parts = reply.split(':');
    let thread_key = parts.next().unwrap_or("");
    let reply_to = parts.next().unwrap_or("");
    if !reply_to.is_empty() {
        return Some(reply_to.to_string());
    }
    (!thread_key.is_empty() && thread_key != WHATSAPP_DIRECT_THREAD).then(|| thread_key.to_string())
}

/// `userOf`: `jidDecode(jid)?.user ?? null` (an empty JID is `null`; the user may be empty).
fn user_of(jid: Option<&str>) -> Option<String> {
    let jid = jid.filter(|jid| !jid.is_empty())?;
    jid_decode(jid).map(|decoded| decoded.user)
}

/// `isMe`.
fn is_me(jid: &str, me: &WhatsAppIdentity) -> bool {
    match user_of(Some(jid)) {
        None => false,
        Some(user) => user == me.number || me.lid.as_deref().is_some_and(|lid| format!("{user}@lid") == lid),
    }
}

/// `numberOf`: the first phone-number JID, else the first LID with a known number.
async fn number_of(jids: [Option<&str>; 3], context: &InboundContext<'_>) -> Option<String> {
    for jid in jids.iter().flatten().filter(|jid| !jid.is_empty()) {
        if is_pn_user(jid) {
            return user_of(Some(&jid_normalized_user(jid)));
        }
    }
    for jid in jids.iter().flatten().filter(|jid| !jid.is_empty()) {
        if is_lid_user(jid)
            && let Some(number) = context.lookups.number_for_lid(&jid_normalized_user(jid)).await
            && !number.is_empty()
        {
            return Some(number);
        }
    }
    None
}

/// `isOwnChat`.
async fn is_own_chat(chat_jid: &str, alt: Option<&str>, context: &InboundContext<'_>) -> bool {
    if is_me(chat_jid, context.me) {
        return true;
    }
    if let Some(alt) = alt.filter(|alt| !alt.is_empty())
        && is_me(&jid_normalized_user(alt), context.me)
    {
        return true;
    }
    if is_lid_user(chat_jid) {
        return context.lookups.number_for_lid(chat_jid).await.as_deref() == Some(context.me.number.as_str());
    }
    false
}

/// The `/^(1|approve|yes)$/iu` and `/^(2|deny|no)$/iu` tests: ASCII case folding, plus the two characters whose
/// simple case folding is an ASCII letter (`ſ` → `s`, the Kelvin sign → `k`).
fn folded_eq(text: &str, word: &str) -> bool {
    let fold = |c: char| match c {
        '\u{17f}' => 's',
        '\u{212a}' => 'k',
        other => other.to_ascii_lowercase(),
    };
    text.chars().map(fold).eq(word.chars())
}

fn is_approve(text: &str) -> bool {
    ["1", "approve", "yes"].iter().any(|word| folded_eq(text, word))
}

fn is_decline(text: &str) -> bool {
    ["2", "deny", "no"].iter().any(|word| folded_eq(text, word))
}

/// `whatsAppInbound`.
pub async fn whatsapp_inbound(message: &WaMessage, context: &InboundContext<'_>) -> Option<WhatsAppEvent> {
    let key = &message.key;
    let raw_chat = key.remote_jid.as_str();
    let id = key.id.as_str();
    let raw_message = message.message.as_ref()?;
    if raw_chat.is_empty() || id.is_empty() {
        return None;
    }
    if message.stub_type == Some(STUB_CIPHERTEXT) {
        return None;
    }
    if is_jid_status_broadcast(raw_chat) || is_jid_newsletter(raw_chat) || is_jid_broadcast(raw_chat) {
        return None;
    }
    if key.from_me && context.lookups.is_own_post(id) {
        return None;
    }
    if context.now - sent_at(message) > MESSAGE_MAX_AGE_MS {
        return None;
    }
    let content = normalize_message_content(raw_message);
    if content.reaction_message.is_some() {
        return None;
    }
    let protocol = content.protocol_message.as_deref();
    if protocol.is_some_and(|protocol| !saved_change(protocol)) {
        return None;
    }

    let raw_chat_jid = jid_normalized_user(raw_chat);
    let is_group = is_jid_group(&raw_chat_jid);
    let author_jid: Option<String> = if is_group {
        key.participant.clone()
    } else if key.from_me {
        None
    } else {
        Some(raw_chat_jid.clone())
    };
    let author_number = if key.from_me {
        Some(context.me.number.clone())
    } else {
        number_of(
            [key.participant_alt.as_deref(), key.remote_jid_alt.as_deref(), author_jid.as_deref()],
            context,
        )
        .await
    };
    let is_self_chat = !is_group && is_own_chat(&raw_chat_jid, key.remote_jid_alt.as_deref(), context).await;
    let contact_number = if is_group || is_self_chat {
        None
    } else if key.from_me {
        number_of([key.remote_jid_alt.as_deref(), Some(raw_chat_jid.as_str()), None], context).await
    } else {
        author_number.clone()
    };
    let chat_jid = if is_group {
        raw_chat_jid.clone()
    } else if is_self_chat {
        user_jid(&context.me.number)
    } else {
        match contact_number.as_deref().filter(|number| !number.is_empty()) {
            Some(number) => user_jid(number),
            None => raw_chat_jid.clone(),
        }
    };
    let decision = sender_decision(
        context.rules,
        &SenderFacts {
            is_group,
            chat_jid: chat_jid.clone(),
            author_number: author_number.clone(),
            contact_number: contact_number.clone(),
            is_self_chat,
            from_me: key.from_me,
        },
    );
    if decision == SenderDecision::Ignore {
        return None;
    }
    let history_only = decision == SenderDecision::Save || context.history_only;
    let author_id = author_number
        .clone()
        .or_else(|| user_of(author_jid.as_deref()))
        .unwrap_or_else(|| context.me.number.clone());
    if let Some(protocol) = protocol {
        apply_change(protocol, &chat_jid, &author_id, context.chats);
        return None;
    }
    if let Some(first_copy) = first_copy_id(raw_message).filter(|id| !id.is_empty())
        && context.chats.key_of(&first_copy).is_some()
    {
        return None;
    }
    let push_name = message.push_name.as_deref().map(js_trim).filter(|name| !name.is_empty());
    let name = push_name
        .map(str::to_string)
        .or_else(|| author_number.clone().filter(|number| !number.is_empty()))
        .unwrap_or_else(|| "WhatsApp".to_string());
    if decision == SenderDecision::Pair {
        return match author_number.filter(|number| !number.is_empty()) {
            Some(sender_id) if !history_only => Some(WhatsAppEvent::Pairing { chat_jid, sender_id, name }),
            _ => None,
        };
    }

    context
        .chats
        .remember_name(&author_id, if key.from_me { None } else { message.push_name.as_deref() });
    let context_info = context_of(content);
    let quoted_id = context_info.and_then(|info| info.stanza_id.clone());
    let mentioned: Vec<String> = context_info
        .map(|info| info.mentioned_jid.iter().map(|jid| jid_normalized_user(jid)).collect())
        .unwrap_or_default();
    let names_me = mentioned.iter().any(|jid| is_me(jid, context.me));
    let replies_to_post = quoted_id.as_deref().is_some_and(|quoted| context.lookups.is_own_post(quoted));
    let replies_to_me = quoted_id.is_some()
        && (replies_to_post
            || context_info
                .and_then(|info| info.participant.as_deref())
                .filter(|participant| !participant.is_empty())
                .is_some_and(|participant| is_me(&jid_normalized_user(participant), context.me)));
    let text = text_of(content);
    if is_self_chat && is_other_codebot_post(&text) {
        return (!history_only).then_some(WhatsAppEvent::OtherCodeBot { chat_jid });
    }
    let files = files_of(content, &chat_jid, id);
    context.chats.remember_key(
        id,
        MessageKeyFacts {
            from_me: key.from_me,
            participant: key.participant.clone(),
            text: text.clone(),
        },
    );
    if let Some(first) = files.first() {
        context.chats.remember_media(&first.id, message.clone());
    }

    let quoted_thread = quoted_id
        .as_deref()
        .filter(|quoted| !quoted.is_empty())
        .and_then(|quoted| context.lookups.thread_of(quoted));
    let thread_key = if !is_group {
        WHATSAPP_DIRECT_THREAD.to_string()
    } else {
        quoted_thread.clone().unwrap_or_else(|| id.to_string())
    };
    let target = MessageTarget {
        platform_channel_id: chat_jid.clone(),
        reply_thread_id: if is_group {
            Some(format!("{thread_key}:{id}"))
        } else if is_self_chat {
            Some(format!("{WHATSAPP_DIRECT_THREAD}:{id}"))
        } else {
            None
        },
    };

    let trimmed = js_trim(&text);
    let approve = is_approve(trimmed);
    if !history_only && (approve || is_decline(trimmed)) && files.is_empty() {
        let menu = match quoted_id.as_deref().filter(|quoted| !quoted.is_empty()) {
            Some(quoted) => context.chats.menu(quoted).map(|menu| (quoted.to_string(), menu)),
            None => context.chats.latest_menu(&chat_jid, &thread_key),
        };
        let wanted = if approve { ButtonAction::Accept } else { ButtonAction::Decline };
        if let Some((message_id, menu)) = menu
            && let Some(button) = menu.buttons.iter().find(|button| button.action == wanted)
        {
            return Some(WhatsAppEvent::Action(InboundAction::Approval {
                decision: if approve { Decision::Accept } else { Decision::Decline },
                base: ActionBase {
                    token: button.token.clone(),
                    actor_id: author_id,
                    target,
                    platform_message_id: message_id,
                    reply_handle: None,
                },
            }));
        }
    }

    let addressed = !is_group || names_me;
    // `isoTime` throws for a time `Date` cannot show; the TypeScript transport then drops the message.
    let sent_iso = iso_time(message)?;
    let remembered = RecentMessage {
        id: id.to_string(),
        chat_jid: chat_jid.clone(),
        thread_key: thread_key.clone(),
        author_id: author_id.clone(),
        author_name: name,
        text: if text.is_empty() {
            files.iter().map(|file| file.name.as_str()).collect::<Vec<_>>().join(", ")
        } else {
            text.clone()
        },
        sent_at: sent_iso,
        files: (!files.is_empty()).then(|| files.clone()),
    };
    let quoted_thread_set = quoted_thread.as_deref().is_some_and(|thread| !thread.is_empty());
    if history_only || (is_group && !addressed && !quoted_thread_set) {
        context.chats.remember_message(remembered);
        return None;
    }
    let reply_to = match (quoted_id.as_deref(), context_info) {
        (Some(quoted), Some(info)) if !quoted.is_empty() && info.quoted_message.is_some() && !replies_to_me => {
            quote_of(info, raw_chat, &chat_jid, quoted, is_group, context)
        }
        _ => None,
    };
    let inbound = InboundMessage {
        dedup_key: format!("{chat_jid}:{id}"),
        platform_channel_id: chat_jid.clone(),
        thread_key,
        target,
        platform_message_id: id.to_string(),
        is_direct: !is_group,
        requires_link: is_group && !names_me && !replies_to_post,
        author_id,
        text: with_mentions(&text, &mentioned, context.me),
        mentioned_user_ids: mentioned
            .iter()
            .filter(|jid| !is_me(jid, context.me))
            .filter_map(|jid| user_of(Some(jid)))
            .collect(),
        files,
        author_role_ids: None,
        reply_to,
    };
    context.chats.remember_message(remembered);
    Some(WhatsAppEvent::Message { message: Box::new(inbound), chat_jid, is_group })
}

/// `isoTime`: the send time, or now without one.
fn iso_time(message: &WaMessage) -> Option<String> {
    let sent = sent_at(message);
    let at = if sent == 0 { now_ms() } else { sent };
    (at.abs() <= MAX_DATE_MS).then(|| iso_from_ms(at))
}

/// `SECOND_UPLOADS`.
fn is_second_upload(kind: i32) -> bool {
    [
        AssociationType::HdImageDualUpload as i32,
        AssociationType::HdVideoDualUpload as i32,
        AssociationType::HevcVideoDualUpload as i32,
    ]
    .contains(&kind)
}

/// `firstCopyId`: the id of the first copy of an HD second upload.
fn first_copy_id(message: &proto::Message) -> Option<String> {
    let mut current = Some(message);
    let mut depth = 0;
    while let Some(message) = current {
        if depth >= 4 {
            break;
        }
        let association = message
            .message_context_info
            .as_ref()
            .and_then(|info| info.message_association.as_ref());
        if let Some(kind) = association.and_then(|association| association.association_type)
            && is_second_upload(kind)
        {
            return association.and_then(|association| association.parent_message_key.as_ref()?.id.clone());
        }
        current = message
            .ephemeral_message
            .as_ref()
            .and_then(|future| future.message.as_deref())
            .or_else(|| {
                message
                    .associated_child_message
                    .as_ref()
                    .and_then(|future| future.message.as_deref())
            });
        depth += 1;
    }
    None
}

/// `savedChange`: a delete or an edit (the changes the history keeps).
fn saved_change(protocol: &proto::message::ProtocolMessage) -> bool {
    protocol.r#type == Some(ProtocolType::Revoke as i32) || protocol.r#type == Some(ProtocolType::MessageEdit as i32)
}

/// `applyChange`.
fn apply_change(protocol: &proto::message::ProtocolMessage, chat_jid: &str, author_id: &str, chats: &WhatsAppChats) {
    let Some(message_id) = protocol.key.as_ref().and_then(|key| key.id.as_deref()).filter(|id| !id.is_empty())
    else {
        return;
    };
    if protocol.r#type == Some(ProtocolType::Revoke as i32) {
        chats.forget_message(chat_jid, message_id, author_id);
        return;
    }
    let text = protocol
        .edited_message
        .as_deref()
        .map(|edited| text_of(normalize_message_content(edited)))
        .unwrap_or_default();
    if !text.is_empty() {
        chats.edit_message(chat_jid, message_id, author_id, &text);
    }
}

/// `contextOf`.
fn context_of(content: &proto::Message) -> Option<&proto::ContextInfo> {
    content
        .extended_text_message
        .as_ref()
        .and_then(|m| m.context_info.as_deref())
        .or_else(|| content.image_message.as_ref().and_then(|m| m.context_info.as_deref()))
        .or_else(|| content.video_message.as_ref().and_then(|m| m.context_info.as_deref()))
        .or_else(|| content.document_message.as_ref().and_then(|m| m.context_info.as_deref()))
        .or_else(|| content.audio_message.as_ref().and_then(|m| m.context_info.as_deref()))
        .or_else(|| content.contact_message.as_ref().and_then(|m| m.context_info.as_deref()))
        .or_else(|| content.contacts_array_message.as_ref().and_then(|m| m.context_info.as_deref()))
}

/// `textOf`: the first text the message has (`??`: an empty text stops the search), trimmed.
pub fn text_of(content: &proto::Message) -> String {
    let text = content
        .conversation
        .clone()
        .or_else(|| content.extended_text_message.as_ref().and_then(|m| m.text.clone()))
        .or_else(|| content.image_message.as_ref().and_then(|m| m.caption.clone()))
        .or_else(|| content.video_message.as_ref().and_then(|m| m.caption.clone()))
        .or_else(|| content.document_message.as_ref().and_then(|m| m.caption.clone()))
        .unwrap_or_else(|| contacts_text(content));
    js_trim(&text).to_string()
}

/// `contactsText`.
fn contacts_text(content: &proto::Message) -> String {
    let contacts: Vec<&proto::message::ContactMessage> = match content.contact_message.as_deref() {
        Some(contact) => vec![contact],
        None => content
            .contacts_array_message
            .as_ref()
            .map(|array| array.contacts.iter().collect())
            .unwrap_or_default(),
    };
    contacts.into_iter().take(CONTACT_LIMIT).map(contact_line).collect::<Vec<_>>().join("\n")
}

/// `contactLine`.
fn contact_line(contact: &proto::message::ContactMessage) -> String {
    let (card_name, phones) = vcard_fields(contact.vcard.as_deref());
    let display = contact_value(contact.display_name.as_deref().unwrap_or(""));
    let name = if display.is_empty() { card_name } else { display };
    let phones = phones.join(", ");
    let details: Vec<&str> = [name.as_str(), phones.as_str()].into_iter().filter(|part| !part.is_empty()).collect();
    if details.is_empty() {
        "[Contact]".to_string()
    } else {
        format!("[Contact: {}]", details.join(" "))
    }
}

/// `vcardFields`: the name (`FN`, else `N`) and up to five phone numbers of a vCard.
fn vcard_fields(vcard: Option<&str>) -> (String, Vec<String>) {
    let unfolded = unfold_vcard(vcard.unwrap_or(""));
    let mut full_name = String::new();
    let mut structured_name = String::new();
    let mut phones: Vec<String> = Vec::new();
    for line in split_lines(&unfolded) {
        let Some(colon) = line.find(':') else { continue };
        let property = line[..colon].split(';').next().unwrap_or("");
        let key = js_trim(property.rsplit('.').next().unwrap_or("")).to_uppercase();
        let value = contact_value(&line[colon + 1..]);
        if value.is_empty() {
            continue;
        }
        match key.as_str() {
            "FN" => {
                if full_name.is_empty() {
                    full_name = value;
                }
            }
            "N" => {
                if structured_name.is_empty() {
                    structured_name = contact_value(&value.replace(';', " "));
                }
            }
            "TEL" if phones.len() < CONTACT_PHONE_LIMIT => {
                phones.push(js_trim(strip_tel(&value)).to_string());
            }
            _ => {}
        }
    }
    let name = if full_name.is_empty() { structured_name } else { full_name };
    (name, phones.into_iter().filter(|phone| !phone.is_empty()).collect())
}

/// `.replace(/\r?\n[ \t]/gu, "")`: joins folded vCard lines.
fn unfold_vcard(text: &str) -> String {
    let chars: Vec<char> = text.chars().collect();
    let mut out = String::with_capacity(text.len());
    let mut index = 0;
    while index < chars.len() {
        let crlf = chars[index] == '\r' && chars.get(index + 1) == Some(&'\n');
        let newline_at = if crlf { index + 1 } else { index };
        if chars[newline_at] == '\n' && matches!(chars.get(newline_at + 1), Some(' ') | Some('\t')) {
            index = newline_at + 2;
            continue;
        }
        out.push(chars[index]);
        index += 1;
    }
    out
}

/// `.split(/\r?\n/u)`.
fn split_lines(text: &str) -> Vec<&str> {
    text.split('\n').map(|line| line.strip_suffix('\r').unwrap_or(line)).collect()
}

/// `.replace(/^tel:/iu, "")`.
fn strip_tel(value: &str) -> &str {
    match value.get(..4) {
        Some(prefix) if prefix.eq_ignore_ascii_case("tel:") => &value[4..],
        _ => value,
    }
}

/// `contactValue`: vCard escapes undone, white space collapsed, trimmed, at most 128 UTF-16 units.
fn contact_value(value: &str) -> String {
    // `.replace(/\\n/giu, " ")`
    let mut step = String::with_capacity(value.len());
    let mut chars = value.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\\' && matches!(chars.peek(), Some('n') | Some('N')) {
            chars.next();
            step.push(' ');
        } else {
            step.push(c);
        }
    }
    // `.replace(/\\([,;\\])/gu, "$1")`
    let mut unescaped = String::with_capacity(step.len());
    let mut chars = step.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\\'
            && let Some(&next) = chars.peek()
            && matches!(next, ',' | ';' | '\\')
        {
            chars.next();
            unescaped.push(next);
        } else {
            unescaped.push(c);
        }
    }
    // `.replace(/\s+/gu, " ")`
    let mut collapsed = String::with_capacity(unescaped.len());
    let mut in_space = false;
    for c in unescaped.chars() {
        if is_js_space(c) {
            if !in_space {
                collapsed.push(' ');
            }
            in_space = true;
        } else {
            collapsed.push(c);
            in_space = false;
        }
    }
    prefix_utf16(js_trim(&collapsed), CONTACT_FIELD_LIMIT)
}

/// `filesOf`: the file of a media message (its id is `chat|message`).
pub fn files_of(content: &proto::Message, chat_jid: &str, message_id: &str) -> Vec<InboundFile> {
    let id = format!("{chat_jid}|{message_id}");
    let file = |name: String, mime_type: String, size: Option<u64>| InboundFile {
        id: id.clone(),
        name,
        mime_type,
        size: size.unwrap_or(0),
        url: id.clone(),
        path: None,
    };
    if let Some(image) = content.image_message.as_deref() {
        return vec![file(
            format!("image-{message_id}.{}", extension(image.mimetype.as_deref(), "jpg")),
            image.mimetype.clone().unwrap_or_else(|| "image/jpeg".into()),
            image.file_length,
        )];
    }
    if let Some(video) = content.video_message.as_deref() {
        return vec![file(
            format!("video-{message_id}.{}", extension(video.mimetype.as_deref(), "mp4")),
            video.mimetype.clone().unwrap_or_else(|| "video/mp4".into()),
            video.file_length,
        )];
    }
    if let Some(audio) = content.audio_message.as_deref() {
        let kind = if audio.ptt.unwrap_or(false) { "voice" } else { "audio" };
        return vec![file(
            format!("{kind}-{message_id}.{}", extension(audio.mimetype.as_deref(), "ogg")),
            audio.mimetype.clone().unwrap_or_else(|| "audio/ogg".into()),
            audio.file_length,
        )];
    }
    if let Some(document) = content.document_message.as_deref() {
        let name = document
            .file_name
            .as_deref()
            .map(js_trim)
            .filter(|name| !name.is_empty())
            .map(str::to_string)
            .unwrap_or_else(|| format!("file-{message_id}"));
        return vec![file(
            name,
            document.mimetype.clone().unwrap_or_else(|| "application/octet-stream".into()),
            document.file_length,
        )];
    }
    Vec::new()
}

/// `extension`: the MIME subtype when it looks like a file extension (`jpeg` as `jpg`).
fn extension(mime_type: Option<&str>, fallback: &str) -> String {
    let subtype = mime_type
        .and_then(|mime| mime.split(';').next())
        .and_then(|essence| essence.split('/').nth(1))
        .map(js_trim)
        .unwrap_or("");
    let valid = (1..=12).contains(&subtype.chars().count())
        && subtype
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, '.' | '+' | '-'));
    if valid { subtype.replacen("jpeg", "jpg", 1) } else { fallback.to_string() }
}

/// `quoteOf`: the quoted message of a reply, with its files (the media is remembered for a later download).
fn quote_of(
    info: &proto::ContextInfo,
    raw_chat: &str,
    chat_jid: &str,
    quoted_id: &str,
    is_group: bool,
    context: &InboundContext<'_>,
) -> Option<InboundQuote> {
    let quoted_message = info.quoted_message.as_deref()?;
    let quoted = normalize_message_content(quoted_message);
    let participant = info.participant.as_deref().filter(|participant| !participant.is_empty());
    let author = participant.and_then(|participant| user_of(Some(&jid_normalized_user(participant))));
    let stored = context.chats.media(&format!("{chat_jid}|{quoted_id}"));
    let stored_content = stored.as_ref().and_then(|stored| stored.message.as_ref()).map(normalize_message_content);
    let files = files_of(stored_content.unwrap_or(quoted), chat_jid, quoted_id);
    if let Some(first) = files.first()
        && stored.is_none()
    {
        context.chats.remember_media(
            &first.id,
            WaMessage {
                key: MessageKey {
                    remote_jid: raw_chat.to_string(),
                    id: quoted_id.to_string(),
                    from_me: false,
                    participant: if is_group { participant.map(str::to_string) } else { None },
                    ..Default::default()
                },
                message: Some(quoted_message.clone()),
                ..Default::default()
            },
        );
    }
    let names = if files.is_empty() {
        String::new()
    } else {
        format!(
            "(Attached files: {})",
            files.iter().map(|file| file.name.as_str()).collect::<Vec<_>>().join(", ")
        )
    };
    let author_name = match author.as_deref() {
        Some("") => String::new(),
        Some(author) => context.chats.name(author).unwrap_or_else(|| author.to_string()),
        None => "WhatsApp".to_string(),
    };
    let quoted_text = text_of(quoted);
    let text = [quoted_text.as_str(), names.as_str()]
        .into_iter()
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join("\n");
    Some(InboundQuote {
        author_name,
        text,
        mentioned_user_ids: Vec::new(),
        sent_at: iso_from_ms(context.now),
        message_id: Some(quoted_id.to_string()),
        files: Some(files),
    })
}

/// `withMentions`: the own mention is taken out, other mentions stay; runs of white space become one space.
fn with_mentions(text: &str, mentioned: &[String], me: &WhatsAppIdentity) -> String {
    let mut result = text.to_string();
    for jid in mentioned {
        let Some(user) = user_of(Some(jid)).filter(|user| !user.is_empty()) else { continue };
        let mention = format!("@{user}");
        let replacement = if is_me(jid, me) { String::new() } else { mention.clone() };
        result = result.replace(&mention, &replacement);
    }
    js_trim(&collapse_space_runs(&result)).to_string()
}

/// `.replace(/\s{2,}/gu, " ")`: a run of two or more white space characters becomes one space; one stays as it is.
fn collapse_space_runs(text: &str) -> String {
    let chars: Vec<char> = text.chars().collect();
    let mut out = String::with_capacity(text.len());
    let mut index = 0;
    while index < chars.len() {
        if is_js_space(chars[index]) {
            let start = index;
            while index < chars.len() && is_js_space(chars[index]) {
                index += 1;
            }
            if index - start >= 2 {
                out.push(' ');
            } else {
                out.push(chars[start]);
            }
            continue;
        }
        out.push(chars[index]);
        index += 1;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn thread_and_quote_ids() {
        let target = |reply: Option<&str>| MessageTarget {
            platform_channel_id: "g@g.us".into(),
            reply_thread_id: reply.map(str::to_string),
        };
        assert_eq!(whatsapp_thread_key(&target(None)), "dm");
        assert_eq!(whatsapp_thread_key(&target(Some("T1:M2"))), "T1");
        assert_eq!(whatsapp_quote_id(&target(None)), None);
        assert_eq!(whatsapp_quote_id(&target(Some("T1:M2"))).as_deref(), Some("M2"));
        assert_eq!(whatsapp_quote_id(&target(Some("T1"))).as_deref(), Some("T1"));
        assert_eq!(whatsapp_quote_id(&target(Some("dm"))), None);
        assert_eq!(whatsapp_quote_id(&target(Some(""))), None);
    }

    #[test]
    fn approval_words_fold_like_javascript() {
        assert!(is_approve("YES") && is_approve("Approve") && is_approve("1") && is_approve("ye\u{17f}"));
        assert!(is_decline("No") && is_decline("DENY") && is_decline("2"));
        assert!(!is_approve("yes!") && !is_decline("nope"));
    }

    #[test]
    fn contact_cards() {
        let card = "BEGIN:VCARD\r\nVERSION:3.0\r\nN:Doe;Jane;;;\r\nFN:Jane\r\n  Doe\r\nitem1.TEL;waid=1555:+1 555\r\nTEL:tel:+44 20\r\nEND:VCARD";
        let (name, phones) = vcard_fields(Some(card));
        assert_eq!(name, "Jane Doe");
        assert_eq!(phones, ["+1 555", "+44 20"]);
        assert_eq!(contact_value("a\\nb\\,c\\\\d   e "), "a b,c\\d e");
        assert_eq!(extension(Some("image/jpeg; q=1"), "x"), "jpg");
        assert_eq!(extension(Some("audio/ogg; codecs=opus"), "x"), "ogg");
        assert_eq!(extension(Some("application/vnd.openxmlformats"), "bin"), "bin");
        assert_eq!(extension(None, "mp4"), "mp4");
    }

    #[test]
    fn mention_text() {
        let me = WhatsAppIdentity { number: "111".into(), lid: Some("999@lid".into()) };
        let mentioned = vec!["111@s.whatsapp.net".to_string(), "222@s.whatsapp.net".to_string()];
        assert_eq!(with_mentions("@111  hi @222\nthere", &mentioned, &me), "hi @222\nthere");
        assert_eq!(with_mentions("@999 hi", &["999@lid".to_string()], &me), "hi");
    }
}
