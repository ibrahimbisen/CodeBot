use super::invites::{self, clean_email, field, make_private, now_iso, write_file};
use super::people::{self, Access};
use super::store::store;
use crate::error::{AgentError, AgentResult};
use crate::host::AgentHost;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

const FILE: &str = "codebot-chat-guest-invites-v1.json";
const INVITE_LIMIT: usize = 49;
const RETRY: Duration = Duration::from_secs(15);
const GUESTS_EVENT: &str = "chat-guests";

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Pending {
    channel_id: String,
    invite_id: String,
    email: String,
    expires_at: String,
    show_earlier: bool,
    invited_by: Value,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Promotion {
    channel_id: String,
    member_id: String,
    email: String,
    invite_id: String,
    by: Value,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
struct Book {
    invites: Vec<Pending>,
    promotions: Vec<Promotion>,
}

#[derive(Default)]
pub struct GuestState {
    turn: tokio::sync::Mutex<()>,
    retrying: AtomicBool,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Action {
    List,
    Invite { email: String, show_earlier: bool },
    Cancel { invite_id: String },
    SetAgents { may_ask: bool },
    Remove { member_id: String },
    MakeMember { member_id: String },
}

impl Action {
    pub fn wire(&self, channel_id: &str) -> Value {
        match self {
            Action::List => json!({ "channelId": channel_id, "action": "list" }),
            Action::Invite { email, show_earlier } => json!({ "channelId": channel_id, "action": "invite", "email": email, "showEarlier": show_earlier }),
            Action::Cancel { invite_id } => json!({ "channelId": channel_id, "action": "cancel", "inviteId": invite_id }),
            Action::SetAgents { may_ask } => json!({ "channelId": channel_id, "action": "set-agents", "mayAskAgents": may_ask }),
            Action::Remove { member_id } => json!({ "channelId": channel_id, "action": "remove", "memberId": member_id }),
            Action::MakeMember { member_id } => json!({ "channelId": channel_id, "action": "make-member", "memberId": member_id }),
        }
    }
}

pub fn parse(value: &Value) -> AgentResult<(String, Action)> {
    let invalid = || AgentError::invalid("Provide a valid chat guest request.");
    let object = value.as_object().ok_or_else(invalid)?;
    let id = |key: &str| object.get(key).filter(|value| super::contract::is_identifier(Some(value))).and_then(Value::as_str).map(str::to_string);
    let channel_id = id("channelId").ok_or_else(invalid)?;
    let action = match object.get("action").and_then(Value::as_str) {
        Some("list") => Action::List,
        Some("invite") => Action::Invite {
            email: object.get("email").and_then(Value::as_str).and_then(clean_email).ok_or_else(|| AgentError::text("error.chat.inviteEmail"))?,
            show_earlier: match object.get("showEarlier") {
                None => false,
                Some(Value::Bool(show)) => *show,
                Some(_) => return Err(invalid()),
            },
        },
        Some("cancel") => Action::Cancel { invite_id: id("inviteId").ok_or_else(invalid)? },
        Some("set-agents") => Action::SetAgents { may_ask: object.get("mayAskAgents").and_then(Value::as_bool).ok_or_else(invalid)? },
        Some("remove") => Action::Remove { member_id: id("memberId").ok_or_else(invalid)? },
        Some("make-member") => Action::MakeMember { member_id: id("memberId").ok_or_else(invalid)? },
        _ => return Err(invalid()),
    };
    Ok((channel_id, action))
}

fn path(host: &AgentHost) -> PathBuf {
    host.user_data().join(FILE)
}

fn read(host: &AgentHost) -> AgentResult<Book> {
    let failed = |error: String| AgentError::new(format!("The invitations of chat guests did not load: {error}"));
    match std::fs::read(path(host)) {
        Ok(bytes) => serde_json::from_slice(&bytes).map_err(|error| failed(error.to_string())),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(Book::default()),
        Err(error) => Err(failed(error.to_string())),
    }
}

fn write(host: &AgentHost, book: &Book) -> AgentResult<()> {
    write_file(&path(host), book)
}

fn service(error: codebot_app_services::ServiceError) -> AgentError {
    AgentError::new(error.message)
}

fn not_found() -> AgentError {
    AgentError::text("error.chat.guestNotFound")
}

async fn stored(host: &Arc<AgentHost>, channel_id: &str) -> AgentResult<Option<Value>> {
    let id = channel_id.to_string();
    host.run(move |host| async move {
        let channels = store(&host);
        if channels.exists(&id)? { channels.channel(&id).map(Some) } else { Ok(None) }
    })
    .await?
}

async fn is_owner(host: &Arc<AgentHost>, actor_id: &str) -> bool {
    let service = host.services().host();
    !service.channel_person_is_remote(actor_id) || service.team_owner_member_id().await.as_deref() == Some(actor_id)
}

struct Viewer {
    id: String,
    admin: bool,
    owner: bool,
}

async fn viewer(host: &Arc<AgentHost>, actor: &Value) -> Viewer {
    let id = field(actor, "id").to_string();
    let admin = host.services().host().person_can_administer(&id);
    let owner = admin && is_owner(host, &id).await;
    Viewer { id, admin, owner }
}

async fn answer(host: &Arc<AgentHost>, viewer: &Viewer, channel_id: &str, link: Option<(&str, &str)>) -> AgentResult<Value> {
    let service = host.services().host();
    let channel = stored(host, channel_id).await?.ok_or_else(|| AgentError::text("error.backend.channelNotFound"))?;
    let mut listed = Vec::new();
    if viewer.admin {
        let now = now_iso();
        for pending in read(host)?.invites.iter().filter(|pending| pending.channel_id == channel_id) {
            let mut value = json!({
                "inviteId": pending.invite_id,
                "email": pending.email,
                "expiresAt": pending.expires_at,
                "expired": pending.expires_at.as_str() <= now.as_str(),
                "showEarlier": pending.show_earlier,
            });
            if let Some((_, url)) = link.filter(|(id, _)| *id == pending.invite_id) {
                value["inviteUrl"] = json!(url);
            }
            listed.push(value);
        }
        listed.extend(invites::listed(host, channel_id).await?);
    }
    let guests: Vec<Value> = service
        .chat_guests(Some(channel_id), false)
        .await
        .into_iter()
        .filter(|guest| people::is_person(&channel, field(guest, "memberId")))
        .map(|guest| {
            let mut shown = json!({ "memberId": guest["memberId"], "name": guest["name"], "avatarUrl": guest["avatarUrl"] });
            if viewer.admin {
                shown["email"] = guest["email"].clone();
            }
            shown
        })
        .collect();
    Ok(json!({
        "invites": listed,
        "guests": guests,
        "mayAskAgents": service.chat_guests_may_ask_agents(channel_id),
        "canManage": viewer.admin,
        "canSetAgents": viewer.owner,
    }))
}

pub async fn act(host: &Arc<AgentHost>, actor: Value, channel_id: &str, action: Action) -> AgentResult<Value> {
    let viewer = viewer(host, &actor).await;
    if !viewer.admin && action != Action::List {
        return Err(AgentError::text("error.chat.inviteManage"));
    }
    let channel = stored(host, channel_id).await?;
    let reads = channel.as_ref().is_some_and(|channel| people::access(channel, &viewer.id) != Access::Denied);
    match action {
        Action::Remove { .. } | Action::MakeMember { .. } => {}
        _ if !reads => return Err(AgentError::text("error.backend.channelNotFound")),
        _ => {}
    }
    match action {
        Action::List => {
            if host.services().host().chat_guests_available() {
                sweep(host, true).await;
            }
            answer(host, &viewer, channel_id, None).await
        }
        Action::Cancel { invite_id } => {
            cancel(host, &actor, channel_id, &invite_id).await?;
            answer(host, &viewer, channel_id, None).await
        }
        Action::Invite { email, show_earlier } => invite(host, actor, &viewer, channel_id, &email, show_earlier).await,
        Action::SetAgents { may_ask } => {
            if !viewer.owner {
                return Err(AgentError::text("error.chat.guestAgentsOwner"));
            }
            host.services().host().set_chat_guests_may_ask_agents(channel_id, may_ask).map_err(service)?;
            announce(host, channel_id).await;
            answer(host, &viewer, channel_id, None).await
        }
        Action::Remove { member_id } => {
            find_guest(host, channel_id, &member_id).await?;
            let (id, member) = (channel_id.to_string(), member_id.clone());
            let remover = actor.clone();
            host.run(move |host| async move { people::drop_person(&host, remover, &id, &member).await }).await??;
            left(host, channel_id, &[member_id]).await?;
            managed_answer(host, &viewer, channel_id, reads, None).await
        }
        Action::MakeMember { member_id } => {
            let url = make_member(host, actor, channel_id, &member_id).await?;
            managed_answer(host, &viewer, channel_id, reads, url).await
        }
    }
}

async fn managed_answer(host: &Arc<AgentHost>, viewer: &Viewer, channel_id: &str, reads: bool, url: Option<String>) -> AgentResult<Value> {
    let mut value = if reads {
        answer(host, viewer, channel_id, None).await?
    } else {
        json!({ "invites": [], "guests": [], "mayAskAgents": false, "canManage": viewer.admin, "canSetAgents": false })
    };
    if let Some(url) = url {
        value["memberInviteUrl"] = json!(url);
    }
    Ok(value)
}

async fn announce(host: &Arc<AgentHost>, channel_id: &str) {
    let id = channel_id.to_string();
    let announced = host.run(move |host| async move { host.emit(json!({ "type": "channel-people-changed", "channelId": id })) }).await;
    if let Err(error) = announced {
        tracing::warn!(error = %error.message, "The people of a chat did not hear a change.");
    }
}

async fn find_guest(host: &Arc<AgentHost>, channel_id: &str, member_id: &str) -> AgentResult<Value> {
    host.services()
        .host()
        .chat_guests(Some(channel_id), false)
        .await
        .into_iter()
        .find(|guest| field(guest, "memberId") == member_id)
        .ok_or_else(not_found)
}

async fn member_with_email(host: &Arc<AgentHost>, email: &str) -> Option<String> {
    invites::member_with_email(host, email).await
}

async fn own_email(host: &Arc<AgentHost>) -> Option<String> {
    let user = host.services().account().get_signed_in_user().await.ok()?;
    user.get("email").and_then(Value::as_str).map(str::to_lowercase)
}

async fn invite(host: &Arc<AgentHost>, actor: Value, viewer: &Viewer, channel_id: &str, email: &str, show_earlier: bool) -> AgentResult<Value> {
    let services = host.services().host();
    if !services.chat_guests_available() {
        return Err(AgentError::text("error.chat.guestUnavailable"));
    }
    if own_email(host).await.as_deref() == Some(email) {
        return Err(AgentError::text("error.chat.guestSelf"));
    }
    let state = &host.channels().guests;
    let turn = state.turn.lock().await;
    let channel = stored(host, channel_id).await?.ok_or_else(|| AgentError::text("error.backend.channelNotFound"))?;
    if channel["archived"] == true {
        return Err(AgentError::text("error.backend.channelArchived"));
    }
    if let Some(member) = member_with_email(host, email).await {
        if people::is_person(&channel, &member) {
            return Err(AgentError::text("error.chat.guestInChat"));
        }
        make_private(host, &actor, channel_id).await?;
        if !add_person(host, &actor, channel_id, &member, show_earlier).await? {
            return Err(AgentError::text("error.chat.agentsBusy"));
        }
        drop(turn);
        let mut value = answer(host, viewer, channel_id, None).await?;
        value["addedMemberId"] = json!(member);
        return Ok(value);
    }
    let guests = services.chat_guests(Some(channel_id), false).await;
    if guests.iter().any(|guest| field(guest, "email").eq_ignore_ascii_case(email) && people::is_person(&channel, field(guest, "memberId"))) {
        return Err(AgentError::text("error.chat.guestInChat"));
    }
    let mut book = read(host)?;
    if book.invites.iter().filter(|pending| pending.channel_id == channel_id && pending.email != email).count() >= INVITE_LIMIT {
        return Err(AgentError::text("error.chat.inviteLimit"));
    }
    let made = services.chat_guest_invite(channel_id, field(&channel, "name"), email).await.map_err(service)?;
    if let Err(error) = make_private(host, &actor, channel_id).await {
        let _ = services.chat_guest_revoke_invite(channel_id, field(&made, "id")).await;
        return Err(error);
    }
    let pending = Pending {
        channel_id: channel_id.to_string(),
        invite_id: field(&made, "id").to_string(),
        email: email.to_string(),
        expires_at: field(&made, "expiresAt").to_string(),
        show_earlier,
        invited_by: actor.clone(),
    };
    let replaces = |old: &Pending| old.channel_id == channel_id && old.email == email;
    let replaced: Vec<String> = book.invites.iter().filter(|old| replaces(old)).map(|old| old.invite_id.clone()).collect();
    book.invites.retain(|old| !replaces(old));
    book.invites.push(pending.clone());
    if let Err(error) = write(host, &book) {
        let _ = services.chat_guest_revoke_invite(channel_id, &pending.invite_id).await;
        return Err(error);
    }
    for old in replaced {
        if let Err(error) = services.chat_guest_revoke_invite(channel_id, &old).await {
            tracing::warn!(error = %error.message, "The older invitation to a chat was not revoked.");
        }
    }
    invites::cancel_for_email(host, channel_id, email).await;
    drop(turn);
    answer(host, viewer, channel_id, Some((&pending.invite_id, field(&made, "inviteUrl")))).await
}

async fn cancel(host: &Arc<AgentHost>, actor: &Value, channel_id: &str, invite_id: &str) -> AgentResult<()> {
    let turn = host.channels().guests.turn.lock().await;
    let mut book = read(host)?;
    let before = book.invites.len();
    book.invites.retain(|pending| !(pending.channel_id == channel_id && pending.invite_id == invite_id));
    if book.invites.len() == before {
        drop(turn);
        return invites::act(host, actor.clone(), channel_id, invites::Action::Cancel { invite_id: invite_id.to_string() }).await.map(|_| ());
    }
    host.services().host().chat_guest_revoke_invite(channel_id, invite_id).await.map_err(service)?;
    write(host, &book)?;
    drop(turn);
    close_empty(host, channel_id);
    Ok(())
}

fn close_empty(host: &Arc<AgentHost>, channel_id: &str) {
    let (host, channel_id) = (Arc::clone(host), channel_id.to_string());
    tokio::spawn(async move {
        if let Err(error) = host.services().host().chat_guests_close(&channel_id, true).await {
            tracing::warn!(error = %error.message, "A chat without guests did not close for guests yet.");
        }
    });
}

async fn make_member(host: &Arc<AgentHost>, actor: Value, channel_id: &str, member_id: &str) -> AgentResult<Option<String>> {
    let guest = find_guest(host, channel_id, member_id).await?;
    let email = field(&guest, "email").to_lowercase();
    let services = host.services().host();
    if services.team_server_id().await.is_none() || !services.api_online().await {
        return Err(AgentError::text("error.chat.inviteNotPublished"));
    }
    let turn = host.channels().guests.turn.lock().await;
    let mut book = read(host)?;
    let already = member_with_email(host, &email).await;
    let (invite_id, url) = match already {
        Some(_) => (String::new(), None),
        None => {
            let made = services.create_invite("member", Some(&email)).await.map_err(service)?;
            (field(&made, "id").to_string(), Some(field(&made, "inviteUrl").to_string()))
        }
    };
    let replaced: Vec<String> =
        book.promotions.iter().filter(|old| old.channel_id == channel_id && old.member_id == member_id && !old.invite_id.is_empty()).map(|old| old.invite_id.clone()).collect();
    book.promotions.retain(|old| !(old.channel_id == channel_id && old.member_id == member_id));
    book.promotions.push(Promotion { channel_id: channel_id.to_string(), member_id: member_id.to_string(), email, invite_id, by: actor });
    write(host, &book)?;
    for old in replaced {
        let _ = services.revoke_invite(&old).await;
    }
    drop(turn);
    sweep(host, false).await;
    Ok(url)
}

async fn add_person(host: &Arc<AgentHost>, actor: &Value, channel_id: &str, member: &str, show_earlier: bool) -> AgentResult<bool> {
    let (actor, channel_id, member) = (actor.clone(), channel_id.to_string(), member.to_string());
    host.run(move |host| async move {
        for _ in 0..5 {
            let channel = store(&host).channel(&channel_id)?;
            if people::is_person(&channel, &member) {
                return Ok(true);
            }
            let mut list = people::people(&channel).to_vec();
            list.push(if show_earlier { json!({ "memberId": member, "since": "start" }) } else { json!({ "memberId": member }) });
            let revision = channel["revision"].as_i64().unwrap_or(0);
            match people::set_people(&host, actor.clone(), &channel_id, revision, Value::Array(list), None).await {
                Ok(_) => return Ok(true),
                Err(error) if error.message == AgentError::text("error.chat.peopleStale").message => {}
                Err(error) if error.message == AgentError::text("error.chat.agentsBusy").message => return Ok(false),
                Err(error) => return Err(error),
            }
        }
        Ok(false)
    })
    .await?
}

pub async fn left(host: &Arc<AgentHost>, channel_id: &str, removed: &[String]) -> AgentResult<()> {
    let services = host.services().host();
    let guests = services.chat_guests(Some(channel_id), false).await;
    let gone: Vec<&Value> = guests.iter().filter(|guest| removed.iter().any(|id| id == field(guest, "memberId"))).collect();
    if gone.is_empty() {
        return Ok(());
    }
    let ids: Vec<String> = gone.iter().map(|guest| field(guest, "memberId").to_string()).collect();
    let emails: HashSet<String> = gone.iter().map(|guest| field(guest, "email").to_lowercase()).collect();
    let ended = services.chat_guests_end(channel_id, ids.clone()).await;
    {
        let _turn = host.channels().guests.turn.lock().await;
        let mut book = read(host)?;
        let before = book.clone();
        let open: Vec<String> = book.invites.iter().filter(|pending| pending.channel_id == channel_id && emails.contains(&pending.email)).map(|pending| pending.invite_id.clone()).collect();
        let server: Vec<String> =
            book.promotions.iter().filter(|old| old.channel_id == channel_id && ids.contains(&old.member_id) && !old.invite_id.is_empty()).map(|old| old.invite_id.clone()).collect();
        for id in &open {
            match services.chat_guest_revoke_invite(channel_id, id).await {
                Ok(()) => book.invites.retain(|pending| pending.invite_id != *id),
                Err(error) => tracing::warn!(error = %error.message, "An invitation of a removed guest was not revoked yet."),
            }
        }
        for id in &server {
            if let Err(error) = services.revoke_invite(id).await {
                tracing::warn!(error = %error.message, "A server invitation of a removed guest was not revoked.");
            }
        }
        book.promotions.retain(|old| !(old.channel_id == channel_id && ids.contains(&old.member_id)));
        if book != before {
            write(host, &book)?;
        }
    }
    close_empty(host, channel_id);
    if let Err(error) = ended {
        tracing::warn!(error = %error.message, "The account of a removed guest did not end yet. The app tries again.");
    }
    Ok(())
}

pub fn people_left(host: &Arc<AgentHost>, channel_id: &str, removed: &[String]) {
    if removed.is_empty() || !host.services().host().chat_guests_available() {
        return;
    }
    let (host, channel_id, removed) = (Arc::clone(host), channel_id.to_string(), removed.to_vec());
    tokio::spawn(async move {
        if let Err(error) = left(&host, &channel_id, &removed).await {
            tracing::warn!(error = %error.message, "The access of a removed guest did not end cleanly.");
        }
    });
}

pub fn chat_deleted(host: &Arc<AgentHost>, channel_id: &str) {
    if !host.services().host().chat_guests_available() {
        return;
    }
    let (host, channel_id) = (Arc::clone(host), channel_id.to_string());
    tokio::spawn(async move {
        if let Err(error) = host.services().host().chat_guests_close(&channel_id, false).await {
            tracing::warn!(error = %error.message, "A deleted chat did not close for guests yet. The app tries again.");
        }
        let _turn = host.channels().guests.turn.lock().await;
        let Ok(mut book) = read(&host) else { return };
        let before = book.clone();
        for promotion in book.promotions.iter().filter(|old| old.channel_id == channel_id && !old.invite_id.is_empty()) {
            let _ = host.services().host().revoke_invite(&promotion.invite_id).await;
        }
        book.invites.retain(|pending| pending.channel_id != channel_id);
        book.promotions.retain(|old| old.channel_id != channel_id);
        if book != before
            && let Err(error) = write(&host, &book)
        {
            tracing::warn!(error = %error.message, "The invitations of a deleted chat were not saved.");
        }
    });
}

pub fn watch(host: &Arc<AgentHost>) {
    let weak = Arc::downgrade(host);
    host.services()
        .host_events()
        .subscribe(move |name, _| {
            let Some(host) = weak.upgrade() else { return };
            if name != GUESTS_EVENT && !(name == "presence" && path(&host).exists()) {
                return;
            }
            tokio::spawn(async move { sweep(&host, false).await });
        })
        .keep();
}

pub async fn sweep(host: &Arc<AgentHost>, refresh: bool) {
    let _turn = host.channels().guests.turn.lock().await;
    match sweep_once(host, refresh).await {
        Ok(false) => {}
        Ok(true) => retry_later(host),
        Err(error) => tracing::warn!(error = %error.message, "The guests of the chats were not read."),
    }
}

fn retry_later(host: &Arc<AgentHost>) {
    if host.channels().guests.retrying.swap(true, Ordering::SeqCst) {
        return;
    }
    let weak = Arc::downgrade(host);
    tokio::spawn(async move {
        tokio::time::sleep(RETRY).await;
        let Some(host) = weak.upgrade() else { return };
        host.channels().guests.retrying.store(false, Ordering::SeqCst);
        sweep(&host, false).await;
    });
}

async fn sweep_once(host: &Arc<AgentHost>, refresh: bool) -> AgentResult<bool> {
    let services = host.services().host();
    let mut book = read(host)?;
    let before = book.clone();
    let guests = services.chat_guests(None, refresh).await;
    let mut later = false;
    for pending in before.invites {
        let guest = guests.iter().find(|guest| field(guest, "channelId") == pending.channel_id && field(guest, "email").eq_ignore_ascii_case(&pending.email));
        let Some(guest) = guest else {
            if refresh && let Ok(Value::Array(open)) = services.chat_guest_invites(&pending.channel_id).await
                && !open.iter().any(|invite| field(invite, "id") == pending.invite_id)
            {
                book.invites.retain(|kept| kept.invite_id != pending.invite_id);
            }
            continue;
        };
        match admit(host, &pending, field(guest, "memberId")).await {
            Ok(true) => book.invites.retain(|kept| kept.invite_id != pending.invite_id),
            Ok(false) => later = true,
            Err(error) => {
                later = true;
                tracing::warn!(error = %error.message, "An invited guest was not added to the chat.");
            }
        }
    }
    for promotion in before.promotions {
        let Some(member) = member_with_email(host, &promotion.email).await else { continue };
        match replace(host, &promotion, &member).await {
            Ok(true) => book.promotions.retain(|kept| *kept != promotion),
            Ok(false) => later = true,
            Err(error) => tracing::warn!(error = %error.message, "A guest did not become a member in the chat."),
        }
    }
    for guest in &guests {
        let (channel_id, member_id) = (field(guest, "channelId"), field(guest, "memberId"));
        let email = field(guest, "email").to_lowercase();
        let waits = book.invites.iter().any(|pending| pending.channel_id == channel_id && pending.email == email);
        let inside = stored(host, channel_id).await?.is_some_and(|channel| people::is_person(&channel, member_id));
        if !waits && !inside {
            if let Err(error) = services.chat_guests_end(channel_id, vec![member_id.to_string()]).await {
                tracing::warn!(error = %error.message, "The access of a guest without a chat did not end yet.");
            }
            close_empty(host, channel_id);
        }
    }
    if book != read(host)? {
        write(host, &book)?;
    }
    Ok(later)
}

async fn admit(host: &Arc<AgentHost>, pending: &Pending, member: &str) -> AgentResult<bool> {
    let inviter = field(&pending.invited_by, "id");
    let Some(channel) = stored(host, &pending.channel_id).await? else { return Ok(true) };
    let open = people::is_people_chat(&channel) && channel["archived"].as_bool() != Some(true);
    if !open || !host.services().host().person_can_administer(inviter) || people::access(&channel, inviter) == Access::Denied {
        return Ok(true);
    }
    add_person(host, &pending.invited_by, &pending.channel_id, member, pending.show_earlier).await
}

async fn replace(host: &Arc<AgentHost>, promotion: &Promotion, member: &str) -> AgentResult<bool> {
    let (promotion, member) = (promotion.clone(), member.to_string());
    host.run(move |host| async move {
        if !store(&host).exists(&promotion.channel_id)? {
            return Ok(true);
        }
        people::replace_person(&host, promotion.by, &promotion.channel_id, &promotion.member_id, &member).await.map(|()| true)
    })
    .await?
}

pub async fn guest_ids(host: &Arc<AgentHost>, channel_id: &str) -> Vec<String> {
    let guests = host.services().host().chat_guests(Some(channel_id), false).await;
    let Ok(Some(channel)) = stored(host, channel_id).await else { return Vec::new() };
    guests.iter().map(|guest| field(guest, "memberId").to_string()).filter(|id| people::is_person(&channel, id)).collect()
}

pub async fn server_guests(host: &Arc<AgentHost>, reader_ids: &[String]) -> AgentResult<Value> {
    let services = host.services().host();
    if !reader_ids.iter().any(|id| services.person_can_administer(id)) {
        return Err(AgentError::text("error.chat.inviteManage"));
    }
    let promotions = read(host)?.promotions;
    let mut shown = Vec::new();
    for guest in services.chat_guests(None, true).await {
        let channel_id = field(&guest, "channelId").to_string();
        let Some(channel) = stored(host, &channel_id).await? else { continue };
        if !people::is_person(&channel, field(&guest, "memberId")) {
            continue;
        }
        let name = reader_ids.iter().any(|id| people::is_person(&channel, id)).then(|| field(&channel, "name").to_string());
        shown.push(json!({
            "memberId": guest["memberId"],
            "name": guest["name"],
            "email": guest["email"],
            "avatarUrl": guest["avatarUrl"],
            "channelId": channel_id,
            "chatName": name,
            "memberInvited": promotions.iter().any(|old| old.channel_id == channel_id && Value::from(old.member_id.as_str()) == guest["memberId"]),
        }));
    }
    Ok(json!({ "guests": shown }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_request_names_one_chat_and_one_action() {
        let round = |value: Value| {
            let (channel_id, action) = parse(&value).unwrap();
            assert_eq!(action.wire(&channel_id), value);
        };
        round(json!({ "channelId": "c", "action": "list" }));
        round(json!({ "channelId": "c", "action": "invite", "email": "ann@example.com", "showEarlier": true }));
        round(json!({ "channelId": "c", "action": "cancel", "inviteId": "i" }));
        round(json!({ "channelId": "c", "action": "set-agents", "mayAskAgents": true }));
        round(json!({ "channelId": "c", "action": "remove", "memberId": "m" }));
        round(json!({ "channelId": "c", "action": "make-member", "memberId": "m" }));
        for bad in [json!({ "action": "list" }), json!({ "channelId": "c", "action": "remove" }), json!({ "channelId": "c", "action": "set-agents" }), json!({ "channelId": "c", "action": "admin" })] {
            assert!(parse(&bad).is_err(), "{bad}");
        }
    }
}
