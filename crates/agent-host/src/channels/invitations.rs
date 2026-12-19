use super::guests::{self, Invited, Pending, Person};
use super::invites::{self, clean_email, field, now_iso};
use super::people::{self, Access};
use crate::error::{AgentError, AgentResult};
use crate::host::AgentHost;
use codebot_app_services::chat_invitations;
use serde_json::{Value, json};
use std::collections::HashSet;
use std::sync::Arc;

const SHOWN_LIMIT: usize = 50;
const NAME_LIMIT: usize = 120;
const DAY_MS: f64 = 86_400_000.0;
const SERVICE_DAYS: f64 = 30.0;
const LINK_DAYS: f64 = 7.0;
const STATES: [&str; 6] = ["sent", "delivered", "seen", "joined", "declined", "expired"];
const DELIVERIES: [&str; 3] = ["app", "email", "link"];

#[derive(Debug, Clone, PartialEq)]
pub enum Action {
    List,
    InviteUser { user_id: String, show_earlier: bool },
    InviteEmail { email: String, show_earlier: bool },
    Cancel { invite_id: String },
}

impl Action {
    pub fn wire(&self, channel_id: &str) -> Value {
        match self {
            Action::List => json!({ "channelId": channel_id, "action": "list" }),
            Action::InviteUser { user_id, show_earlier } => json!({ "channelId": channel_id, "action": "invite", "userId": user_id, "showEarlier": show_earlier }),
            Action::InviteEmail { email, show_earlier } => json!({ "channelId": channel_id, "action": "invite", "email": email, "showEarlier": show_earlier }),
            Action::Cancel { invite_id } => json!({ "channelId": channel_id, "action": "cancel", "inviteId": invite_id }),
        }
    }
}

pub fn parse(value: &Value) -> AgentResult<(String, Action)> {
    let invalid = || AgentError::invalid("Provide a valid chat invitation request.");
    let object = value.as_object().ok_or_else(invalid)?;
    let id = |key: &str| object.get(key).filter(|value| super::contract::is_identifier(Some(value))).and_then(Value::as_str).map(str::to_string);
    let channel_id = id("channelId").ok_or_else(invalid)?;
    let action = match object.get("action").and_then(Value::as_str) {
        Some("list") => Action::List,
        Some("cancel") => Action::Cancel { invite_id: id("inviteId").ok_or_else(invalid)? },
        Some("invite") => {
            let show_earlier = object.get("showEarlier").and_then(Value::as_bool).ok_or_else(invalid)?;
            match (object.contains_key("userId"), object.get("email")) {
                (true, None) => Action::InviteUser { user_id: id("userId").ok_or_else(invalid)?, show_earlier },
                (false, Some(email)) => {
                    let email = email.as_str().and_then(clean_email).ok_or_else(|| AgentError::text("error.chat.inviteEmail"))?;
                    Action::InviteEmail { email, show_earlier }
                }
                _ => return Err(invalid()),
            }
        }
        _ => return Err(invalid()),
    };
    Ok((channel_id, action))
}

pub async fn act(host: &Arc<AgentHost>, actor: Value, channel_id: &str, action: Action) -> AgentResult<Value> {
    let viewer = guests::viewer(host, &actor).await;
    if !viewer.admin && action != Action::List {
        return Err(AgentError::text("error.chat.inviteManage"));
    }
    let channel = guests::stored(host, channel_id).await?;
    if !channel.is_some_and(|channel| people::access(&channel, &viewer.id) != Access::Denied) {
        return Err(AgentError::text("error.backend.channelNotFound"));
    }
    let (person, show_earlier) = match action {
        Action::List => {
            if host.services().host().chat_guests_available() {
                guests::sweep(host, true).await;
            }
            return answer(host, &viewer, channel_id).await;
        }
        Action::Cancel { invite_id } => {
            guests::cancel(host, &actor, channel_id, &invite_id).await?;
            return answer(host, &viewer, channel_id).await;
        }
        Action::InviteUser { user_id, show_earlier } => (Person::User(user_id), show_earlier),
        Action::InviteEmail { email, show_earlier } => (Person::Email(email), show_earlier),
    };
    let supported = chat_invitations::supported(host.services().account().as_ref()).await.map_err(|error| AgentError::new(error.message))?;
    let invited = guests::invite(host, &actor, channel_id, person, show_earlier, supported).await?;
    let mut value = answer(host, &viewer, channel_id).await?;
    match invited {
        Invited::Added(member) => value["addedMemberId"] = json!(member),
        Invited::Sent { invite_id, .. } => value["sentInviteId"] = json!(invite_id),
    }
    Ok(value)
}

