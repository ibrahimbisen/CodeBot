use super::{Context, Group};
use codebot_app_services::{AppServices, Events, MAIN_WINDOW_FOCUS, ServiceError, chat_invitations};
use codebot_bridge::protocol::RpcError;
use codebot_bridge::server::{Call, Registry};
use codebot_servers::manager::RemoteServerManager;
use serde_json::{Value, json};
use std::collections::HashSet;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

const CHANGED: &str = "chat-invitations:changed";
pub const LIST_EVENT: &str = "list";
const CHECK: Duration = Duration::from_secs(60);
const FOCUS_PAUSE: Duration = Duration::from_secs(15);
const SUPPORT_PAUSE: Duration = Duration::from_secs(600);
const LIST_LIMIT: usize = 200;
const SEEN_LIMIT: usize = 50;
const ID_LIMIT: usize = 128;
const NAME_LIMIT: usize = 120;
const EMAIL_LIMIT: usize = 254;
const URL_LIMIT: usize = 2_048;
const ACCESS_STATES: [&str; 3] = ["allowed", "waiting", "refused"];

pub const GROUP: Group = Group {
    name: "chatInvitations",
    requests: &[
        "people:directory",
        "people:access",
        "people:set-access",
        "people:set-allow-new",
        "chat-invitations:list",
        "chat-invitations:seen",
        "chat-invitations:accept",
        "chat-invitations:decline",
        "chat-invitations:blocks",
        "chat-invitations:unblock",
        "chat-invitations:server",
    ],
    remote: &[],
    events: &[CHANGED],
    register,
};

#[derive(Default)]
struct State {
    account: Option<String>,
    supported: bool,
    unsupported_at: Option<Instant>,
    asked_at: Option<Instant>,
    read: bool,
    list: Vec<Value>,
}

pub struct Inbox {
    services: AppServices,
    state: Mutex<State>,
    turn: tokio::sync::Mutex<()>,
    asked: AtomicBool,
    events: Arc<Events>,
    changed: Box<dyn Fn() + Send + Sync>,
}

fn text(key: &str) -> String {
    codebot_agent_host::texts::text(key)
}

fn taken_back() -> RpcError {
    rpc(ServiceError::with_reference(text("error.chat.inviteTakenBack"), chat_invitations::INVITE_INVALID))
}

fn rpc(error: ServiceError) -> RpcError {
    let mut answer = RpcError::internal(error.message);
    if let Some(reference) = error.reference {
        answer.data = Some(json!({ "reference": reference }));
    }
    answer
}

fn identifier(value: Option<&Value>) -> Option<String> {
    let id = value?.as_str()?;
    (!id.trim().is_empty() && id.encode_utf16().count() <= ID_LIMIT).then(|| id.to_string())
}

fn now() -> f64 {
    codebot_db::schema::now_millis() as f64
}

impl Inbox {
    fn new(services: AppServices, changed: Box<dyn Fn() + Send + Sync>) -> Arc<Self> {
        Arc::new(Self {
            services,
            state: Mutex::default(),
            turn: tokio::sync::Mutex::default(),
            asked: AtomicBool::new(false),
            events: Arc::default(),
            changed,
        })
    }

