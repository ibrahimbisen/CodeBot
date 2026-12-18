use super::people::{self, Access};
use super::store::store;
use crate::error::{AgentError, AgentResult};
use crate::host::AgentHost;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

const INVITES_FILE: &str = "codebot-chat-invites-v1.json";
const INVITE_LIMIT: usize = 50;
const EMAIL_LIMIT: usize = 254;
const RETRY: Duration = Duration::from_secs(15);

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Pending {
    server_id: String,
    channel_id: String,
    invite_id: String,
    email: String,
    expires_at: String,
    show_earlier: bool,
    invited_by: Value,
}

#[derive(Default)]
pub struct InviteState {
    turn: tokio::sync::Mutex<()>,
    retrying: AtomicBool,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Action {
    List,
    Invite { email: String, show_earlier: bool },
    Cancel { invite_id: String },
}

impl Action {
    pub fn wire(&self, channel_id: &str) -> Value {
        match self {
            Action::List => json!({ "channelId": channel_id, "action": "list" }),
            Action::Invite { email, show_earlier } => {
                json!({ "channelId": channel_id, "action": "invite", "email": email, "showEarlier": show_earlier })
            }
            Action::Cancel { invite_id } => json!({ "channelId": channel_id, "action": "cancel", "inviteId": invite_id }),
        }
    }
}

pub fn parse(value: &Value) -> AgentResult<(String, Action)> {
    let invalid = || AgentError::invalid("Provide a valid chat invitation.");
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
        _ => return Err(invalid()),
    };
    Ok((channel_id, action))
}

pub(super) fn clean_email(value: &str) -> Option<String> {
    let email = value.trim().to_lowercase();
    let (local, domain) = email.split_once('@')?;
    let labels: Vec<&str> = domain.split('.').collect();
    let plain = !email.chars().any(|c| c.is_whitespace() || c.is_control() || matches!(c, '<' | '>' | ',' | ';' | '"'));
    (plain && email.len() <= EMAIL_LIMIT && !local.is_empty() && !domain.contains('@') && labels.len() > 1 && labels.iter().all(|label| !label.is_empty()))
        .then_some(email)
}

fn path(host: &AgentHost) -> PathBuf {
    host.user_data().join(INVITES_FILE)
}

fn read(host: &AgentHost) -> AgentResult<Vec<Pending>> {
    match std::fs::read(path(host)) {
        Ok(bytes) => serde_json::from_slice(&bytes).map_err(|error| AgentError::new(format!("The chat invitations did not load: {error}"))),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
        Err(error) => Err(AgentError::new(format!("The chat invitations did not load: {error}"))),
    }
}

fn write(host: &AgentHost, list: &[Pending]) -> AgentResult<()> {
    write_file(&path(host), list)
}

pub(super) fn write_file(path: &std::path::Path, content: &(impl Serialize + ?Sized)) -> AgentResult<()> {
    let temporary = path.with_extension("json.tmp");
    let options = || {
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create(true).truncate(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
        options
    };
    serde_json::to_vec_pretty(content)
        .map_err(std::io::Error::other)
        .and_then(|bytes| std::io::Write::write_all(&mut options().open(&temporary)?, &bytes))
        .and_then(|()| std::fs::rename(&temporary, path))
        .map_err(|error| AgentError::new(format!("The chat invitations were not saved: {error}")))
}

pub(super) fn field<'a>(value: &'a Value, key: &str) -> &'a str {
    value.get(key).and_then(Value::as_str).unwrap_or_default()
}

fn service(error: codebot_app_services::ServiceError) -> AgentError {
    AgentError::new(error.message)
}

async fn server_id(host: &Arc<AgentHost>) -> AgentResult<String> {
    host.services().host().team_server_id().await.ok_or_else(|| AgentError::text("error.chat.inviteNotPublished"))
}

