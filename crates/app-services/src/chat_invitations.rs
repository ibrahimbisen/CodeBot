use crate::{AuthRequest, CentralAuth, ServiceError};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

const INVITATIONS: &str = "/v2/chat-invitations";
pub const INVITE_INVALID: &str = "http/404/invite_invalid";
const CHAT_KEY_LENGTH: usize = 32;
const CHAT_NAME_LIMIT: usize = 120;
const CHAT_NAME_FALLBACK: &str = "Group chat";
const SERVER_NAME_FALLBACK: &str = "Server";

pub fn status(error: &ServiceError) -> Option<u16> {
    let mut parts = error.reference.as_deref()?.split('/');
    (parts.next() == Some("http")).then(|| parts.next()?.parse().ok()).flatten()
}

pub fn code(error: &ServiceError) -> Option<&str> {
    let mut parts = error.reference.as_deref()?.split('/');
    (parts.next() == Some("http")).then(|| parts.nth(1)).flatten()
}

fn optional(answer: Result<Value, ServiceError>) -> Result<Option<Value>, ServiceError> {
    match answer {
        Ok(value) => Ok(Some(value)),
        Err(error) if status(&error) == Some(404) => Ok(None),
        Err(error) => Err(error),
    }
}

fn segment(id: &str) -> Result<&str, ServiceError> {
    let plain = !id.is_empty() && id.len() <= 128 && id.bytes().all(|byte| byte.is_ascii_alphanumeric() || b"_-:".contains(&byte));
    if plain { Ok(id) } else { Err(ServiceError::with_reference("Not found.", "http/404/not_found")) }
}

fn empty(method: &str) -> AuthRequest {
    AuthRequest { method: method.to_owned(), ..AuthRequest::default() }
}

fn list(answer: &Value, key: &str) -> Vec<Value> {
    answer.get(key).and_then(Value::as_array).cloned().unwrap_or_default()
}

pub fn chat_key(account_id: &str, channel_id: &str) -> String {
    let digest = Sha256::digest(format!("{account_id}:{channel_id}").as_bytes());
    let mut key: String = digest.iter().map(|byte| format!("{byte:02x}")).collect();
    key.truncate(CHAT_KEY_LENGTH);
    key
}

fn steers_text(c: char) -> bool {
    matches!(c, '\u{200e}' | '\u{200f}' | '\u{061c}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}' | '\u{2028}' | '\u{2029}')
}

pub fn plain_text(text: &str, limit: usize) -> String {
    let plain: String = text.chars().map(|c| if c.is_control() || steers_text(c) { ' ' } else { c }).collect();
    let mut shown = String::new();
    let mut length = 0;
    for c in plain.split_whitespace().collect::<Vec<_>>().join(" ").chars() {
        length += c.len_utf16();
        if length > limit {
            break;
        }
        shown.push(c);
    }
    shown.trim_end().to_owned()
}

pub fn chat_name(name: &str) -> String {
    let shown = plain_text(name, CHAT_NAME_LIMIT);
    if shown.is_empty() { CHAT_NAME_FALLBACK.to_owned() } else { shown }
}

/// The name of a whole server on a card: the same cleaning as a chat name, with its own fallback.
pub fn server_name(name: &str) -> String {
    let shown = plain_text(name, CHAT_NAME_LIMIT);
    if shown.is_empty() { SERVER_NAME_FALLBACK.to_owned() } else { shown }
}

pub async fn supported(account: &dyn CentralAuth) -> Result<bool, ServiceError> {
    let config = optional(account.request_authorized(&format!("{INVITATIONS}/config"), AuthRequest::get(), None).await)?;
    Ok(config.is_some_and(|config| config.get("version").and_then(Value::as_u64).is_some_and(|version| version >= 1)))
}

/// The service can invite a person to a whole server: its answer to `/config` says so.
pub async fn supports_servers(account: &dyn CentralAuth) -> Result<bool, ServiceError> {
    let config = optional(account.request_authorized(&format!("{INVITATIONS}/config"), AuthRequest::get(), None).await)?;
    Ok(config.is_some_and(|config| config.get("serverInvitations").and_then(Value::as_bool) == Some(true)))
}

/// An invitation to the whole server. The owner (or an admin) chooses the role. The service takes the name of the server from its own record.
pub async fn create_server(account: &dyn CentralAuth, host_id: &str, invitation: &Value) -> Result<Value, ServiceError> {
    let path = format!("/v2/remote/hosts/{}/server-invitations", segment(host_id)?);
    account.request_authorized(&path, AuthRequest::json("POST", invitation), None).await
}

/// The invitations to the whole server, from all owners and admins. `None`: the service is too old, or the caller may not read them.
pub async fn sent_server(account: &dyn CentralAuth, host_id: &str) -> Result<Option<Vec<Value>>, ServiceError> {
    let path = format!("/v2/remote/hosts/{}/server-invitations", segment(host_id)?);
    match account.request_authorized(&path, AuthRequest::get(), None).await {
        Err(error) if status(&error) == Some(403) => Ok(None),
        answer => Ok(optional(answer)?.map(|answer| list(&answer, "invitations"))),
    }
}