    pub fn events(&self) -> &Arc<Events> {
        &self.events
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    async fn account_id(&self) -> Option<String> {
        let user = self.services.account().get_signed_in_user().await.ok()?;
        identifier(user.get("id"))
    }

    fn switch(&self, account: Option<String>) {
        let emptied = {
            let mut state = self.state();
            if state.account == account {
                return;
            }
            let emptied = !state.list.is_empty();
            *state = State { account, ..State::default() };
            emptied
        };
        if emptied {
            (self.changed)();
        }
    }

    fn keep(&self, account: &str, supported: bool, list: Vec<Value>) {
        let changed = {
            let mut state = self.state();
            if state.account.as_deref() != Some(account) {
                return;
            }
            let changed = state.list != list || state.supported != supported;
            state.supported = supported;
            state.unsupported_at = (!supported).then(Instant::now);
            state.read = true;
            state.list = list.clone();
            changed
        };
        if changed {
            (self.changed)();
        }
        self.events.publish(LIST_EVENT, &json!([list]));
    }

    fn drop_one(&self, account: &str, invite_id: &str) {
        let changed = {
            let mut state = self.state();
            let before = state.list.len();
            if state.account.as_deref() == Some(account) {
                state.list.retain(|invitation| invitation["inviteId"] != invite_id);
            }
            before != state.list.len()
        };
        if changed {
            (self.changed)();
        }
    }

    async fn clean(&self, list: Vec<Value>) -> Vec<Value> {
        let mut kept = Vec::new();
        let mut known = HashSet::new();
        for invitation in list.iter().take(LIST_LIMIT) {
            let from = &invitation["from"];
            let time = |key: &str| invitation[key].as_f64().filter(|at| (0.0..8.64e15).contains(at));
            let (Some(invite_id), Some(host_id), Some(user_id)) = (identifier(invitation.get("inviteId")), identifier(invitation.get("hostId")), identifier(from.get("userId"))) else {
                continue;
            };
            let (Some(created_at), Some(expires_at)) = (time("createdAt"), time("expiresAt").filter(|at| *at > now())) else { continue };
            if !known.insert(invite_id.clone()) {
                continue;
            }
            let name = chat_invitations::plain_text(from["name"].as_str().unwrap_or_default(), NAME_LIMIT);
            let server = invitation["kind"] == "server";
            let role = if invitation["role"] == "admin" { "admin" } else { "member" };
            kept.push(json!({
                "inviteId": invite_id,
                "hostId": host_id,
                "chatName": if server { chat_invitations::server_name(invitation["chatName"].as_str().unwrap_or_default()) } else { chat_invitations::chat_name(invitation["chatName"].as_str().unwrap_or_default()) },
                "from": {
                    "userId": user_id,
                    "name": if name.is_empty() { Value::Null } else { json!(name) },
                    "avatarUrl": self.picture(&from["avatarUrl"]).await,
                },
                "createdAt": created_at as i64,
                "expiresAt": expires_at as i64,
            }));
            if server && let Some(card) = kept.last_mut().and_then(Value::as_object_mut) {
                card.insert("kind".into(), json!("server"));
                card.insert("role".into(), json!(role));
            }
        }
        kept
    }

    async fn picture(&self, value: &Value) -> Value {
        let Some(url) = value.as_str().filter(|url| !url.is_empty()) else { return Value::Null };
        let full = if url.starts_with('/') { self.services.account().resolve_api_url(url).await.unwrap_or_default() } else { url.to_string() };
        let web = full.starts_with("https://") || full.starts_with("http://localhost") || full.starts_with("http://127.0.0.1");
        if web && full.encode_utf16().count() <= URL_LIMIT { json!(full) } else { Value::Null }
    }

    pub async fn refresh(&self) -> Result<(), ServiceError> {
        let _turn = self.turn.lock().await;
        let account = self.account_id().await;
        self.switch(account.clone());
        let Some(account) = account else { return Ok(()) };
        let central = self.services.account();
        let known = {
            let mut state = self.state();
            state.asked_at = Some(Instant::now());
            if state.unsupported_at.is_some_and(|at| at.elapsed() < SUPPORT_PAUSE) {
                return Ok(());
            }
            state.supported
        };
        let supported = known || chat_invitations::supported(central.as_ref()).await?;
        let list = if supported { chat_invitations::inbox(central.as_ref()).await? } else { None };
        let supported = list.is_some();
        let list = self.clean(list.unwrap_or_default()).await;
        if self.account_id().await.as_deref() == Some(account.as_str()) {
            self.keep(&account, supported, list);
        }
        Ok(())
    }

    fn refresh_soon(self: &Arc<Self>) {
        let Ok(runtime) = tokio::runtime::Handle::try_current() else { return };
        if self.asked.swap(true, Ordering::SeqCst) {
            return;
        }
        let this = Arc::clone(self);
        runtime.spawn(async move {
            drop(this.turn.lock().await);
            this.asked.store(false, Ordering::SeqCst);
            this.refresh_quietly().await;
        });
    }

    async fn refresh_quietly(&self) {
        if let Err(error) = self.refresh().await {
            tracing::debug!(reference = error.reference.as_deref().unwrap_or_default(), "The chat invitations were not read.");
        }
    }

    fn account_changed(self: &Arc<Self>, account: &Value) {
        match account["status"].as_str() {
            Some("signed_in") => {
                let id = identifier(account.pointer("/user/id"));
                if id.is_some() && self.state().account != id {
                    self.switch(id);
                    self.refresh_soon();
                }
            }
            Some("signed_out") => self.switch(None),
            _ => {}
        }
    }

    fn focused(self: &Arc<Self>) {
        if self.state().asked_at.is_none_or(|at| at.elapsed() >= FOCUS_PAUSE) {
            self.refresh_soon();
        }
    }

    pub async fn list(&self) -> Value {
        if !self.state().read {
            self.refresh_quietly().await;
        }
        let mut state = self.state();
        let now = now();
        state.list.retain(|invitation| invitation["expiresAt"].as_f64().is_some_and(|at| at > now));
        json!({ "supported": state.supported, "invitations": state.list })
    }

    fn find(&self, invite_id: &str) -> Option<(String, String)> {
        let state = self.state();
        let invitation = state.list.iter().find(|invitation| invitation["inviteId"] == invite_id)?;
        Some((state.account.clone()?, invitation["hostId"].as_str()?.to_string()))
    }

    async fn known(&self, invite_id: &str) -> Result<(String, String), RpcError> {
        if let Some(found) = self.find(invite_id) {
            return Ok(found);
        }
        self.refresh().await.map_err(rpc)?;
        self.find(invite_id).ok_or_else(taken_back)
    }

    pub async fn accept(self: &Arc<Self>, manager: &RemoteServerManager, invite_id: &str) -> Result<Value, RpcError> {
        let (account, host_id) = self.known(invite_id).await?;
        let accepted = manager.accept_chat_invitation(invite_id, &host_id, &account).await;
        if accepted.is_ok() {
            self.drop_one(&account, invite_id);
        }
        self.refresh_soon();
        let server_id = accepted.map_err(|failure| rpc(codebot_servers::service::service_error(failure)))?;
        Ok(json!({ "serverId": server_id }))
    }

    pub async fn decline(self: &Arc<Self>, invite_id: &str, block: bool) -> Result<Value, RpcError> {
        let account = self.account_id().await.unwrap_or_default();
        let declined = chat_invitations::decline(self.services.account().as_ref(), invite_id, block).await;
        let gone = declined.as_ref().is_err_and(|error| chat_invitations::status(error) == Some(404));
        if declined.is_ok() || gone {
            self.drop_one(&account, invite_id);
        }
        self.refresh_soon();
        match declined {
            Err(error) if !gone || block => Err(rpc(error)),
            _ => Ok(Value::Null),
        }
    }

    async fn seen(&self, invite_ids: Vec<String>) {
        let known: Vec<String> = invite_ids.into_iter().filter(|id| self.find(id).is_some()).collect();
        if !known.is_empty()
            && let Err(error) = chat_invitations::seen(self.services.account().as_ref(), &known).await
        {
            tracing::debug!(reference = error.reference.as_deref().unwrap_or_default(), "The chat invitations were not marked as seen.");
        }
    }

    async fn directory(&self) -> Result<Value, RpcError> {
        let Some(mut directory) = chat_invitations::directory(self.services.account().as_ref()).await.map_err(rpc)? else {
            return Ok(json!({ "scope": "none", "people": [], "truncated": false }));
        };
        for person in directory.get_mut("people").and_then(Value::as_array_mut).into_iter().flatten() {
            let picture = self.picture(&person["avatarUrl"]).await;
            if let Some(person) = person.as_object_mut() {
                person.insert("avatarUrl".into(), picture);
            }
        }
        Ok(directory)
    }
}

impl Inbox {
    async fn access(&self) -> Result<Value, RpcError> {
        let Some(mut access) = chat_invitations::people_access(self.services.account().as_ref()).await.map_err(rpc)? else {
            return Ok(json!({ "supported": false, "people": [], "truncated": false }));
        };
        for person in access.get_mut("people").and_then(Value::as_array_mut).into_iter().flatten() {
            let picture = self.picture(&person["avatarUrl"]).await;
            if let Some(person) = person.as_object_mut() {
                person.insert("avatarUrl".into(), picture);
            }
        }
        Ok(access)
    }

