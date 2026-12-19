use super::*;
use async_trait::async_trait;
use codebot_app_services::{AuthRequest, CentralAuth};
use std::sync::atomic::AtomicUsize;

const INBOX: &str = "/v2/chat-invitations?kinds=chat,server";

struct Account {
    user: Mutex<Option<String>>,
    old: AtomicBool,
    down: AtomicBool,
    forbidden: AtomicBool,
    list: Mutex<Vec<Value>>,
    calls: Mutex<Vec<String>>,
    late: Mutex<Option<String>>,
}

#[async_trait]
impl CentralAuth for Account {
    async fn get_signed_in_user(&self) -> Result<Value, ServiceError> {
        self.user.lock().unwrap().clone().map(|id| json!({ "id": id, "email": "ann@example.test" })).ok_or_else(|| ServiceError::new("Sign in first."))
    }
    async fn resolve_api_url(&self, path: &str) -> Result<String, ServiceError> {
        Ok(format!("https://account.example.test{path}"))
    }
    async fn request_authorized(&self, path: &str, init: AuthRequest, _: Option<u64>) -> Result<Value, ServiceError> {
        self.calls.lock().unwrap().push(format!("{} {path} {}", init.method, init.body.unwrap_or_default()).trim().to_string());
        if self.down.load(Ordering::SeqCst) {
            return Err(ServiceError::new("fetch failed"));
        }
        if self.old.load(Ordering::SeqCst) {
            return Err(ServiceError::with_reference("Not found.", "http/404/not_found"));
        }
        if self.forbidden.load(Ordering::SeqCst) && path.starts_with("/v2/people/") {
            return Err(ServiceError::with_reference("Not allowed.", "http/403/remote_permission_denied"));
        }
        if let Some(next) = self.late.lock().unwrap().take_if(|_| path == INBOX) {
            *self.user.lock().unwrap() = Some(next);
        }
        Ok(match path {
            "/v2/chat-invitations/config" => json!({ "version": 1, "email": true }),
            INBOX => json!({ "invitations": *self.list.lock().unwrap() }),
            "/v2/people" => json!({ "scope": "known", "truncated": false, "people": [{ "userId": "bob", "email": "bob@example.test", "avatarUrl": "/v2/pictures/1" }] }),
            "/v2/people/access" => json!({ "people": [{ "userId": "bob", "email": "bob@example.test", "access": "waiting", "avatarUrl": "/v2/pictures/1" }] }),
            "/v2/chat-invitations/blocks" => json!({ "people": [{ "userId": "eve", "name": "Eve" }] }),
            _ => Value::Null,
        })
    }
}

fn card(id: &str) -> Value {
    json!({
        "inviteId": id, "hostId": "host-1", "chatName": "Trip",
        "from": { "userId": "bob", "name": "Bob", "avatarUrl": "/v2/pictures/1" },
        "createdAt": 1, "expiresAt": now() + 60_000.0,
    })
}

fn world() -> (Arc<Account>, Arc<Inbox>, Arc<AtomicUsize>) {
    let account = Arc::new(Account {
        user: Mutex::new(Some("ann".into())),
        old: AtomicBool::default(),
        down: AtomicBool::default(),
        forbidden: AtomicBool::default(),
        list: Mutex::new(vec![card("one")]),
        calls: Mutex::default(),
        late: Mutex::default(),
    });
    let services = AppServices::default();
    services.install_account(account.clone());
    let changes = Arc::new(AtomicUsize::new(0));
    let counter = Arc::clone(&changes);
    let inbox = Inbox::new(services, Box::new(move || {
        counter.fetch_add(1, Ordering::SeqCst);
    }));
    (account, inbox, changes)
}

fn ids(list: &Value) -> Vec<&str> {
    list["invitations"].as_array().unwrap().iter().map(|card| card["inviteId"].as_str().unwrap()).collect()
}

#[tokio::test]
async fn the_list_is_read_once_and_only_a_change_is_told() {
    let (account, inbox, changes) = world();
    let list = inbox.list().await;
    assert_eq!((list["supported"].as_bool(), ids(&list)), (Some(true), vec!["one"]));
    assert_eq!(list["invitations"][0]["from"]["avatarUrl"], "https://account.example.test/v2/pictures/1");
    let calls = account.calls.lock().unwrap().len();
    inbox.list().await;
    assert_eq!(account.calls.lock().unwrap().len(), calls, "the list comes from memory");
    inbox.refresh().await.unwrap();
    assert_eq!(changes.load(Ordering::SeqCst), 1, "the same list is not a change");
    account.down.store(true, Ordering::SeqCst);
    assert!(inbox.refresh().await.is_err());
    assert_eq!(ids(&inbox.list().await), ["one"], "a failed read keeps the list");
}

#[tokio::test]
async fn a_bad_card_is_dropped_and_its_text_cannot_lie() {
    let (account, inbox, _) = world();
    let mut old = card("old");
    old["expiresAt"] = json!(5);
    let mut odd = card("odd");
    odd["chatName"] = json!("Trip\u{202e}\n\u{7}emoR");
    odd["from"]["name"] = json!("\u{202e}");
    odd["from"]["avatarUrl"] = json!("javascript:alert(1)");
    odd["extra"] = json!("secret");
    *account.list.lock().unwrap() = vec![old, odd, json!({ "inviteId": "x" }), json!(null), card("one"), card("one")];
    let list = inbox.list().await;
    assert_eq!(ids(&list), ["odd", "one"]);
    let shown = &list["invitations"][0];
    assert_eq!((&shown["chatName"], &shown["from"]["name"], &shown["from"]["avatarUrl"], &shown["extra"]), (&json!("Trip emoR"), &Value::Null, &Value::Null, &Value::Null));
}