pub(super) async fn member_with_email(host: &Arc<AgentHost>, email: &str) -> Option<String> {
    host.services()
        .host()
        .team_members()
        .await
        .iter()
        .find(|member| member.get("disabled").and_then(Value::as_bool) != Some(true) && field(member, "email").eq_ignore_ascii_case(email))
        .map(|member| field(member, "id").to_string())
}

pub(super) fn now_iso() -> String {
    codebot_db::schema::iso_from_millis(codebot_db::schema::now_millis())
}

fn shown(pending: &Pending, now: &str) -> Value {
    json!({
        "inviteId": pending.invite_id,
        "email": pending.email,
        "expiresAt": pending.expires_at,
        "expired": pending.expires_at.as_str() <= now,
        "showEarlier": pending.show_earlier,
    })
}

fn answer(list: &[Pending], server: &str, channel_id: &str, link: Option<(&str, &str)>) -> Value {
    let now = now_iso();
    let invites: Vec<Value> = list
        .iter()
        .filter(|pending| pending.server_id == server && pending.channel_id == channel_id)
        .map(|pending| {
            let mut value = shown(pending, &now);
            if let Some((_, url)) = link.filter(|(id, _)| *id == pending.invite_id) {
                value["inviteUrl"] = json!(url);
            }
            value
        })
        .collect();
    json!({ "invites": invites })
}

pub(super) async fn listed(host: &Arc<AgentHost>, channel_id: &str) -> AgentResult<Vec<Value>> {
    let Some(server) = host.services().host().team_server_id().await else { return Ok(Vec::new()) };
    Ok(answer(&read(host)?, &server, channel_id, None)["invites"].as_array().cloned().unwrap_or_default())
}

pub(super) async fn cancel_for_email(host: &Arc<AgentHost>, channel_id: &str, email: &str) {
    let _turn = host.channels().invites.turn.lock().await;
    let Ok(mut list) = read(host) else { return };
    let old: Vec<String> = list.iter().filter(|pending| pending.channel_id == channel_id && pending.email == email).map(|pending| pending.invite_id.clone()).collect();
    for id in old {
        match host.services().host().revoke_invite(&id).await {
            Ok(()) => list.retain(|pending| pending.invite_id != id),
            Err(error) => tracing::warn!(error = %error.message, "The older invitation to a chat was not revoked."),
        }
    }
    if let Err(error) = write(host, &list) {
        tracing::warn!(error = %error.message, "The older invitations to a chat were not saved.");
    }
}