pub async fn directory(account: &dyn CentralAuth) -> Result<Option<Value>, ServiceError> {
    optional(account.request_authorized("/v2/people", AuthRequest::get(), None).await)
}

/// The list of access, for the owner of the service. `None`: the service has no such list, or the caller is not the owner.
pub async fn people_access(account: &dyn CentralAuth) -> Result<Option<Value>, ServiceError> {
    match account.request_authorized("/v2/people/access", AuthRequest::get(), None).await {
        Err(error) if status(&error) == Some(403) => Ok(None),
        answer => optional(answer),
    }
}

pub async fn set_person_access(account: &dyn CentralAuth, user_id: &str, state: &str) -> Result<(), ServiceError> {
    let path = format!("/v2/people/{}/access", segment(user_id)?);
    account.request_authorized(&path, AuthRequest::json("PUT", &json!({ "state": state })), None).await.map(|_| ())
}

pub async fn set_allow_new(account: &dyn CentralAuth, allow_new: bool) -> Result<(), ServiceError> {
    let body = json!({ "allowNew": allow_new });
    account.request_authorized("/v2/people/access", AuthRequest::json("PUT", &body), None).await.map(|_| ())
}

pub async fn create(account: &dyn CentralAuth, host_id: &str, invitation: &Value) -> Result<Value, ServiceError> {
    let path = format!("/v2/remote/hosts/{}/chat-invitations", segment(host_id)?);
    account.request_authorized(&path, AuthRequest::json("POST", invitation), None).await
}

pub async fn sent(account: &dyn CentralAuth, chat_key: &str) -> Result<Option<Vec<Value>>, ServiceError> {
    let path = format!("{INVITATIONS}/sent?chatKey={}", segment(chat_key)?);
    Ok(optional(account.request_authorized(&path, AuthRequest::get(), None).await)?.map(|answer| list(&answer, "invitations")))
}

pub async fn inbox(account: &dyn CentralAuth) -> Result<Option<Vec<Value>>, ServiceError> {
    // `kinds=server`: an older service ignores it and sends chats only. An older app sends no `kinds` and gets chats only.
    let path = format!("{INVITATIONS}?kinds=chat,server");
    Ok(optional(account.request_authorized(&path, AuthRequest::get(), None).await)?.map(|answer| list(&answer, "invitations")))
}

pub async fn seen(account: &dyn CentralAuth, invite_ids: &[String]) -> Result<(), ServiceError> {
    let body = json!({ "inviteIds": invite_ids });
    account.request_authorized(&format!("{INVITATIONS}/seen"), AuthRequest::json("POST", &body), None).await.map(|_| ())
}

pub async fn accept(account: &dyn CentralAuth, invite_id: &str) -> Result<String, ServiceError> {
    let path = format!("{INVITATIONS}/{}/accept", segment(invite_id)?);
    let accepted = account.request_authorized(&path, empty("POST"), None).await?;
    let host_id = accepted.get("hostId").and_then(Value::as_str).filter(|id| !id.is_empty());
    host_id.map(str::to_owned).ok_or_else(|| ServiceError::new("Invalid accepted remote invitation."))
}

pub async fn decline(account: &dyn CentralAuth, invite_id: &str, block: bool) -> Result<(), ServiceError> {
    let path = format!("{INVITATIONS}/{}/decline", segment(invite_id)?);
    account.request_authorized(&path, AuthRequest::json("POST", &json!({ "block": block })), None).await.map(|_| ())
}

pub async fn blocks(account: &dyn CentralAuth) -> Result<Vec<Value>, ServiceError> {
    Ok(optional(account.request_authorized(&format!("{INVITATIONS}/blocks"), AuthRequest::get(), None).await)?.map_or_else(Vec::new, |answer| list(&answer, "people")))
}

pub async fn unblock(account: &dyn CentralAuth, user_id: &str) -> Result<(), ServiceError> {
    let path = format!("{INVITATIONS}/blocks/{}", segment(user_id)?);
    account.request_authorized(&path, empty("DELETE"), None).await.map(|_| ())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_chat_key_and_a_chat_name_are_those_of_the_contract() {
        assert_eq!(chat_key("acct", "trip"), chat_key("acct", "trip"));
        assert_ne!(chat_key("acct", "trip"), chat_key("other", "trip"));
        assert_eq!(chat_key("acct", "trip").len(), 32);
        assert_eq!(chat_name(" Trip\n to\tRome "), "Trip to Rome");
        assert_eq!(chat_name("\u{7f}"), CHAT_NAME_FALLBACK);
        assert_eq!(chat_name("Trip\u{202e}emoR"), "Trip emoR");
        assert_eq!(chat_name(&"😀".repeat(100)).encode_utf16().count(), 120);
    }

    #[test]
    fn an_id_never_changes_the_path() {
        for bad in ["", "../x", "a/b", "a?b", "a#b", "a%2fb", &"a".repeat(129)] {
            assert!(segment(bad).is_err(), "{bad}");
        }
        assert!(segment("0b6f6d6e-1c1a-4b6f-9a3e-0e8c4c1f2a3b").is_ok());
    }
}
