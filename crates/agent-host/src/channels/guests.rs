use super::invites::{self, clean_email, field, make_private, now_iso, write_file};
use super::people::{self, Access};
use super::store::store;
use crate::error::{AgentError, AgentResult};
use crate::host::AgentHost;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use codebot_app_services::chat_invitations;
use std::collections::{BTreeSet, HashMap, HashSet};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, PoisonError};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

const FILE: &str = "codebot-chat-guest-invites-v1.json";
const INVITE_LIMIT: usize = 49;
const DISMISSED_LIMIT: usize = 200;
const JOIN_GRACE_MS: f64 = 3_600_000.0;
const RETRY: Duration = Duration::from_secs(15);
const GUESTS_EVENT: &str = "chat-guests";
const DIRECTORY_EVENT: &str = "directoryInvalidated";

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Pending {
    pub channel_id: String,
    pub invite_id: String,
    pub email: String,
    pub expires_at: String,
    pub show_earlier: bool,
    invited_by: Value,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub user_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    account_id: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub service: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Doubt {
    account_id: String,
    channel_id: String,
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
pub(super) struct Book {
    pub invites: Vec<Pending>,
    promotions: Vec<Promotion>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub dismissed: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    doubts: Vec<Doubt>,
}

impl Book {
    pub fn mine<'a>(&'a self, account: Option<&'a str>) -> impl Iterator<Item = &'a Pending> {
        self.invites.iter().filter(move |pending| pending.belongs_to(account))
    }

    fn drop_invite(&mut self, invite_id: &str) {
        self.invites.retain(|kept| kept.invite_id != invite_id);
    }
}

impl Pending {
    fn belongs_to(&self, account: Option<&str>) -> bool {
        self.account_id.is_none() || self.account_id.as_deref() == account
    }
}

#[derive(Default)]
pub struct GuestState {
    turn: tokio::sync::Mutex<()>,
    retrying: AtomicBool,
    asked: AtomicBool,
    links: Mutex<HashMap<String, String>>,
}

impl GuestState {
    fn links(&self) -> std::sync::MutexGuard<'_, HashMap<String, String>> {
        self.links.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub(super) fn link(&self, invite_id: &str) -> Option<String> {
        self.links().get(invite_id).cloned()
    }
}

pub(super) enum Person {
    User(String),
    Email(String),
}

pub(super) enum Invited {
    Added(String),
    Sent { invite_id: String, url: String },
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

pub(super) fn read(host: &AgentHost) -> AgentResult<Book> {
    let failed = |error: String| AgentError::new(format!("The invitations of chat guests did not load: {error}"));
    match std::fs::read(path(host)) {
        Ok(bytes) => serde_json::from_slice(&bytes).map_err(|error| failed(error.to_string())),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(Book::default()),
        Err(error) => Err(failed(error.to_string())),
    }
}

fn write(host: &AgentHost, book: &Book) -> AgentResult<()> {
    write_file(&path(host), book)?;
    host.channels().guests.links().retain(|id, _| book.invites.iter().any(|pending| pending.invite_id == *id));
    Ok(())
}

pub(super) async fn account_id(host: &Arc<AgentHost>) -> Option<String> {
    let user = host.services().account().get_signed_in_user().await.ok()?;
    user.get("id").and_then(Value::as_str).filter(|id| !id.is_empty()).map(str::to_string)
}

pub(super) async fn sent(host: &Arc<AgentHost>, account: &str, channel_id: &str) -> AgentResult<Option<Vec<Value>>> {
    let key = chat_invitations::chat_key(account, channel_id);
    chat_invitations::sent(host.services().account().as_ref(), &key).await.map_err(service)
}

async fn revoke(host: &Arc<AgentHost>, channel_id: &str, invite_id: &str) -> Result<(), codebot_app_services::ServiceError> {
    match host.services().host().chat_guest_revoke_invite(channel_id, invite_id).await {
        Err(error) if chat_invitations::status(&error) == Some(404) => Ok(()),
        answer => answer,
    }
}

fn service(error: codebot_app_services::ServiceError) -> AgentError {
    AgentError::new(error.message)
}

fn not_found() -> AgentError {
    AgentError::text("error.chat.guestNotFound")
}

pub(super) async fn stored(host: &Arc<AgentHost>, channel_id: &str) -> AgentResult<Option<Value>> {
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

pub(super) struct Viewer {
    pub id: String,
    pub admin: bool,
    pub owner: bool,
}

pub(super) async fn viewer(host: &Arc<AgentHost>, actor: &Value) -> Viewer {
    let id = field(actor, "id").to_string();
    let admin = host.services().host().person_can_administer(&id);
    let owner = admin && is_owner(host, &id).await;
    Viewer { id, admin, owner }
}

pub(super) async fn answer(host: &Arc<AgentHost>, viewer: &Viewer, channel_id: &str, link: Option<(&str, &str)>) -> AgentResult<Value> {
    let service = host.services().host();
    let channel = stored(host, channel_id).await?.ok_or_else(|| AgentError::text("error.backend.channelNotFound"))?;
    let mut listed = Vec::new();
    if viewer.admin {
        let now = now_iso();
        let account = account_id(host).await;
        for pending in read(host)?.mine(account.as_deref()).filter(|pending| pending.channel_id == channel_id) {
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
        Action::Invite { email, show_earlier } => match invite(host, &actor, channel_id, Person::Email(email), show_earlier, false).await? {
            Invited::Added(member) => {
                let mut value = answer(host, &viewer, channel_id, None).await?;
                value["addedMemberId"] = json!(member);
                Ok(value)
            }
            Invited::Sent { invite_id, url } => answer(host, &viewer, channel_id, Some((&invite_id, &url))).await,
        },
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

async fn email_of(host: &Arc<AgentHost>, user_id: &str) -> AgentResult<Option<String>> {
    let unknown = || AgentError::text("error.chat.invitePersonUnknown");
    let directory = chat_invitations::directory(host.services().account().as_ref()).await.map_err(service)?.ok_or_else(unknown)?;
    let people = directory.get("people").and_then(Value::as_array).map_or(&[][..], Vec::as_slice);
    match people.iter().find(|person| field(person, "userId") == user_id) {
        Some(person) => Ok(clean_email(field(person, "email"))),
        None if directory["truncated"] == true => Ok(None),
        None => Err(unknown()),
    }
}

fn refusal(error: codebot_app_services::ServiceError) -> AgentError {
    let key = match chat_invitations::code(&error) {
        Some("already_joined") => "error.chat.guestInChat",
        Some("invite_self") => "error.chat.guestSelf",
        Some("invite_limit_reached") => "error.chat.inviteDailyLimit",
        Some("invite_declined") => "error.chat.inviteRefused",
        Some("person_not_found") => "error.chat.invitePersonUnknown",
        Some("rate_limited") => "error.chat.inviteRateLimited",
        _ => return service(error),
    };
    AgentError::text(key).with_reference(error.reference.as_deref().unwrap_or_default())
}

async fn create(host: &Arc<AgentHost>, book: &mut Book, account: &str, channel: &Value, person: Value) -> AgentResult<Value> {
    let channel_id = field(channel, "id");
    let doubt = Doubt { account_id: account.to_string(), channel_id: channel_id.to_string() };
    if !book.doubts.contains(&doubt) {
        book.doubts.push(doubt.clone());
        write(host, book)?;
    }
    let made = host.services().host().chat_guest_invitation(channel_id, field(channel, "name"), person).await;
    match made {
        Ok(made) => {
            book.doubts.retain(|old| *old != doubt);
            Ok(made)
        }
        Err(error) => {
            if chat_invitations::status(&error).is_some_and(|status| (400..500).contains(&status)) {
                book.doubts.retain(|old| *old != doubt);
                write(host, book)?;
            } else {
                retry_later(host);
            }
            close_empty(host, channel_id);
            Err(refusal(error))
        }
    }
}

pub(super) async fn invite(host: &Arc<AgentHost>, actor: &Value, channel_id: &str, person: Person, show_earlier: bool, by_service: bool) -> AgentResult<Invited> {
    let services = host.services().host();
    if !services.chat_guests_available() {
        return Err(AgentError::text("error.chat.guestUnavailable"));
    }
    let me = host.services().account().get_signed_in_user().await.unwrap_or(Value::Null);
    let account = field(&me, "id").to_string();
    let itself = || AgentError::text("error.chat.guestSelf");
    let (user_id, email) = match person {
        Person::User(id) if id == account => return Err(itself()),
        Person::User(id) => {
            let email = email_of(host, &id).await?;
            (Some(id), email)
        }
        Person::Email(email) => (None, Some(email)),
    };
    if email.as_deref().is_some_and(|email| field(&me, "email").eq_ignore_ascii_case(email)) {
        return Err(itself());
    }
    let turn = host.channels().guests.turn.lock().await;
    let channel = stored(host, channel_id).await?.ok_or_else(|| AgentError::text("error.backend.channelNotFound"))?;
    if channel["archived"] == true {
        return Err(AgentError::text("error.backend.channelArchived"));
    }
    if let Some(email) = &email {
        if let Some(member) = member_with_email(host, email).await {
            if people::is_person(&channel, &member) {
                return Err(AgentError::text("error.chat.guestInChat"));
            }
            make_private(host, actor, channel_id).await?;
            if !add_person(host, actor, channel_id, &member, show_earlier).await? {
                return Err(AgentError::text("error.chat.agentsBusy"));
            }
            return Ok(Invited::Added(member));
        }
        let guests = services.chat_guests(Some(channel_id), false).await;
        if guests.iter().any(|guest| field(guest, "email").eq_ignore_ascii_case(email) && people::is_person(&channel, field(guest, "memberId"))) {
            return Err(AgentError::text("error.chat.guestInChat"));
        }
    }
    let mut book = read(host)?;
    let same = |old: &Pending, email: Option<&str>| {
        old.channel_id == channel_id && old.belongs_to(Some(&account)) && (email == Some(old.email.as_str()) || (user_id.is_some() && old.user_id == user_id))
    };
    if book.mine(Some(&account)).filter(|old| old.channel_id == channel_id && !same(old, email.as_deref())).count() >= INVITE_LIMIT {
        return Err(AgentError::text("error.chat.inviteLimit"));
    }
    let made = if by_service {
        let person = match &user_id {
            Some(id) => json!({ "userId": id }),
            None => json!({ "email": email }),
        };
        create(host, &mut book, &account, &channel, person).await?
    } else {
        let email = email.as_deref().ok_or_else(|| AgentError::text("error.chat.invitePersonUnknown"))?;
        services.chat_guest_invite(channel_id, field(&channel, "name"), email).await.map_err(service)?
    };
    let invite_id = field(&made, "id").to_string();
    let email = email.or_else(|| clean_email(field(&made, "email"))).unwrap_or_default();
    if let Err(error) = make_private(host, actor, channel_id).await {
        let _ = revoke(host, channel_id, &invite_id).await;
        return Err(error);
    }
    let known = made.pointer("/invitation/userId").and_then(Value::as_str).map(str::to_string);
    let pending = Pending {
        channel_id: channel_id.to_string(),
        invite_id: invite_id.clone(),
        email: email.clone(),
        expires_at: field(&made, "expiresAt").to_string(),
        show_earlier,
        invited_by: actor.clone(),
        user_id: user_id.clone().or(known),
        account_id: by_service.then(|| account.clone()),
        service: by_service,
    };
    let replaced: Vec<String> = book.invites.iter().filter(|old| same(old, Some(&email))).map(|old| old.invite_id.clone()).collect();
    book.invites.retain(|old| !same(old, Some(&email)));
    book.invites.push(pending);
    if let Err(error) = write(host, &book) {
        let _ = revoke(host, channel_id, &invite_id).await;
        return Err(error);
    }
    let url = field(&made, "inviteUrl").to_string();
    host.channels().guests.links().insert(invite_id.clone(), url.clone());
    for old in replaced {
        if let Err(error) = revoke(host, channel_id, &old).await {
            tracing::warn!(error = %error.message, "The older invitation to a chat was not revoked.");
        }
    }
    invites::cancel_for_email(host, channel_id, &email).await;
    drop(turn);
    Ok(Invited::Sent { invite_id, url })
}

pub(super) async fn cancel(host: &Arc<AgentHost>, actor: &Value, channel_id: &str, invite_id: &str) -> AgentResult<()> {
    let turn = host.channels().guests.turn.lock().await;
    let mut book = read(host)?;
    let account = account_id(host).await;
    if book.mine(account.as_deref()).any(|pending| pending.channel_id == channel_id && pending.invite_id == invite_id) {
        revoke(host, channel_id, invite_id).await.map_err(service)?;
        book.drop_invite(invite_id);
        write(host, &book)?;
        drop(turn);
        sweep(host, false).await;
        close_empty(host, channel_id);
        return Ok(());
    }
    let answered = match &account {
        Some(account) => sent(host, account, channel_id).await?.unwrap_or_default().iter().any(|invitation| field(invitation, "inviteId") == invite_id),
        None => false,
    };
    if !answered {
        drop(turn);
        return invites::act(host, actor.clone(), channel_id, invites::Action::Cancel { invite_id: invite_id.to_string() }).await.map(|_| ());
    }
    if let Err(error) = revoke(host, channel_id, invite_id).await {
        tracing::warn!(error = %error.message, "A finished invitation was only removed from the list.");
    }
    book.dismissed.retain(|id| id != invite_id);
    book.dismissed.push(invite_id.to_string());
    let extra = book.dismissed.len().saturating_sub(DISMISSED_LIMIT);
    book.dismissed.drain(..extra);
    write(host, &book)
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
    let gone = guests_among(host, channel_id, removed).await;
    if gone.is_empty() { Ok(()) } else { end_guests(host, channel_id, &gone).await }
}

async fn guests_among(host: &Arc<AgentHost>, channel_id: &str, members: &[String]) -> Vec<Value> {
    let mut guests = host.services().host().chat_guests(Some(channel_id), false).await;
    guests.retain(|guest| members.iter().any(|id| id == field(guest, "memberId")));
    guests
}

async fn end_guests(host: &Arc<AgentHost>, channel_id: &str, gone: &[Value]) -> AgentResult<()> {
    let services = host.services().host();
    let ids: Vec<String> = gone.iter().map(|guest| field(guest, "memberId").to_string()).collect();
    let emails: HashSet<String> = gone.iter().map(|guest| field(guest, "email").to_lowercase()).collect();
    let open: Vec<String> =
        read(host)?.invites.into_iter().filter(|pending| pending.channel_id == channel_id && emails.contains(&pending.email)).map(|pending| pending.invite_id).collect();
    let ended = services.chat_guests_end(channel_id, ids.clone()).await;
    {
        let _turn = host.channels().guests.turn.lock().await;
        let mut book = read(host)?;
        let before = book.clone();
        let server: Vec<String> =
            book.promotions.iter().filter(|old| old.channel_id == channel_id && ids.contains(&old.member_id) && !old.invite_id.is_empty()).map(|old| old.invite_id.clone()).collect();
        for id in &open {
            match revoke(host, channel_id, id).await {
                Ok(()) => book.drop_invite(id),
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

pub async fn end_person(host: &Arc<AgentHost>, email: &str) -> AgentResult<usize> {
    let services = host.services().host();
    if !services.chat_guests_available() {
        return Ok(0);
    }
    let wanted = email.trim().to_lowercase();
    let mut ended = 0;
    for guest in services.chat_guests(None, false).await {
        if wanted.is_empty() || field(&guest, "email").to_lowercase() != wanted {
            continue;
        }
        let (channel_id, member_id) = (field(&guest, "channelId").to_string(), field(&guest, "memberId").to_string());
        let (id, member) = (channel_id.clone(), member_id.clone());
        host.run(move |host| async move { people::drop_person(&host, json!({ "id": "local" }), &id, &member).await }).await??;
        left(host, &channel_id, &[member_id]).await?;
        ended += 1;
    }
    Ok(ended)
}

pub async fn people_left(host: &Arc<AgentHost>, channel_id: &str, removed: &[String]) {
    if removed.is_empty() || !host.services().host().chat_guests_available() {
        return;
    }
    let gone = guests_among(host, channel_id, removed).await;
    if gone.is_empty() {
        return;
    }
    let (host, channel_id) = (Arc::clone(host), channel_id.to_string());
    tokio::spawn(async move {
        if let Err(error) = end_guests(&host, &channel_id, &gone).await {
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
        book.doubts.retain(|old| old.channel_id != channel_id);
        if book != before
            && let Err(error) = write(&host, &book)
        {
            tracing::warn!(error = %error.message, "The invitations of a deleted chat were not saved.");
        }
    });
}

pub fn chat_archived(host: &Arc<AgentHost>, channel_id: &str) {
    if !host.services().host().chat_guests_available() || !path(host).exists() {
        return;
    }
    let (host, channel_id) = (Arc::clone(host), channel_id.to_string());
    tokio::spawn(async move {
        sweep(&host, false).await;
        close_empty(&host, &channel_id);
    });
}

pub fn watch(host: &Arc<AgentHost>) {
    let weak = Arc::downgrade(host);
    host.services()
        .server_events()
        .subscribe(move |name, _| {
            let Some(host) = weak.upgrade().filter(|_| name == DIRECTORY_EVENT) else { return };
            if !path(&host).exists() || host.channels().guests.asked.swap(true, Ordering::SeqCst) {
                return;
            }
            let Ok(runtime) = tokio::runtime::Handle::try_current() else {
                host.channels().guests.asked.store(false, Ordering::SeqCst);
                return;
            };
            runtime.spawn(async move {
                let _turn = host.channels().guests.turn.lock().await;
                host.channels().guests.asked.store(false, Ordering::SeqCst);
                let Ok(book) = read(&host) else { return };
                if book.invites.is_empty() && book.doubts.is_empty() {
                    return;
                }
                sweep_locked(&host, true).await;
                let asked: BTreeSet<&str> = book.invites.iter().filter(|pending| pending.service).map(|pending| pending.channel_id.as_str()).collect();
                for channel_id in asked {
                    announce(&host, channel_id).await;
                }
            });
        })
        .keep();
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
    sweep_locked(host, refresh).await;
}

async fn sweep_locked(host: &Arc<AgentHost>, refresh: bool) {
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

async fn settle_doubts(host: &Arc<AgentHost>, book: &mut Book, account: Option<&str>) -> bool {
    let mut later = false;
    for doubt in book.doubts.clone().into_iter().filter(|doubt| Some(doubt.account_id.as_str()) == account) {
        let Ok(Value::Array(open)) = host.services().host().chat_guest_invites(&doubt.channel_id).await else {
            later = true;
            continue;
        };
        let mut settled = true;
        for invite in open.iter().filter(|invite| invite["usedAt"].is_null() && !book.invites.iter().any(|known| known.invite_id == field(invite, "id"))) {
            if let Err(error) = revoke(host, &doubt.channel_id, field(invite, "id")).await {
                settled = false;
                tracing::warn!(error = %error.message, "An unfinished invitation to a chat was not taken back yet.");
            }
        }
        if settled {
            book.doubts.retain(|kept| *kept != doubt);
            close_empty(host, &doubt.channel_id);
        }
        later |= !settled;
    }
    later
}

fn is_guest(guest: &Value, channel_id: &str, email: &str) -> bool {
    field(guest, "channelId") == channel_id && field(guest, "email").eq_ignore_ascii_case(email)
}

async fn is_stranger(host: &Arc<AgentHost>, book: &Book, guest: &Value) -> AgentResult<bool> {
    let channel_id = field(guest, "channelId");
    if book.invites.iter().any(|pending| is_guest(guest, &pending.channel_id, &pending.email)) {
        return Ok(false);
    }
    Ok(!stored(host, channel_id).await?.is_some_and(|channel| people::is_person(&channel, field(guest, "memberId"))))
}

async fn end_closed_chats(host: &Arc<AgentHost>, book: &mut Book, account: Option<&str>) -> AgentResult<bool> {
    let mut later = false;
    let all: Vec<(String, String)> = book.mine(account).map(|pending| (pending.channel_id.clone(), pending.invite_id.clone())).collect();
    for (channel_id, invite_id) in all {
        if stored(host, &channel_id).await?.is_some_and(|channel| channel["archived"] != true) {
            continue;
        }
        match revoke(host, &channel_id, &invite_id).await {
            Ok(()) => {
                book.drop_invite(&invite_id);
                close_empty(host, &channel_id);
            }
            Err(error) => {
                later = true;
                tracing::warn!(error = %error.message, "An invitation to a closed chat was not revoked yet.");
            }
        }
    }
    Ok(later)
}

struct Answers {
    complete: bool,
    recent: bool,
}

fn take_answers(book: &mut Book, account: &str, channel_id: &str, sent: &[Value], guests: &[Value]) -> Answers {
    let now = now_iso();
    let mut answers = Answers { complete: true, recent: false };
    book.invites.retain_mut(|pending| {
        if pending.channel_id != channel_id || !pending.service || !pending.belongs_to(Some(account)) {
            return true;
        }
        let Some(invitation) = sent.iter().find(|invitation| field(invitation, "inviteId") == pending.invite_id) else {
            return guests.iter().any(|guest| is_guest(guest, channel_id, &pending.email));
        };
        if let Some(email) = clean_email(field(invitation, "email")) {
            pending.email = email;
        }
        match field(invitation, "state") {
            "declined" | "expired" => false,
            "joined" if !guests.iter().any(|guest| is_guest(guest, channel_id, &pending.email)) => {
                answers.complete = false;
                let at = invitation["stateAt"].as_f64().unwrap_or(0.0);
                answers.recent |= codebot_db::schema::now_millis() as f64 - at < JOIN_GRACE_MS;
                pending.expires_at.as_str() > now.as_str()
            }
            _ => true,
        }
    });
    answers
}

async fn read_answers(host: &Arc<AgentHost>, book: &mut Book, account: &str, guests: &mut Vec<Value>, refresh: bool) -> AgentResult<(HashSet<String>, bool)> {
    let (mut unsure, mut later) = (HashSet::new(), false);
    let channels: BTreeSet<String> = book.mine(Some(account)).filter(|pending| pending.service).map(|pending| pending.channel_id.clone()).collect();
    for channel_id in channels {
        let mut strangers = false;
        for guest in guests.iter().filter(|guest| field(guest, "channelId") == channel_id) {
            strangers |= is_stranger(host, book, guest).await?;
        }
        if !refresh && !strangers {
            continue;
        }
        let sent = match sent(host, account, &channel_id).await {
            Ok(Some(sent)) => sent,
            Ok(None) | Err(_) => {
                unsure.insert(channel_id);
                continue;
            }
        };
        let before = book.invites.len();
        let mut answers = take_answers(book, account, &channel_id, &sent, guests);
        if !answers.complete && !refresh {
            guests.retain(|guest| field(guest, "channelId") != channel_id);
            guests.extend(host.services().host().chat_guests(Some(&channel_id), true).await);
            answers = take_answers(book, account, &channel_id, &sent, guests);
        }
        if !answers.complete {
            unsure.insert(channel_id.clone());
            later |= answers.recent;
        }
        if book.invites.len() < before {
            close_empty(host, &channel_id);
        }
    }
    Ok((unsure, later))
}

async fn sweep_once(host: &Arc<AgentHost>, refresh: bool) -> AgentResult<bool> {
    let services = host.services().host();
    let mut book = read(host)?;
    let before = book.clone();
    let account = account_id(host).await;
    let mut guests = services.chat_guests(None, refresh).await;
    let mut later = settle_doubts(host, &mut book, account.as_deref()).await;
    later |= end_closed_chats(host, &mut book, account.as_deref()).await?;
    let mut unsure = HashSet::new();
    if let Some(account) = &account {
        let (open, again) = read_answers(host, &mut book, account, &mut guests, refresh).await?;
        unsure = open;
        later |= again;
    } else {
        unsure.extend(book.invites.iter().filter(|pending| pending.service).map(|pending| pending.channel_id.clone()));
    }
    let waiting: Vec<Pending> = book.mine(account.as_deref()).cloned().collect();
    for pending in waiting {
        let guest = guests.iter().find(|guest| is_guest(guest, &pending.channel_id, &pending.email));
        let Some(guest) = guest else {
            if refresh
                && !pending.service
                && let Ok(Value::Array(open)) = services.chat_guest_invites(&pending.channel_id).await
                && !open.iter().any(|invite| field(invite, "id") == pending.invite_id)
            {
                book.drop_invite(&pending.invite_id);
            }
            continue;
        };
        match admit(host, &pending, field(guest, "memberId")).await {
            Ok(true) => book.drop_invite(&pending.invite_id),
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
        if is_stranger(host, &book, guest).await? {
            if unsure.contains(channel_id) {
                later = true;
                continue;
            }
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