pub async fn act(host: &Arc<AgentHost>, actor: Value, channel_id: &str, action: Action) -> AgentResult<Value> {
    let actor_id = field(&actor, "id").to_string();
    if !host.services().host().person_can_administer(&actor_id) {
        return Err(AgentError::text("error.chat.inviteManage"));
    }
    let (id, reader) = (channel_id.to_string(), actor_id.clone());
    host.run(move |host| async move { people::require_reader(&store(&host).channel(&id)?, &reader) }).await??;
    if let Action::Invite { email, show_earlier } = &action
        && host.services().host().chat_guests_available()
    {
        if member_with_email(host, email).await.is_some() {
            return Err(AgentError::text("error.chat.inviteIsMember"));
        }
        let action = super::guests::Action::Invite { email: email.clone(), show_earlier: *show_earlier };
        let answer = Box::pin(super::guests::act(host, actor, channel_id, action)).await?;
        return Ok(json!({ "invites": answer["invites"] }));
    }
    let server = match (&action, host.services().host().team_server_id().await) {
        (Action::List, None) => return Ok(json!({ "invites": [] })),
        (_, Some(server)) => server,
        (_, None) => return Err(AgentError::text("error.chat.inviteNotPublished")),
    };
    let turn = host.channels().invites.turn.lock().await;
    match action {
        Action::List => {
            drop(turn);
            sweep(host, true).await;
            Ok(answer(&read(host)?, &server, channel_id, None))
        }
        Action::Cancel { invite_id } => {
            let mut list = read(host)?;
            let before = list.len();
            list.retain(|pending| !(pending.server_id == server && pending.channel_id == channel_id && pending.invite_id == invite_id));
            if list.len() < before {
                host.services().host().revoke_invite(&invite_id).await.map_err(service)?;
                write(host, &list)?;
            }
            Ok(answer(&list, &server, channel_id, None))
        }
        Action::Invite { email, show_earlier } => {
            if !host.services().host().api_online().await {
                return Err(AgentError::text("error.chat.inviteNotPublished"));
            }
            if member_with_email(host, &email).await.is_some() {
                return Err(AgentError::text("error.chat.inviteIsMember"));
            }
            let mut list = read(host)?;
            let same = |pending: &Pending| pending.server_id == server && pending.channel_id == channel_id;
            if list.iter().filter(|pending| same(pending) && pending.email != email).count() >= INVITE_LIMIT {
                return Err(AgentError::text("error.chat.inviteLimit"));
            }
            make_private(host, &actor, channel_id).await?;
            let made = host.services().host().create_invite("member", Some(&email)).await.map_err(service)?;
            let pending = Pending {
                server_id: server.clone(),
                channel_id: channel_id.to_string(),
                invite_id: field(&made, "id").to_string(),
                email: email.clone(),
                expires_at: field(&made, "expiresAt").to_string(),
                show_earlier,
                invited_by: actor,
            };
            let replaced: Vec<String> = list.iter().filter(|old| same(old) && old.email == email).map(|old| old.invite_id.clone()).collect();
            list.retain(|old| !(same(old) && old.email == email));
            list.push(pending.clone());
            if let Err(error) = write(host, &list) {
                let _ = host.services().host().revoke_invite(&pending.invite_id).await;
                return Err(error);
            }
            for old in replaced {
                if let Err(error) = host.services().host().revoke_invite(&old).await {
                    tracing::warn!(error = %error.message, "The older invitation to a chat was not revoked.");
                }
            }
            Ok(answer(&list, &server, channel_id, Some((&pending.invite_id, field(&made, "inviteUrl")))))
        }
    }
}

pub(super) async fn make_private(host: &Arc<AgentHost>, actor: &Value, channel_id: &str) -> AgentResult<()> {
    let (id, actor) = (channel_id.to_string(), actor.clone());
    host.run(move |host| async move {
        let channel = store(&host).channel(&id)?;
        if people::is_people_chat(&channel) {
            return Ok(());
        }
        let own = json!([{ "memberId": actor["id"], "since": "start" }]);
        people::set_people(&host, actor, &id, channel["revision"].as_i64().unwrap_or(0), own, None).await.map(|_| ())
    })
    .await?
}

pub fn watch(host: &Arc<AgentHost>) {
    let weak = Arc::downgrade(host);
    host.services()
        .host_events()
        .subscribe(move |name, _| {
            if name != "presence" {
                return;
            }
            let Some(host) = weak.upgrade() else { return };
            if !path(&host).exists() {
                return;
            }
            tokio::spawn(async move { sweep(&host, false).await });
        })
        .keep();
}

enum Joined {
    Done,
    Later,
}

pub async fn sweep(host: &Arc<AgentHost>, refresh: bool) {
    let _turn = host.channels().invites.turn.lock().await;
    if let Err(error) = sweep_once(host, refresh).await {
        tracing::warn!(error = %error.message, "The invitations to chats were not read.");
    }
}