async fn answer(host: &Arc<AgentHost>, viewer: &guests::Viewer, channel_id: &str) -> AgentResult<Value> {
    let mut value = guests::answer(host, viewer, channel_id, None).await?;
    if viewer.admin {
        value["invites"] = Value::Array(listed(host, channel_id).await?);
    }
    Ok(value)
}

async fn emails_inside(host: &Arc<AgentHost>, channel_id: &str) -> AgentResult<HashSet<String>> {
    let Some(channel) = guests::stored(host, channel_id).await? else { return Ok(HashSet::new()) };
    let services = host.services().host();
    let inside = |id: &str| people::is_person(&channel, id);
    let mut emails: HashSet<String> = services.chat_guests(Some(channel_id), false).await.iter().filter(|guest| inside(field(guest, "memberId"))).map(|guest| field(guest, "email").to_lowercase()).collect();
    emails.extend(services.team_members().await.iter().filter(|member| inside(field(member, "id"))).map(|member| field(member, "email").to_lowercase()));
    Ok(emails)
}

fn millis(iso: &str) -> f64 {
    codebot_runtime::turn_lifecycle::util::parse_iso(iso).unwrap_or(0) as f64
}

fn by_link(invite: &Value) -> Value {
    let mut shown = invite.clone();
    shown["state"] = json!(if invite["expired"] == true { "expired" } else { "sent" });
    shown["stateAt"] = json!((millis(field(invite, "expiresAt")) - LINK_DAYS * DAY_MS).max(0.0) as i64);
    shown["delivery"] = json!("link");
    shown
}

fn from_book(pending: &Pending, now: &str) -> Value {
    let invite = json!({
        "inviteId": pending.invite_id,
        "email": pending.email,
        "expiresAt": pending.expires_at,
        "expired": pending.expires_at.as_str() <= now,
        "showEarlier": pending.show_earlier,
    });
    let mut shown = by_link(&invite);
    if let Some(user_id) = &pending.user_id {
        shown["userId"] = json!(user_id);
    }
    if pending.service {
        shown["stateAt"] = json!((millis(&pending.expires_at) - SERVICE_DAYS * DAY_MS).max(0.0) as i64);
        if pending.user_id.is_some() {
            shown["delivery"] = json!("app");
        }
    }
    shown
}

fn from_service(invitation: &Value, pending: Option<&Pending>) -> Option<Value> {
    let (state, delivery) = (field(invitation, "state"), field(invitation, "delivery"));
    let time = |key: &str| invitation.get(key).and_then(Value::as_f64).filter(|at| (0.0..8.64e15).contains(at));
    let (state_at, expires_at) = (time("stateAt")?, time("expiresAt")?);
    let email = clean_email(field(invitation, "email"))?;
    if !STATES.contains(&state) || !DELIVERIES.contains(&delivery) || !super::contract::is_identifier(invitation.get("inviteId")) {
        return None;
    }
    let mut shown = json!({
        "inviteId": invitation["inviteId"],
        "email": email,
        "expiresAt": codebot_db::schema::iso_from_millis(expires_at as _),
        "expired": state == "expired",
        "showEarlier": pending.is_some_and(|pending| pending.show_earlier),
        "state": state,
        "stateAt": state_at as i64,
        "delivery": delivery,
    });
    if super::contract::is_identifier(invitation.get("userId")) {
        shown["userId"] = invitation["userId"].clone();
    }
    let name = chat_invitations::plain_text(field(invitation, "name"), NAME_LIMIT);
    if !name.is_empty() {
        shown["name"] = json!(name);
    }
    Some(shown)
}