#[tokio::test]
async fn an_invitation_to_a_whole_server_keeps_its_kind_and_the_role_and_asks_for_servers() {
    let (account, inbox, _) = world();
    let mut server = card("srv");
    server["kind"] = json!("server");
    server["role"] = json!("admin");
    server["chatName"] = json!("Studio\u{202e}");
    let mut odd = card("odd");
    odd["kind"] = json!("server");
    odd["role"] = json!("owner");
    odd["chatName"] = json!("");
    *account.list.lock().unwrap() = vec![server, odd, card("one")];
    let list = inbox.list().await;
    assert!(account.calls.lock().unwrap().contains(&format!("GET {INBOX}")), "{:?}", account.calls.lock().unwrap());
    let shown = &list["invitations"];
    assert_eq!((&shown[0]["kind"], &shown[0]["role"], &shown[0]["chatName"]), (&json!("server"), &json!("admin"), &json!("Studio")));
    assert_eq!((&shown[1]["kind"], &shown[1]["role"], &shown[1]["chatName"]), (&json!("server"), &json!("member"), &json!("Server")), "a role that is not known is shown as member");
    assert!(shown[2].get("kind").is_none() && shown[2].get("role").is_none(), "a chat keeps its old shape");
}

#[tokio::test]
async fn an_old_account_service_is_asked_rarely_and_shows_nothing() {
    let (account, inbox, changes) = world();
    account.old.store(true, Ordering::SeqCst);
    assert_eq!(inbox.list().await, json!({ "supported": false, "invitations": [] }));
    for _ in 0..3 {
        inbox.refresh().await.unwrap();
    }
    assert_eq!(account.calls.lock().unwrap().len(), 1);
    assert_eq!(changes.load(Ordering::SeqCst), 0);
    assert_eq!(inbox.directory().await.unwrap()["scope"], "none");
    assert!(inbox.known("one").await.unwrap_err().message.contains("taken back"));
}

#[tokio::test]
async fn the_cards_of_one_account_never_show_for_the_next() {
    let (account, inbox, changes) = world();
    inbox.refresh().await.unwrap();
    inbox.account_changed(&json!({ "status": "signed_out" }));
    assert!(inbox.state().list.is_empty() && changes.load(Ordering::SeqCst) == 2, "a sign-out clears the cards at once");
    *account.late.lock().unwrap() = Some("carl".into());
    inbox.refresh().await.unwrap();
    assert!(inbox.state().list.is_empty(), "a late answer for the account before is dropped");
    inbox.refresh().await.unwrap();
    assert_eq!(inbox.state().account.as_deref(), Some("carl"));
}

#[tokio::test]
async fn a_declined_card_goes_away_and_seen_names_only_known_cards() {
    let (account, inbox, _) = world();
    inbox.refresh().await.unwrap();
    inbox.seen(vec!["one".into(), "other".into()]).await;
    assert!(account.calls.lock().unwrap().last().unwrap().ends_with(r#"{"inviteIds":["one"]}"#));
    account.list.lock().unwrap().clear();
    inbox.decline("one", true).await.unwrap();
    assert!(inbox.state().list.is_empty());
    assert!(account.calls.lock().unwrap().iter().any(|call| call == r#"POST /v2/chat-invitations/one/decline {"block":true}"#));
    inbox.decline("one", true).await.expect("a person can be blocked after the card is gone");
    let error = inbox.known("one").await.unwrap_err();
    assert_eq!(error.data, Some(json!({ "reference": "http/404/invite_invalid" })), "the card reads this code");
    assert_eq!(inbox.directory().await.unwrap()["people"][0]["avatarUrl"], "https://account.example.test/v2/pictures/1");
}

#[tokio::test]
async fn the_owner_reads_and_changes_the_access_and_the_others_get_an_empty_list() {
    let (account, inbox, changes) = world();
    let access = inbox.access().await.unwrap();
    assert_eq!((access["people"][0]["access"].as_str(), access["people"][0]["avatarUrl"].as_str()), (Some("waiting"), Some("https://account.example.test/v2/pictures/1")));
    assert_eq!(inbox.set_access("bob", "allowed").await.unwrap(), Value::Null);
    assert!(account.calls.lock().unwrap().contains(&r#"PUT /v2/people/bob/access {"state":"allowed"}"#.to_string()), "{:?}", account.calls.lock().unwrap());
    assert_eq!(changes.load(Ordering::SeqCst), 1);
    assert_eq!(inbox.set_allow_new(true).await.unwrap(), Value::Null);
    assert!(account.calls.lock().unwrap().contains(&r#"PUT /v2/people/access {"allowNew":true}"#.to_string()), "{:?}", account.calls.lock().unwrap());
    account.forbidden.store(true, Ordering::SeqCst);
    assert_eq!(inbox.access().await.unwrap(), json!({ "supported": false, "people": [], "truncated": false }));
    assert!(inbox.set_access("bob", "allowed").await.is_err());
    assert!(inbox.set_allow_new(true).await.is_err());
    account.forbidden.store(false, Ordering::SeqCst);
    account.old.store(true, Ordering::SeqCst);
    assert_eq!(inbox.access().await.unwrap()["supported"], false);
}