async fn sweep_once(host: &Arc<AgentHost>, refresh: bool) -> AgentResult<()> {
    let list = read(host)?;
    if list.is_empty() {
        return Ok(());
    }
    let server = server_id(host).await?;
    let mine: Vec<&Pending> = list.iter().filter(|pending| pending.server_id == server).collect();
    let mut arrived = std::collections::HashMap::new();
    for pending in &mine {
        if let Some(member) = member_with_email(host, &pending.email).await {
            arrived.insert(pending.invite_id.clone(), member);
        }
    }
    if mine.is_empty() || (arrived.is_empty() && !refresh) {
        return Ok(());
    }
    let invites = host.services().host().list_invites().await.map_err(service)?;
    if server_id(host).await? != server {
        return Ok(());
    }
    let mut done = std::collections::HashSet::new();
    let mut later = false;
    for pending in mine {
        let Some(invite) = invites.as_array().into_iter().flatten().find(|invite| field(invite, "id") == pending.invite_id) else {
            done.insert(pending.invite_id.clone());
            continue;
        };
        let used = invite.get("usedAt").is_some_and(|used| !used.is_null());
        let Some(member) = arrived.get(&pending.invite_id).filter(|_| used) else { continue };
        match join(host, pending, member).await {
            Ok(Joined::Done) => {
                done.insert(pending.invite_id.clone());
            }
            Ok(Joined::Later) => later = true,
            Err(error) => tracing::warn!(error = %error.message, "An invited person was not added to the chat."),
        }
    }
    if !done.is_empty() {
        write(host, &list.into_iter().filter(|pending| !done.contains(&pending.invite_id)).collect::<Vec<_>>())?;
    }
    if later {
        retry_later(host);
    }
    Ok(())
}

fn retry_later(host: &Arc<AgentHost>) {
    if host.channels().invites.retrying.swap(true, Ordering::SeqCst) {
        return;
    }
    let weak = Arc::downgrade(host);
    tokio::spawn(async move {
        tokio::time::sleep(RETRY).await;
        let Some(host) = weak.upgrade() else { return };
        host.channels().invites.retrying.store(false, Ordering::SeqCst);
        sweep(&host, false).await;
    });
}

async fn join(host: &Arc<AgentHost>, pending: &Pending, member: &str) -> AgentResult<Joined> {
    let inviter = field(&pending.invited_by, "id").to_string();
    if !host.services().host().person_can_administer(&inviter) {
        return Ok(Joined::Done);
    }
    let (pending, member) = (pending.clone(), member.to_string());
    host.run(move |host| async move {
        for _ in 0..5 {
            if !store(&host).exists(&pending.channel_id)? {
                return Ok(Joined::Done);
            }
            let channel = store(&host).channel(&pending.channel_id)?;
            let open = people::is_people_chat(&channel) && channel["archived"].as_bool() != Some(true);
            if !open || people::access(&channel, &inviter) == Access::Denied || people::is_person(&channel, &member) {
                return Ok(Joined::Done);
            }
            let mut list = people::people(&channel).to_vec();
            list.push(if pending.show_earlier { json!({ "memberId": member, "since": "start" }) } else { json!({ "memberId": member }) });
            let revision = channel["revision"].as_i64().unwrap_or(0);
            match people::set_people(&host, pending.invited_by.clone(), &pending.channel_id, revision, Value::Array(list), None).await {
                Ok(_) => return Ok(Joined::Done),
                Err(error) if error.message == AgentError::text("error.chat.peopleStale").message => {}
                Err(error) if error.message == AgentError::text("error.chat.agentsBusy").message => return Ok(Joined::Later),
                Err(error) => return Err(error),
            }
        }
        Ok(Joined::Later)
    })
    .await?
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_complete_address_is_an_invitation() {
        let parsed = |email: &str| parse(&json!({ "channelId": "c", "action": "invite", "email": email })).map(|(_, action)| action);
        assert_eq!(parsed(" Ann@Example.com ").unwrap(), Action::Invite { email: "ann@example.com".into(), show_earlier: false });
        for bad in ["", "ann", "ann@", "ann@example", "@example.com", "a b@example.com", "a@b@example.com", "a@example.com, b@example.com", "a@.com"] {
            assert!(parsed(bad).is_err(), "{bad}");
        }
        assert!(parse(&json!({ "channelId": "c", "action": "cancel" })).is_err());
        assert!(parse(&json!({ "channelId": "c", "action": "other" })).is_err());
    }
}