fn merge(book: &[&Pending], sent: Option<&[Value]>, dismissed: &[String], inside: &HashSet<String>, now: &str) -> Vec<Value> {
    let mut shown: Vec<(f64, Value)> = Vec::new();
    for invitation in sent.unwrap_or_default() {
        let pending = book.iter().copied().find(|pending| pending.invite_id == field(invitation, "inviteId"));
        let over = field(invitation, "state") == "joined" && pending.is_none();
        if !over && let Some(value) = from_service(invitation, pending) {
            shown.push((invitation["createdAt"].as_f64().unwrap_or(0.0), value));
        }
    }
    for pending in book.iter().filter(|pending| !pending.service || sent.is_none()) {
        let value = from_book(pending, now);
        shown.push((value["stateAt"].as_f64().unwrap_or(0.0), value));
    }
    shown.sort_by(|left, right| right.0.total_cmp(&left.0));
    let mut seen = HashSet::new();
    shown
        .into_iter()
        .map(|(_, value)| value)
        .filter(|value| {
            let email = field(value, "email").to_string();
            let id = field(value, "userId").to_string();
            let newest = seen.insert(email.clone()) & (id.is_empty() || seen.insert(id));
            newest && !inside.contains(&email) && !dismissed.iter().any(|gone| gone == field(value, "inviteId"))
        })
        .take(SHOWN_LIMIT)
        .collect()
}

async fn listed(host: &Arc<AgentHost>, channel_id: &str) -> AgentResult<Vec<Value>> {
    let account = guests::account_id(host).await;
    let sent = match &account {
        Some(account) => guests::sent(host, account, channel_id).await.ok().flatten(),
        None => None,
    };
    let book = guests::read(host)?;
    let mine: Vec<&Pending> = book.mine(account.as_deref()).filter(|pending| pending.channel_id == channel_id).collect();
    let inside = emails_inside(host, channel_id).await?;
    let mut list = merge(&mine, sent.as_deref(), &book.dismissed, &inside, &now_iso());
    for invite in &mut list {
        if ["sent", "delivered", "seen"].contains(&field(invite, "state"))
            && let Some(url) = host.channels().guests.link(field(invite, "inviteId"))
        {
            invite["inviteUrl"] = json!(url);
        }
    }
    list.extend(invites::listed(host, channel_id).await?.iter().map(by_link));
    list.truncate(SHOWN_LIMIT);
    Ok(list)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_request_names_one_person_in_one_way() {
        for value in [
            json!({ "channelId": "c", "action": "list" }),
            json!({ "channelId": "c", "action": "invite", "userId": "u", "showEarlier": true }),
            json!({ "channelId": "c", "action": "invite", "email": "ann@example.com", "showEarlier": false }),
            json!({ "channelId": "c", "action": "cancel", "inviteId": "i" }),
        ] {
            let (channel_id, action) = parse(&value).unwrap();
            assert_eq!(action.wire(&channel_id), value);
        }
        for bad in [
            json!({ "channelId": "c", "action": "invite", "userId": "u", "email": "ann@example.com", "showEarlier": true }),
            json!({ "channelId": "c", "action": "invite", "showEarlier": true }),
            json!({ "channelId": "c", "action": "invite", "userId": "u" }),
            json!({ "channelId": "c", "action": "invite", "email": "ann", "showEarlier": true }),
            json!({ "channelId": "c", "action": "remove", "memberId": "m" }),
            json!({ "action": "list" }),
        ] {
            assert!(parse(&bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn the_list_shows_the_newest_invitation_of_each_person_outside_the_chat() {
        let invitation = |id: &str, email: &str, state: &str, at: i64| {
            json!({ "inviteId": id, "email": email, "userId": null, "name": null, "state": state, "stateAt": at, "createdAt": at, "expiresAt": at + 1_000, "delivery": "email" })
        };
        let sent = [
            invitation("old", "ann@example.com", "declined", 1),
            invitation("new", "ann@example.com", "seen", 2),
            invitation("in", "bob@example.com", "expired", 3),
            invitation("gone", "cid@example.com", "declined", 4),
            invitation("done", "dan@example.com", "joined", 5),
            invitation("odd", "eve@example.com", "unknown", 6),
        ];
        let inside = HashSet::from(["bob@example.com".to_string()]);
        let shown = merge(&[], Some(&sent), &["gone".to_string()], &inside, "");
        assert_eq!(shown.iter().map(|invite| field(invite, "inviteId")).collect::<Vec<_>>(), ["new"]);
    }
}