    async fn set_access(&self, user_id: &str, state: &str) -> Result<Value, RpcError> {
        chat_invitations::set_person_access(self.services.account().as_ref(), user_id, state).await.map_err(rpc)?;
        (self.changed)();
        Ok(Value::Null)
    }

    async fn set_allow_new(&self, allow_new: bool) -> Result<Value, RpcError> {
        chat_invitations::set_allow_new(self.services.account().as_ref(), allow_new).await.map_err(rpc)?;
        Ok(Value::Null)
    }
}

pub fn inbox(context: &Context) -> Arc<Inbox> {
    struct Shared(Arc<Inbox>);
    let shared = context.shared(|context| {
        let windows = context.clone();
        let inbox = Inbox::new(context.services.clone(), Box::new(move || windows.emit_to_main_window(CHANGED, Value::Null)));
        if context.local_server_child.is_none() {
            watch(&inbox);
        }
        Shared(inbox)
    });
    Arc::clone(&shared.0)
}

fn watch(inbox: &Arc<Inbox>) {
    let account = Arc::downgrade(inbox);
    inbox
        .services
        .account_events()
        .subscribe(move |name, args| {
            if let Some(inbox) = account.upgrade().filter(|_| name == "changed") {
                inbox.account_changed(&args[0]);
            }
        })
        .keep();
    let servers = Arc::downgrade(inbox);
    inbox
        .services
        .server_events()
        .subscribe(move |name, _| {
            if let Some(inbox) = servers.upgrade().filter(|_| name == "directoryInvalidated") {
                inbox.refresh_soon();
            }
        })
        .keep();
    let shell = Arc::downgrade(inbox);
    inbox
        .services
        .shell_events()
        .subscribe(move |name, args| {
            if let Some(inbox) = shell.upgrade().filter(|_| name == MAIN_WINDOW_FOCUS && args[0] == true) {
                inbox.focused();
            }
        })
        .keep();
    let Ok(runtime) = tokio::runtime::Handle::try_current() else { return };
    let timer = Arc::downgrade(inbox);
    runtime.spawn(async move {
        while let Some(inbox) = timer.upgrade() {
            inbox.refresh_quietly().await;
            drop(inbox);
            tokio::time::sleep(CHECK).await;
        }
    });
}

fn input(call: &Call) -> Value {
    match &call.params {
        Value::Array(list) => list.first().cloned().unwrap_or(Value::Null),
        other => other.clone(),
    }
}

fn invalid(message: &str) -> RpcError {
    RpcError::invalid_params(message)
}

fn register(registry: &mut Registry, context: &Context) {
    let shared = inbox(context);
    let this = Arc::clone(&shared);
    registry.register("people:directory", move |_call| {
        let this = Arc::clone(&this);
        async move { this.directory().await }
    });
    let this = Arc::clone(&shared);
    registry.register("people:access", move |_call| {
        let this = Arc::clone(&this);
        async move { this.access().await }
    });
    let this = Arc::clone(&shared);
    registry.register("people:set-access", move |call| {
        let this = Arc::clone(&this);
        async move {
            let value = input(&call);
            let user_id = identifier(value.get("userId")).ok_or_else(|| invalid("Provide a valid person."))?;
            let state = value["access"].as_str().filter(|state| ACCESS_STATES.contains(state)).ok_or_else(|| invalid("Provide a valid state."))?;
            this.set_access(&user_id, state).await
        }
    });
    let this = Arc::clone(&shared);
    registry.register("people:set-allow-new", move |call| {
        let this = Arc::clone(&this);
        async move {
            let allow_new = input(&call)["allowNew"].as_bool().ok_or_else(|| invalid("Provide a valid choice."))?;
            this.set_allow_new(allow_new).await
        }
    });
    let this = Arc::clone(&shared);
    registry.register("chat-invitations:list", move |_call| {
        let this = Arc::clone(&this);
        async move { Ok(this.list().await) }
    });
    let this = Arc::clone(&shared);
    registry.register("chat-invitations:seen", move |call| {
        let this = Arc::clone(&this);
        async move {
            let value = input(&call);
            let ids: Option<Vec<String>> = value["inviteIds"].as_array().and_then(|ids| ids.iter().map(|id| identifier(Some(id))).collect());
            let ids = ids.filter(|ids| (1..=SEEN_LIMIT).contains(&ids.len())).ok_or_else(|| invalid("Provide valid invitations."))?;
            this.seen(ids).await;
            Ok(Value::Null)
        }
    });
    let this = Arc::clone(&shared);
    let servers = super::servers::app_servers(context);
    registry.register("chat-invitations:accept", move |call| {
        let (this, servers) = (Arc::clone(&this), Arc::clone(&servers));
        async move {
            let invite_id = identifier(input(&call).get("inviteId")).ok_or_else(|| invalid("Provide a valid invitation."))?;
            let manager = servers.ready().await;
            this.accept(&manager, &invite_id).await
        }
    });
    let this = Arc::clone(&shared);
    registry.register("chat-invitations:decline", move |call| {
        let this = Arc::clone(&this);
        async move {
            let value = input(&call);
            let invite_id = identifier(value.get("inviteId")).ok_or_else(|| invalid("Provide a valid invitation."))?;
            let block = value["block"].as_bool().ok_or_else(|| invalid("Provide a valid invitation."))?;
            this.decline(&invite_id, block).await
        }
    });
    let this = Arc::clone(&shared);
    let servers = super::servers::app_servers(context);
    registry.register("chat-invitations:server", move |call| {
        let (this, servers) = (Arc::clone(&this), Arc::clone(&servers));
        async move {
            let value = input(&call);
            let server_id = identifier(value.get("serverId")).ok_or_else(|| invalid("Provide a valid server."))?;
            let action = value["action"].as_str().filter(|action| ["list", "invite"].contains(action)).ok_or_else(|| invalid("Provide a valid request."))?;
            if action == "invite" {
                let role = value["role"].as_str().filter(|role| ["member", "admin"].contains(role));
                let user = identifier(value.get("userId")).is_some() && value.get("email").is_none();
                let email = value["email"].as_str().is_some_and(|email| !email.trim().is_empty() && email.encode_utf16().count() <= EMAIL_LIMIT) && value.get("userId").is_none();
                if role.is_none() || !(user || email) {
                    return Err(invalid("Provide a valid person and role."));
                }
            }
            let manager = servers.ready().await;
            let answer = manager.server_invitations(&server_id, &value).await.map_err(|failure| rpc(codebot_servers::service::service_error(failure)))?;
            this.refresh_soon();
            Ok(answer)
        }
    });
    let this = Arc::clone(&shared);
    registry.register("chat-invitations:blocks", move |_call| {
        let this = Arc::clone(&this);
        async move {
            let people = chat_invitations::blocks(this.services.account().as_ref()).await.map_err(rpc)?;
            Ok(json!({ "people": people }))
        }
    });
    let this = Arc::clone(&shared);
    registry.register("chat-invitations:unblock", move |call| {
        let this = Arc::clone(&this);
        async move {
            let user_id = identifier(input(&call).get("userId")).ok_or_else(|| invalid("Provide a valid person."))?;
            chat_invitations::unblock(this.services.account().as_ref(), &user_id).await.map_err(rpc)?;
            this.refresh_soon();
            Ok(Value::Null)
        }
    });
}

#[cfg(test)]
#[path = "chat_invitations/tests.rs"]
mod tests;
