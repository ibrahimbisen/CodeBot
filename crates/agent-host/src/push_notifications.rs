use crate::host::AgentHost;
use crate::notification_text::Translator;
use crate::reply_notifications::content::{self, Channel, Levels, Preview, str_of};
use hmac::{Hmac, Mac};
use serde_json::{Map, Value, json};
use sha2::Sha256;
use std::collections::HashSet;
use std::future::Future;
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::{Arc, Mutex, PoisonError, Weak};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

pub const PUSH_NOTIFICATION_FILE: &str = "codebot-push-notifications-v1.json";
const THREADS_CAPABILITY: &str = "push-notification-threads-v1";
const WORKFLOWS_CAPABILITY: &str = "push-notification-workflows-v1";
/// `DESKTOP_USE_MS`: a use of another client, or of the host computer, this recent keeps the phone quiet.
pub const DESKTOP_USE_MS: u64 = 30 * 1000;
const CHANNEL_ATTENTION_CAPABILITY: &str = "channel-attention-v1";
const ANSWER_PAGE_SIZE: i64 = 20;
const HELD_EVENT_MS: u64 = 5 * 60 * 1000;
const HELD_EVENT_LIMIT: usize = 20;
const HELD_FLUSH_DELAY: Duration = Duration::from_secs(3);
const RESEND_DELAYS: [Duration; 2] = [Duration::from_secs(10), Duration::from_secs(60)];
/// The account service has no push route or no push keys (404, 501, 503): send no push for this long.
const UNAVAILABLE_PAUSE_MS: u64 = 6 * 60 * 60 * 1000;
const SEALED_LIMIT: usize = 3_600;
const REGISTRATION_LIMIT: usize = 500;
const SECRET_BYTES: usize = 32;
const NONCE_BYTES: usize = 16;
const TAG_BYTES: usize = 16;
const BLOCK_BYTES: usize = 32;
const SHORT_TITLE: usize = 64;
const SOUNDS: [&str; 7] = ["codebot", "warm", "mech", "bubble", "press", "default", "none"];
const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";

pub type Sent<'a> = Pin<Box<dyn Future<Output = Result<&'static str, String>> + Send + 'a>>;
pub type Later<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

pub trait PushPorts: Send + Sync {
    fn member_active(&self, member_id: &str) -> bool;
    /// `hiddenAgentIds(protocol, capabilities, memberId)` over `agents` (the `listAgents()` of the event).
    fn hidden_agents(&self, member_id: &str, protocol: i64, agents: &[Value]) -> HashSet<String>;
    /// The agent is in `hidden_agents` only because the member reads some of its chats: the member may still be told
    /// about this chat when the client has the capability and the chat is one of them. The default: never.
    fn chat_open(&self, _member_id: &str, _agent_id: &str, _thread_id: Option<&str>, _agents: &[Value], _sharing: bool) -> bool {
        false
    }
    fn member_levels(&self, member_id: &str) -> (Option<String>, Levels);
    /// `lastUseElsewhere(memberId, sessionId)`: the newest Team API use (ms) of the member's other sessions.
    fn last_use_elsewhere(&self, member_id: &str, session_id: &str) -> Option<u64>;
    /// `atHostComputer(memberId, event)`: the member is the owner and uses the host computer, which shows the event.
    fn at_host_computer<'a>(&'a self, member_id: &'a str, event: Option<&'a Value>) -> Later<'a, bool>;
    fn at_host_computer_for_people<'a>(&'a self, _member_id: &'a str) -> Later<'a, bool> {
        Box::pin(async { false })
    }
    /// `workflowDetail(workflowId)`: the graph and the title, `None` for a missing workflow or one of a newer app.
    fn workflow_detail<'a>(&'a self, workflow_id: &'a str) -> Later<'a, Option<(Value, String)>>;
    /// `workflowAllows(viewer, graph, need)`.
    fn workflow_allows(&self, member_id: &str, protocol: i64, agents: &[Value], graph: &Value, need: &str) -> bool;
    fn send(&self, request: Value) -> Sent<'_>;
    /// The shown name of a member of this host (for the push of a direct message). The default: none.
    fn member_name(&self, _member_id: &str) -> Option<String> {
        None
    }
}

/// `liveActivityShows(sessionId, subject, alert, startedAt)`: the phone's Live Activity shows the event, so no
/// notification goes.
pub trait LiveActivityShows: Send + Sync {
    /// `alert`: the sound of the notification that the Live Activity shows in its place (`None`: no alert).
    fn shows<'a>(&'a self, session_id: &'a str, subject: &'a Subject, alert: Option<String>, started_at_ms: Option<u64>) -> Later<'a, bool>;
}

/// `PushNotificationSubject`.
#[derive(Debug, Clone)]
pub struct Subject {
    pub agent_id: String,
    pub kind: &'static str,
    pub side_thread: bool,
}

pub struct Viewer {
    pub member_id: String,
    pub protocol: i64,
    pub capabilities: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GuestChat {
    pub host_id: String,
    pub channel_id: String,
}

pub type GuestLevel = Arc<dyn Fn(&str) -> Option<String> + Send + Sync>;
pub type GuestUse = Arc<dyn Fn(&str, &str) -> Option<u64> + Send + Sync>;

#[derive(Clone)]
pub struct GuestDoor {
    pub level: GuestLevel,
    pub last_use: GuestUse,
}

#[derive(Clone, PartialEq)]
struct Stored {
    session_id: String,
    member_id: String,
    protocol: i64,
    capabilities: Vec<String>,
    thread_replies: Option<bool>,
    android: bool,
    guest: Option<GuestChat>,
    value: Map<String, Value>,
}

impl Stored {
    fn to_json(&self) -> Value {
        let mut entry = Map::new();
        entry.insert("sessionId".into(), json!(self.session_id));
        entry.insert("memberId".into(), json!(self.member_id));
        entry.insert("protocol".into(), json!(self.protocol));
        entry.insert("capabilities".into(), json!(self.capabilities));
        if let Some(replies) = self.thread_replies {
            entry.insert("threadReplies".into(), json!(replies));
        }
        if self.android {
            entry.insert("platform".into(), json!("android"));
        }
        if let Some(guest) = &self.guest {
            entry.insert("guestChat".into(), json!({ "hostId": guest.host_id, "channelId": guest.channel_id }));
        }
        entry.insert("value".into(), Value::Object(self.value.clone()));
        Value::Object(entry)
    }

    fn text(&self, key: &str) -> Option<&str> {
        self.value.get(key).and_then(Value::as_str)
    }

    fn away(&self) -> bool {
        self.value.get("away") == Some(&Value::Bool(true))
    }

    fn preview(&self) -> bool {
        self.value.get("preview") == Some(&Value::Bool(true))
    }

    fn token(&self) -> Option<&str> {
        self.text("token")
    }

    /// iOS without a token (a phone that only has a Live Activity) gets no notification.
    fn has_target(&self) -> bool {
        self.android || self.token().is_some()
    }

    fn sound(&self) -> Option<String> {
        self.text("sound").filter(|sound| *sound != "none").map(str::to_string)
    }
}

#[derive(Clone)]
pub(crate) struct Keys {
    pub(crate) seal: [u8; 32],
    pub(crate) tag: [u8; 32],
}

struct Registration {
    id: u64,
    stored: Stored,
    capabilities: HashSet<String>,
    keys: Keys,
    connected: bool,
    held: Vec<(Value, u64)>,
    flushing: bool,
}

#[derive(Default)]
struct State {
    running: bool,
    next_id: u64,
    registrations: Vec<Registration>,
}

impl State {
    fn find(&self, session_id: &str) -> Option<&Registration> {
        self.registrations.iter().find(|registration| registration.stored.session_id == session_id)
    }

    fn find_mut(&mut self, session_id: &str) -> Option<&mut Registration> {
        self.registrations.iter_mut().find(|registration| registration.stored.session_id == session_id)
    }

    fn by_id(&self, id: u64) -> Option<&Registration> {
        self.registrations.iter().find(|registration| registration.id == id)
    }
}

pub struct PushNotifications {
    host: Weak<AgentHost>,
    runtime: tokio::runtime::Handle,
    ports: Arc<dyn PushPorts>,
    path: PathBuf,
    state: Mutex<State>,
    saved: Mutex<Vec<Value>>,
    writes: tokio::sync::Mutex<()>,
    /// `#computerInput`: the last input at another computer of a member (`computer-activity-v1`), per session.
    computer_input: Mutex<std::collections::HashMap<String, (String, u64)>>,
    live: std::sync::OnceLock<Arc<dyn LiveActivityShows>>,
    guest_doors: Mutex<std::collections::HashMap<String, GuestDoor>>,
    /// The time (ms) until which no push goes, because the account service cannot send one: for iPhones, and for
    /// Android phones (a service can have the key of one platform only).
    unavailable_until_ms: [std::sync::atomic::AtomicU64; 2],
}

pub(crate) fn now_ms() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |elapsed| elapsed.as_millis() as u64)
}

pub(crate) fn hmac(key: &[u8], parts: &[&[u8]]) -> [u8; 32] {
    let mut mac = <Hmac<Sha256> as Mac>::new_from_slice(key).expect("HMAC takes any key size");
    for part in parts {
        mac.update(part);
    }
    mac.finalize().into_bytes().into()
}

fn keys(secret: &[u8]) -> Keys {
    Keys {
        seal: hmac(secret, &[b"codebot push notification seal"]),
        tag: hmac(secret, &[b"codebot push notification tag"]),
    }
}

pub(crate) fn base64_url(bytes: &[u8]) -> String {
    let mut text = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let a = chunk[0];
        let b = chunk.get(1).copied();
        let c = chunk.get(2).copied();
        text.push(ALPHABET[(a >> 2) as usize] as char);
        text.push(ALPHABET[(((a & 3) << 4) | (b.unwrap_or(0) >> 4)) as usize] as char);
        if let Some(b) = b {
            text.push(ALPHABET[(((b & 15) << 2) | (c.unwrap_or(0) >> 6)) as usize] as char);
        }
        if let Some(c) = c {
            text.push(ALPHABET[(c & 63) as usize] as char);
        }
    }
    text
}

pub(crate) fn decode_bytes(value: &str) -> Option<Vec<u8>> {
    if value.len() % 4 == 1 {
        return None;
    }
    let mut bytes = Vec::with_capacity(value.len() * 3 / 4);
    let (mut buffer, mut bits) = (0u32, 0u32);
    for character in value.bytes() {
        let index = ALPHABET.iter().position(|known| *known == character)? as u32;
        buffer = (buffer << 6) | index;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            bytes.push(((buffer >> bits) & 0xff) as u8);
        }
        buffer &= (1 << bits) - 1;
    }
    Some(bytes)
}

pub(crate) fn seal(text: &str, keys: &Keys, nonce: &[u8; NONCE_BYTES]) -> String {
    let plain = text.as_bytes();
    let mut body = Vec::with_capacity(NONCE_BYTES + plain.len() + TAG_BYTES);
    body.extend_from_slice(nonce);
    for (block, chunk) in plain.chunks(BLOCK_BYTES).enumerate() {
        let stream = hmac(&keys.seal, &[nonce, &(block as u32).to_be_bytes()]);
        body.extend(chunk.iter().zip(stream.iter()).map(|(byte, key)| byte ^ key));
    }
    let tag = hmac(&keys.tag, &[&body]);
    body.extend_from_slice(&tag[..TAG_BYTES]);
    base64_url(&body)
}

pub(crate) fn nonce() -> [u8; NONCE_BYTES] {
    let mut bytes = [0u8; NONCE_BYTES];
    if getrandom::fill(&mut bytes).is_err() {
        bytes.copy_from_slice(uuid::Uuid::new_v4().as_bytes());
    }
    bytes
}

fn js_slice(text: &str, limit: usize) -> String {
    let mut units = 0;
    let mut end = 0;
    for (index, character) in text.char_indices() {
        units += character.len_utf16();
        if units > limit {
            break;
        }
        end = index + character.len_utf8();
    }
    text[..end].to_string()
}

fn one_of(value: Option<&Value>, known: &[&str]) -> bool {
    value.and_then(Value::as_str).is_some_and(|text| known.contains(&text))
}

fn nullable_number(value: Option<&Value>) -> bool {
    matches!(value, Some(Value::Null) | Some(Value::Number(_)))
}

fn read_registration(value: &Value, android: bool) -> Option<Map<String, Value>> {
    let record = value.as_object()?;
    let text = |key: &str| record.get(key).and_then(Value::as_str);
    text("serverId")?;
    text("secret")?;
    text("locale")?;
    if !one_of(record.get("level"), &["all", "needs-me"]) || !one_of(record.get("sound"), &SOUNDS) {
        return None;
    }
    if !record.get("away").is_some_and(Value::is_boolean) || !record.get("preview").is_some_and(Value::is_boolean) {
        return None;
    }
    if !nullable_number(record.get("mutedUntil")) {
        return None;
    }
    let mut keys = vec!["serverId", "token", "secret", "locale", "away", "level", "mutedUntil", "preview", "sound"];
    if android {
        text("token")?;
    } else {
        if !matches!(record.get("token"), Some(Value::Null) | Some(Value::String(_))) {
            return None;
        }
        if !one_of(record.get("environment"), &["production", "development"]) || !nullable_number(record.get("liveActivityStartedAt")) {
            return None;
        }
        keys = vec![
            "serverId",
            "token",
            "environment",
            "secret",
            "locale",
            "away",
            "level",
            "mutedUntil",
            "preview",
            "sound",
            "liveActivityStartedAt",
        ];
    }
    Some(keys.into_iter().map(|key| (key.to_string(), record.get(key).cloned().unwrap_or(Value::Null))).collect())
}

fn decode_file(parsed: &Value) -> Vec<Stored> {
    if parsed.get("version") != Some(&json!(1)) {
        return Vec::new();
    }
    let Some(entries) = parsed.get("registrations").and_then(Value::as_array) else { return Vec::new() };
    entries
        .iter()
        .filter_map(|entry| {
            let session_id = str_of(entry, "sessionId")?.to_string();
            let member_id = str_of(entry, "memberId")?.to_string();
            let protocol = entry.get("protocol")?.as_f64()? as i64;
            let capabilities = entry
                .get("capabilities")?
                .as_array()?
                .iter()
                .map(|capability| capability.as_str().map(str::to_string))
                .collect::<Option<Vec<_>>>()?;
            let thread_replies = entry.get("threadReplies").and_then(Value::as_bool);
            let android = match entry.get("platform") {
                None => false,
                Some(platform) if platform == "android" => true,
                Some(_) => return None,
            };
            let guest = match entry.get("guestChat") {
                None => None,
                Some(chat) => Some(GuestChat { host_id: str_of(chat, "hostId")?.to_string(), channel_id: str_of(chat, "channelId")?.to_string() }),
            };
            let value = read_registration(entry.get("value")?, android)?;
            Some(Stored { session_id, member_id, protocol, capabilities, thread_replies, android, guest, value })
        })
        .collect()
}

pub(crate) fn exclusions(capabilities: &HashSet<String>) -> Value {
    let lacks = |name: &str| !capabilities.contains(name);
    json!({
        "excludeRoutineEvents": lacks("routine-event-markers"),
        "excludeRoutineRunEvents": lacks("routine-run-event-markers"),
        "excludeHostedSiteEvents": lacks("hosted-site-event-markers"),
        "excludeRoutineQuietAnswers": lacks("routine-quiet-answers-v1"),
        "excludeSettingLinks": lacks("setting-link-markers-v1"),
    })
}

fn event_subject(event: &Value, side_thread: bool) -> Option<Subject> {
    if !content::can_notify(event) {
        return None;
    }
    let agent = |value: Option<&Value>| value.and_then(|value| str_of(value, "agentId")).map(str::to_string);
    let subject = |agent_id: String, kind: &'static str, side_thread: bool| Some(Subject { agent_id, kind, side_thread });
    match str_of(event, "type")? {
        "turn-completed" => {
            let kind = if str_of(event, "status") == Some("completed") { "reply" } else { "failed" };
            subject(agent(Some(event))?, kind, side_thread)
        }
        "prompt" => subject(agent(Some(event))?, "input", false),
        "approval" => subject(agent(event.get("approval"))?, "approval", false),
        "browser-takeover-requested" => subject(agent(event.get("request"))?, "browser", false),
        "error" => subject(agent(Some(event))?, "failed", false),
        _ => None,
    }
}

fn held_request(event: &Value) -> Option<(Value, Value)> {
    let pair = |holder: &Value| Some((holder.get("agentId")?.clone(), holder.get("requestId")?.clone()));
    match str_of(event, "type")? {
        "prompt" => pair(event),
        "approval" => pair(event.get("approval")?),
        "browser-takeover-requested" => pair(event.get("request")?),
        _ => None,
    }
}

fn held_event_unseen(event: &Value, snapshot: &Value, reads: &Value, agents: &[Value]) -> Option<bool> {
    let kind = str_of(event, "type");
    if matches!(kind, Some("error" | "thread-turn-completed")) {
        return None;
    }
    // A sign-in wait, a prompt, an approval and a browser step are still unseen.
    if kind != Some("turn-completed") {
        return Some(true);
    }
    let agent_id = str_of(event, "agentId");
    if str_of(event, "status") != Some("completed") {
        let failed = snapshot.get("failedTurns").and_then(Value::as_array).into_iter().flatten().any(|turn| {
            str_of(turn, "agentId") == agent_id && str_of(turn, "turnId") == str_of(event, "turnId")
        });
        return Some(failed);
    }
    let own_thread = agents.iter().find(|agent| str_of(agent, "id") == agent_id).and_then(|agent| str_of(agent, "threadId"));
    if own_thread != str_of(event, "threadId") {
        return None;
    }
    let unread = agent_id.and_then(|id| reads.get(id)).and_then(|read| read.get("unreadCount")).and_then(Value::as_f64);
    Some(unread.unwrap_or(0.0) > 0.0)
}

fn relay_request(stored: &Stored, sealed: String, timestamp: u64) -> Option<Value> {
    let mut request = platform_request(stored, sealed, timestamp)?;
    if let Some(guest) = &stored.guest {
        request["hostId"] = json!(guest.host_id);
    }
    Some(request)
}

fn platform_request(stored: &Stored, sealed: String, timestamp: u64) -> Option<Value> {
    let sound = stored.value.get("sound").filter(|sound| *sound != "none").cloned().unwrap_or(Value::Null);
    let token = stored.token()?;
    if stored.android {
        return Some(json!({
            "platform": "android",
            "push": { "token": token, "sessionId": stored.session_id, "sealed": sealed, "sound": sound, "timestamp": timestamp },
        }));
    }
    let environment = stored.value.get("environment").cloned().unwrap_or(Value::Null);
    Some(json!({
        "platform": "ios",
        "push": {
            "token": token,
            "environment": environment,
            "sessionId": stored.session_id,
            "sealed": sealed,
            "sound": sound,
            "timestamp": timestamp,
        },
    }))
}

struct Target {
    id: u64,
    stored: Stored,
    capabilities: HashSet<String>,
    keys: Keys,
}

impl Target {
    fn of(registration: &Registration) -> Self {
        Self {
            id: registration.id,
            stored: registration.stored.clone(),
            capabilities: registration.capabilities.clone(),
            keys: registration.keys.clone(),
        }
    }
}

/// The delivery of one event (`desktopNotifies`, `hostEvent`, `now` of `#reaches`).
struct Delivery<'a> {
    desktop_notifies: bool,
    host_event: Option<&'a Value>,
    now: u64,
    /// The thread of the event, when it names one (`threadId` of a turn, a prompt, an approval, a browser step).
    thread_id: Option<&'a str>,
}

/// `PROJECT_SHARING_CAPABILITY`.
const PROJECT_SHARING_CAPABILITY: &str = "project-sharing-v1";

/// The thread that an event names.
fn thread_of_event(event: &Value) -> Option<&str> {
    str_of(event, "threadId")
        .or_else(|| event.get("approval").and_then(|approval| str_of(approval, "threadId")))
        .or_else(|| event.get("request").and_then(|request| str_of(request, "threadId")))
}

fn redact_text(text: &str) -> String {
    codebot_runtime::redaction::redact_text(text)
}

impl PushNotifications {
    pub fn new(host: &Arc<AgentHost>, runtime: tokio::runtime::Handle, ports: Arc<dyn PushPorts>, user_data: &std::path::Path) -> Arc<Self> {
        Arc::new(Self {
            host: Arc::downgrade(host),
            runtime,
            ports,
            path: user_data.join(PUSH_NOTIFICATION_FILE),
            state: Mutex::new(State::default()),
            saved: Mutex::new(Vec::new()),
            writes: tokio::sync::Mutex::new(()),
            computer_input: Mutex::new(std::collections::HashMap::new()),
            live: std::sync::OnceLock::new(),
            guest_doors: Mutex::new(std::collections::HashMap::new()),
            unavailable_until_ms: Default::default(),
        })
    }

    fn state(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The Live Activities of the phones (`liveActivityShows`).
    pub fn set_live_activities(&self, live: Arc<dyn LiveActivityShows>) {
        let _ = self.live.set(live);
    }

    pub fn start(self: &Arc<Self>) {
        let stored = match std::fs::read_to_string(&self.path) {
            Ok(text) => serde_json::from_str::<Value>(&text).map(|parsed| decode_file(&parsed)).unwrap_or_default(),
            Err(_) => Vec::new(),
        };
        *self.saved.lock().unwrap_or_else(PoisonError::into_inner) = stored.iter().map(Stored::to_json).collect();
        {
            let mut state = self.state();
            state.running = true;
            for entry in stored {
                if state.find(&entry.session_id).is_none() {
                    Self::add(&mut state, entry, false);
                }
            }
        }
        let Some(host) = self.host.upgrade() else { return };
        let me = Arc::downgrade(self);
        host.services()
            .agent_events()
            .subscribe(move |name, args| {
                if name == crate::channels::people::CHAT_PUSH_EVENT {
                    let (Some(me), Some(message)) = (me.upgrade(), args.get(0)) else { return };
                    me.runtime.clone().spawn(me.deliver_chat_message(message.clone()));
                    return;
                }
                if name != "event" {
                    return;
                }
                let (Some(me), Some(event)) = (me.upgrade(), args.get(0)) else { return };
                me.release_answered(event);
                let event = event.clone();
                me.runtime.clone().spawn(me.deliver(event, None));
            })
            .keep();
        // The direct messages of people (`team-direct-message`) of this host.
        let me = Arc::downgrade(self);
        host.services()
            .host_events()
            .subscribe(move |name, args| {
                if name != DIRECT_PUSH_EVENT {
                    return;
                }
                let (Some(me), Some(event)) = (me.upgrade(), args.get(0)) else { return };
                me.runtime.clone().spawn(me.deliver_direct_message(event.clone()));
            })
            .keep();
        // `signInWaits.on("signInWait", ...)`.
        let me = Arc::downgrade(self);
        host.providers().sign_in_waits().on(Arc::new(move |wait| {
            let Some(me) = me.upgrade() else { return };
            let notice = json!({ "type": "provider-sign-in-wait", "agentId": wait.agent_id, "provider": wait.provider });
            me.runtime.clone().spawn(me.deliver(notice, None));
        }));
    }

    /// `workflowNotices.on("notice", ...)`: a workflow step waits for an approval or has a new result.
    pub fn workflow_notice(self: &Arc<Self>, notice: &Value) {
        let received = json!({ "type": "workflow-notice", "notice": notice });
        self.runtime.spawn(Arc::clone(self).deliver(received, None));
    }

    /// `computerInput(sessionId, memberId, idleSeconds)`: the member's last input at another computer. The answer
    /// says whether the member has a phone for notifications.
    pub fn computer_input(&self, session_id: &str, member_id: &str, idle_seconds: f64) -> bool {
        let now = now_ms();
        {
            let mut input = self.computer_input.lock().unwrap_or_else(PoisonError::into_inner);
            input.retain(|_, (_, at)| now.saturating_sub(*at) < DESKTOP_USE_MS);
            let idle = (idle_seconds * 1_000.0).max(0.0) as u64;
            if idle < DESKTOP_USE_MS {
                input.insert(session_id.to_string(), (member_id.to_string(), now.saturating_sub(idle)));
            } else {
                input.remove(session_id);
            }
        }
        self.state().registrations.iter().any(|registration| registration.stored.member_id == member_id)
    }

    /// `#lastUseElsewhere(memberId, sessionId)`: the Team API use and the computer input of the other sessions.
    fn last_use_elsewhere(&self, member_id: &str, session_id: &str) -> Option<u64> {
        self.ports.last_use_elsewhere(member_id, session_id).max(self.computer_use_elsewhere(member_id, session_id))
    }

    fn computer_use_elsewhere(&self, member_id: &str, session_id: &str) -> Option<u64> {
        let input = self.computer_input.lock().unwrap_or_else(PoisonError::into_inner);
        input
            .iter()
            .filter(|(other, (member, _))| other.as_str() != session_id && member == member_id)
            .map(|(_, (_, at))| *at)
            .max()
    }

    pub fn add_guest_door(&self, channel_id: &str, door: GuestDoor) {
        self.guest_doors.lock().unwrap_or_else(PoisonError::into_inner).insert(channel_id.to_string(), door);
    }

    fn guest_door(&self, channel_id: &str) -> Option<GuestDoor> {
        self.guest_doors.lock().unwrap_or_else(PoisonError::into_inner).get(channel_id).cloned()
    }

    fn add(state: &mut State, stored: Stored, connected: bool) -> bool {
        let Some(secret) = stored.text("secret").and_then(decode_bytes).filter(|secret| secret.len() == SECRET_BYTES) else {
            return false;
        };
        let held = state.find(&stored.session_id).map(|previous| previous.held.clone()).unwrap_or_default();
        state.next_id += 1;
        let registration = Registration {
            id: state.next_id,
            capabilities: stored.capabilities.iter().cloned().collect(),
            keys: keys(&secret),
            stored,
            connected,
            held,
            flushing: false,
        };
        match state.registrations.iter().position(|other| other.stored.session_id == registration.stored.session_id) {
            Some(index) => state.registrations[index] = registration,
            None => state.registrations.push(registration),
        }
        true
    }

    pub fn register(self: &Arc<Self>, session_id: &str, viewer: Viewer, android: bool, value: &Value) -> Result<(), RegisterFailure> {
        self.register_in(session_id, viewer, android, value, None)
    }

    pub fn register_guest(self: &Arc<Self>, session_id: &str, viewer: Viewer, android: bool, value: &Value, guest: GuestChat) -> Result<(), RegisterFailure> {
        self.register_in(session_id, viewer, android, value, Some(guest))
    }

    fn register_in(self: &Arc<Self>, session_id: &str, viewer: Viewer, android: bool, value: &Value, guest: Option<GuestChat>) -> Result<(), RegisterFailure> {
        let value = read_registration(value, android).ok_or(RegisterFailure::Invalid)?;
        let id = {
            let mut state = self.state();
            if !state.running {
                return Ok(());
            }
            let thread_replies = state.find(session_id).and_then(|previous| previous.stored.thread_replies);
            let stored = Stored {
                session_id: session_id.to_string(),
                member_id: viewer.member_id,
                protocol: viewer.protocol,
                capabilities: viewer.capabilities,
                thread_replies,
                android,
                guest: guest.clone(),
                value,
            };
            let token = stored.token().map(str::to_string);
            let away = stored.away();
            if !Self::add(&mut state, stored, true) {
                return Err(RegisterFailure::Secret);
            }
            if let Some(token) = token {
                state.registrations.retain(|other| {
                    other.stored.session_id == session_id || other.stored.token() != Some(token.as_str()) || other.stored.guest != guest
                });
            }
            let registration = state.find_mut(session_id).expect("the registration was just added");
            if !away {
                registration.held.clear();
                registration.flushing = false;
            }
            away.then_some(registration.id)
        };
        if let Some(id) = id {
            self.schedule_flush(id);
        }
        self.save();
        Ok(())
    }

    pub fn set_thread_replies(self: &Arc<Self>, session_id: &str, replies: bool) {
        {
            let mut state = self.state();
            if !state.running {
                return;
            }
            let Some(registration) = state.find_mut(session_id) else { return };
            if registration.stored.thread_replies == Some(replies) {
                return;
            }
            registration.stored.thread_replies = Some(replies);
        }
        self.save();
    }

    pub fn disconnected(self: &Arc<Self>, session_id: &str) {
        let id = {
            let mut state = self.state();
            let Some(registration) = state.find_mut(session_id) else { return };
            registration.connected = false;
            registration.id
        };
        self.schedule_flush(id);
    }

    pub fn reconnected(&self, session_id: &str) {
        let mut state = self.state();
        let Some(registration) = state.find_mut(session_id) else { return };
        registration.connected = true;
        if !registration.stored.away() {
            registration.held.clear();
            registration.flushing = false;
        }
    }

    pub fn remove(self: &Arc<Self>, session_id: &str) {
        self.computer_input.lock().unwrap_or_else(PoisonError::into_inner).remove(session_id);
        {
            let mut state = self.state();
            if !state.running || state.find(session_id).is_none() {
                return;
            }
            state.registrations.retain(|registration| registration.stored.session_id != session_id);
        }
        self.save();
    }

    /// `leftover(memberId, event)`: the leftover reminder of a member goes to each of the member's phones whose level
    /// is not `nothing`.
    pub fn leftover(self: &Arc<Self>, member_id: &str, event: &Value) {
        if !self.state().running || !self.ports.member_active(member_id) {
            return;
        }
        let targets: Vec<Target> = {
            let state = self.state();
            state
                .registrations
                .iter()
                .filter(|registration| {
                    registration.stored.member_id == member_id && registration.stored.guest.is_none() && registration.stored.has_target()
                })
                .map(Target::of)
                .collect()
        };
        let server = self.ports.member_levels(member_id).0;
        let now = jiff::tz::TimeZone::system().to_datetime(jiff::Timestamp::now());
        for target in targets {
            let stored = &target.stored;
            let level = server.clone().unwrap_or_else(|| stored.text("level").unwrap_or("all").to_string());
            if level == "nothing" {
                continue;
            }
            let translate = Translator::for_language("system", stored.text("locale").unwrap_or_default());
            let (title, body) = content::for_leftover(event, &translate, &now);
            let body = redact_text(&body);
            let content = json!({
                "serverId": stored.text("serverId").unwrap_or_default(),
                "agentId": "",
                "threadId": null,
                "kind": "leftover",
                "title": redact_text(&title),
                "body": body,
            });
            self.runtime.spawn(Arc::clone(self).send(target, content, body));
        }
    }

    fn release_answered(&self, event: &Value) {
        if !matches!(str_of(event, "type"), Some("agent-input-resolved" | "browser-takeover-resolved")) {
            return;
        }
        let answered = (event.get("agentId").cloned(), event.get("requestId").cloned());
        let mut state = self.state();
        for registration in &mut state.registrations {
            registration.held.retain(|(held, _)| match held_request(held) {
                Some((agent, request)) => (Some(agent), Some(request)) != answered,
                None => true,
            });
        }
    }

    /// The first, synchronous part of `#reaches`: an open phone holds the event; a muted phone and the phone of a
    /// removed member get nothing.
    fn reaches(&self, state: &mut State, index: usize, received: &Value, now: u64, only: bool, while_open: bool, removed: &mut Vec<String>) -> bool {
        let registration = &mut state.registrations[index];
        let stored = &registration.stored;
        if !stored.away() && registration.connected && !while_open {
            if !only {
                registration.held.retain(|(_, at)| now.saturating_sub(*at) < HELD_EVENT_MS);
                registration.held.push((received.clone(), now));
                let excess = registration.held.len().saturating_sub(HELD_EVENT_LIMIT);
                registration.held.drain(..excess);
            }
            return false;
        }
        if let Some(muted) = stored.value.get("mutedUntil").and_then(Value::as_f64)
            && muted * 1_000.0 > now as f64
        {
            return false;
        }
        if stored.guest.is_none() && !self.ports.member_active(&stored.member_id) {
            removed.push(stored.session_id.clone());
            return false;
        }
        true
    }

    /// The rest of `#reaches`: the agent is not hidden from the member, and the member does not use another client or
    /// the host computer now.
    async fn still_reaches(&self, target: &Target, agent_id: Option<&str>, agents: &[Value], delivery: &Delivery<'_>) -> bool {
        let stored = &target.stored;
        if let Some(agent_id) = agent_id
            && self.ports.hidden_agents(&stored.member_id, stored.protocol, agents).contains(agent_id)
        {
            let sharing = target.capabilities.contains(PROJECT_SHARING_CAPABILITY);
            if !self.ports.chat_open(&stored.member_id, agent_id, delivery.thread_id, agents, sharing) {
                return false;
            }
        }
        let used = if delivery.desktop_notifies {
            self.last_use_elsewhere(&stored.member_id, &stored.session_id)
        } else {
            self.ports.last_use_elsewhere(&stored.member_id, &stored.session_id)
        };
        if used.is_some_and(|used| delivery.now.saturating_sub(used) < DESKTOP_USE_MS) {
            return false;
        }
        !self.ports.at_host_computer(&stored.member_id, delivery.host_event).await
    }

    fn targets(&self, received: &Value, only: Option<u64>, while_open: bool, guests: bool, keep: impl Fn(&Registration) -> bool) -> Vec<Target> {
        let now = now_ms();
        let mut removed = Vec::new();
        let mut targets = Vec::new();
        {
            let mut state = self.state();
            for index in 0..state.registrations.len() {
                let registration = &state.registrations[index];
                if only.is_some_and(|id| registration.id != id) || (registration.stored.guest.is_some() && !guests) || !keep(registration) {
                    continue;
                }
                if self.reaches(&mut state, index, received, now, only.is_some(), while_open, &mut removed) {
                    targets.push(Target::of(&state.registrations[index]));
                }
            }
            if !removed.is_empty() && state.running {
                state.registrations.retain(|registration| !removed.contains(&registration.stored.session_id));
                let mut input = self.computer_input.lock().unwrap_or_else(PoisonError::into_inner);
                input.retain(|session, _| !removed.contains(session));
            }
        }
        if !removed.is_empty() {
            self.save_now();
        }
        targets
    }

    async fn reached(&self, targets: Vec<Target>, agent_id: Option<&str>, agents: &[Value], delivery: &Delivery<'_>) -> Vec<Target> {
        let mut kept = Vec::with_capacity(targets.len());
        for target in targets {
            if self.still_reaches(&target, agent_id, agents, delivery).await {
                kept.push(target);
            }
        }
        kept
    }

    fn deliver(self: Arc<Self>, received: Value, only: Option<u64>) -> Pin<Box<dyn Future<Output = ()> + Send>> {
        Box::pin(async move {
            match str_of(&received, "type") {
                Some("provider-sign-in-wait") => return self.deliver_sign_in_wait(received, only).await,
                Some("workflow-notice") => return self.deliver_workflow_notice(received, only).await,
                _ => {}
            }
            let Some(host) = self.host.upgrade() else { return };
            if str_of(&received, "type") == Some("turn-completed")
                && str_of(&received, "status") == Some("completed")
                && str_of(&received, "origin") == Some("agent")
            {
                return;
            }
            let thread = (str_of(&received, "type") == Some("thread-turn-completed")).then_some(&received);
            let event = match thread {
                Some(thread) => thread.get("turn").cloned().unwrap_or(Value::Null),
                None => received.clone(),
            };
            let Some(subject) = event_subject(&event, thread.is_some()) else { return };
            let agent_id = subject.agent_id.clone();
            let routine = thread.is_some_and(|thread| thread.get("routine") == Some(&Value::Bool(true)));
            let desktop_notifies = thread.is_none() || routine;
            let plain_thread = thread.is_some() && !routine;
            let host_event = if desktop_notifies { &event } else { &received };
            let targets = self.targets(&received, only, false, false, |registration| {
                !plain_thread
                    || (registration.capabilities.contains(THREADS_CAPABILITY) && registration.stored.thread_replies != Some(false))
            });
            if targets.is_empty() {
                return;
            }
            let agents = host.services().agents().list_agents().await.unwrap_or_default();
            let delivery = Delivery { desktop_notifies, host_event: Some(host_event), now: now_ms(), thread_id: thread_of_event(&event) };
            let targets = self.reached(targets, Some(&agent_id), &agents, &delivery).await;
            if targets.is_empty() {
                return;
            }
            let user_hidden = agents
                .iter()
                .any(|agent| str_of(agent, "id") == Some(agent_id.as_str()) && agent.get("hiddenAt").is_some_and(|at| !at.is_null()));
            let channel = match content::request_thread(&event).map(str::to_string) {
                Some(thread_id) => host
                    .run(move |host| async move {
                        let store = crate::channels::store::store(&host);
                        let id = store.channel_for_thread(&thread_id).ok().flatten()?;
                        let name = store.channel(&id).ok()?.get("name")?.as_str()?.to_owned();
                        Some(Channel { id, name })
                    })
                    .await
                    .ok()
                    .flatten(),
                None => None,
            };
            // A chat of people: the replies of its agents go to its people only.
            let targets = match &channel {
                Some(channel) => {
                    let id = channel.id.clone();
                    let people = host
                        .run(move |host| async move {
                            let channel = crate::channels::store::store(&host).channel(&id).ok()?;
                            crate::channels::people::is_people_chat(&channel).then(|| crate::channels::people::person_ids(&channel))
                        })
                        .await
                        .ok()
                        .flatten();
                    match people {
                        Some(people) => targets.into_iter().filter(|target| people.contains(&target.stored.member_id)).collect(),
                        None => targets,
                    }
                }
                None => targets,
            };
            let task_id = thread.and_then(|thread| str_of(thread, "taskId")).map(str::to_string);
            let mut answer: Option<Option<String>> = None;
            for target in targets {
                let stored = &target.stored;
                let translate = Translator::for_language("system", stored.text("locale").unwrap_or_default());
                let (server, agent_levels) = self.ports.member_levels(&stored.member_id);
                let server_level = server.unwrap_or_else(|| stored.text("level").unwrap_or("all").to_string());
                let level = content::agent_level(&server_level, Some(&agent_levels), Some(&agent_id), user_hidden).to_string();
                let event_channel = if target.capabilities.contains(CHANNEL_ATTENTION_CAPABILITY) { channel.as_ref() } else { None };
                let Some(fixed) = content::for_agent_event(&event, &agents, &translate, &level, None, event_channel) else { continue };
                if !stored.android {
                    let started_at = stored.value.get("liveActivityStartedAt").and_then(Value::as_f64).map(|at| (at * 1_000.0) as u64);
                    let shown = match self.live.get() {
                        Some(live) if str_of(&event, "type") != Some("error") => {
                            live.shows(&stored.session_id, &subject, stored.sound(), started_at).await
                        }
                        _ => false,
                    };
                    if shown {
                        continue;
                    }
                    if stored.token().is_none() {
                        continue;
                    }
                }
                if stored.preview() && subject.kind == "reply" && str_of(&event, "type") == Some("turn-completed") && answer.is_none() {
                    answer = Some(self.answer(&host, &event, &stored.member_id, &agents, task_id.clone()).await);
                }
                let notice = if stored.preview() {
                    let preview = Preview { reply: answer.clone().flatten() };
                    content::for_agent_event(&event, &agents, &translate, &level, Some(&preview), event_channel)
                        .unwrap_or_else(|| fixed.clone())
                } else {
                    fixed.clone()
                };
                let content = json!({
                    "serverId": stored.text("serverId").unwrap_or_default(),
                    "agentId": notice.agent_id,
                    "threadId": notice.thread_id,
                    "kind": subject.kind,
                    "title": notice.title,
                    "body": notice.body,
                });
                self.runtime.spawn(Arc::clone(&self).send(target, content, fixed.body));
            }
        })
    }

    /// A message of a person in a chat of people (plan 020, rule 8): each person of the chat who is away, not the sender,
    /// gets "name: preview" (sealed as every push). It respects the server level, the mute of the phone, and the level
    /// of the person for this chat (`all`; `needs-me` and `nothing`, the mute, as "mentions only"; none set: `all`). A
    /// mention always sends the push.
    async fn deliver_chat_message(self: Arc<Self>, message: Value) {
        let (Some(channel_id), Some(sender_id)) = (str_of(&message, "channelId"), str_of(&message, "senderId")) else { return };
        let list = |key: &str| -> HashSet<String> {
            message.get(key).and_then(Value::as_array).into_iter().flatten().filter_map(Value::as_str).map(str::to_string).collect()
        };
        let people = PeopleMessage {
            kind: crate::channels::people::CHAT_PUSH_KIND,
            members: list("people"),
            sender_id: sender_id.to_string(),
            chat_key: channel_id.to_string(),
            mentions: list("mentions"),
            agent_id: channel_id.to_string(),
            title: redact_text(str_of(&message, "channelName").unwrap_or_default()).trim().to_string(),
            sender_name: redact_text(str_of(&message, "senderName").unwrap_or_default()),
            text: redact_text(str_of(&message, "text").unwrap_or_default()),
        };
        self.deliver_people(&message, people).await;
    }

    /// A direct message of a person to a person (`team-direct-message`): the recipient's phones on this host get the
    /// push, with the rules of `deliver_chat_message` (no mentions; the chat is the sender, as on the desktop). This
    /// host owns the push: the phone registers with each server it uses, so the recipient's own computer does not
    /// send one for a message of a remote server (no double push).
    async fn deliver_direct_message(self: Arc<Self>, event: Value) {
        let Some(message) = event.get("message") else { return };
        let (Some(sender_id), Some(recipient_id)) = (str_of(message, "senderMemberId"), str_of(message, "recipientMemberId")) else {
            return;
        };
        let sender_name = self.ports.member_name(sender_id).unwrap_or_default();
        let people = PeopleMessage {
            kind: DIRECT_PUSH_KIND,
            members: [recipient_id.to_string()].into(),
            sender_id: sender_id.to_string(),
            chat_key: sender_id.to_string(),
            mentions: HashSet::new(),
            agent_id: format!("direct:{sender_id}"),
            title: redact_text(&sender_name).trim().to_string(),
            sender_name: redact_text(&sender_name),
            text: redact_text(str_of(message, "text").unwrap_or_default()),
        };
        self.deliver_people(&event, people).await;
    }

    async fn deliver_people(self: Arc<Self>, received: &Value, message: PeopleMessage) {
        if self.host.upgrade().is_none() {
            return;
        }
        let kind = message.kind;
        let mut candidates = Vec::new();
        {
            let state = self.state();
            for member in &message.members {
                if *member != message.sender_id && !state.registrations.iter().any(|registration| registration.stored.member_id == *member) {
                    log_push(kind, Some("no-phone-registered"));
                }
            }
            for registration in &state.registrations {
                let stored = &registration.stored;
                if !message.members.contains(&stored.member_id) {
                    continue;
                }
                if stored.guest.as_ref().is_some_and(|guest| message.kind != crate::channels::people::CHAT_PUSH_KIND || guest.channel_id != message.chat_key) {
                    continue;
                }
                let skip = people_push_skip(&PeopleFacts {
                    sender: stored.member_id == message.sender_id,
                    has_target: stored.has_target(),
                    away: stored.away() || !registration.connected,
                    server_level: None,
                    chat_level: None,
                    mentioned: false,
                });
                match skip {
                    Some(reason) => log_push(kind, Some(reason)),
                    None => candidates.push(registration.id),
                }
            }
        }
        if candidates.is_empty() {
            return;
        }
        let targets = self.targets(received, None, true, true, |registration| candidates.contains(&registration.id));
        for _ in targets.len()..candidates.len() {
            log_push(kind, Some("phone-muted-or-member-removed"));
        }
        let now = now_ms();
        let mut reached = Vec::with_capacity(targets.len());
        for target in targets {
            match self.people_skip(&target, now).await {
                Some(reason) => log_push(kind, Some(reason)),
                None => reached.push(target),
            }
        }
        let mut phones = HashSet::new();
        for target in reached {
            let stored = &target.stored;
            let (server_level, chat_level) = match &stored.guest {
                Some(guest) => (
                    stored.text("level").unwrap_or("all").to_string(),
                    self.guest_door(&guest.channel_id).and_then(|door| (door.level)(&stored.member_id)),
                ),
                None => {
                    let (server, levels) = self.ports.member_levels(&stored.member_id);
                    (server.unwrap_or_else(|| stored.text("level").unwrap_or("all").to_string()), levels.get(&message.chat_key).cloned())
                }
            };
            let skip = people_push_skip(&PeopleFacts {
                sender: false,
                has_target: true,
                away: true,
                server_level: Some(&server_level),
                chat_level: chat_level.as_deref(),
                mentioned: message.mentions.contains(&stored.member_id),
            });
            if let Some(reason) = skip {
                log_push(kind, Some(reason));
                continue;
            }
            if let Some(token) = stored.token()
                && !phones.insert(token.to_string())
            {
                log_push(kind, Some("same-phone"));
                continue;
            }
            let content = people_push_content(stored.text("serverId").unwrap_or_default(), &message, stored.preview());
            let short = format!("{}: {}", message.sender_name.trim(), "Sent a message");
            log_push(kind, None);
            self.runtime.spawn(Arc::clone(&self).send(target, content, short));
        }
    }

    async fn people_skip(&self, target: &Target, now: u64) -> Option<&'static str> {
        let stored = &target.stored;
        let recent = |used: Option<u64>| used.is_some_and(|used| now.saturating_sub(used) < DESKTOP_USE_MS);
        let api_use = match &stored.guest {
            Some(guest) => self.guest_door(&guest.channel_id).and_then(|door| (door.last_use)(&stored.member_id, &stored.session_id)),
            None => self.ports.last_use_elsewhere(&stored.member_id, &stored.session_id),
        };
        if recent(api_use) {
            return Some("member-uses-another-device");
        }
        if recent(self.computer_use_elsewhere(&stored.member_id, &stored.session_id)) {
            return Some("member-at-another-computer");
        }
        if self.ports.at_host_computer_for_people(&stored.member_id).await {
            return Some("owner-at-the-host-computer");
        }
        None
    }

    /// `#deliverSignInWait`: an agent waits for the sign-in of its provider.
    async fn deliver_sign_in_wait(self: Arc<Self>, notice: Value, only: Option<u64>) {
        let Some(host) = self.host.upgrade() else { return };
        let Some(agent_id) = str_of(&notice, "agentId").map(str::to_string) else { return };
        let provider = str_of(&notice, "provider").unwrap_or_default().to_string();
        let targets = self.targets(&notice, only, false, false, |_| true);
        if targets.is_empty() {
            return;
        }
        let agents = host.services().agents().list_agents().await.unwrap_or_default();
        let delivery = Delivery { desktop_notifies: false, host_event: None, now: now_ms(), thread_id: None };
        let targets = self.reached(targets, Some(&agent_id), &agents, &delivery).await;
        let agent = agents.iter().find(|agent| str_of(agent, "id") == Some(agent_id.as_str()));
        let user_hidden = agent.is_some_and(|agent| agent.get("hiddenAt").is_some_and(|at| !at.is_null()));
        for target in targets {
            let stored = &target.stored;
            if !stored.has_target() {
                continue;
            }
            let (server, agent_levels) = self.ports.member_levels(&stored.member_id);
            let server_level = server.unwrap_or_else(|| stored.text("level").unwrap_or("all").to_string());
            let level = content::agent_level(&server_level, Some(&agent_levels), Some(&agent_id), user_hidden);
            // `notificationForSignInWait`.
            if level == "nothing" {
                continue;
            }
            let Some(agent) = agent.filter(|agent| agent.get("notifications") == Some(&Value::Bool(true))) else { continue };
            let translate = Translator::for_language("system", stored.text("locale").unwrap_or_default());
            let name = codebot_runtime::turn_lifecycle::texts::provider_name(&provider);
            let body = translate.t("notification.waitsForSignIn", &[("provider", name.into())]);
            let content = json!({
                "serverId": stored.text("serverId").unwrap_or_default(),
                "agentId": agent_id,
                "threadId": agent.get("threadId").cloned().unwrap_or(Value::Null),
                "kind": "sign-in",
                "title": str_of(agent, "name").unwrap_or_default(),
                "body": body,
            });
            self.runtime.spawn(Arc::clone(&self).send(target, content, body));
        }
    }

    /// `#deliverWorkflowNotice`: a workflow step waits for an approval (level not `nothing`, the member may chat with
    /// its agents) or a workflow has a new result (level `all`, the member sees it). It goes while the phone is open.
    async fn deliver_workflow_notice(self: Arc<Self>, received: Value, only: Option<u64>) {
        let Some(host) = self.host.upgrade() else { return };
        let notice = received.get("notice").cloned().unwrap_or(Value::Null);
        let Some(workflow_id) = str_of(&notice, "workflowId").map(str::to_string) else { return };
        let Some((graph, title)) = self.ports.workflow_detail(&workflow_id).await else { return };
        let approval = str_of(&notice, "kind") == Some("approval");
        let targets = self.targets(&received, only, true, false, |registration| registration.capabilities.contains(WORKFLOWS_CAPABILITY));
        if targets.is_empty() {
            return;
        }
        let agents = host.services().agents().list_agents().await.unwrap_or_default();
        let delivery = Delivery { desktop_notifies: true, host_event: None, now: now_ms(), thread_id: None };
        let targets = self.reached(targets, None, &agents, &delivery).await;
        let need = if approval { "chat" } else { "view" };
        for target in targets {
            let stored = &target.stored;
            if !self.ports.workflow_allows(&stored.member_id, stored.protocol, &agents, &graph, need) || !stored.has_target() {
                continue;
            }
            let level = self.ports.member_levels(&stored.member_id).0.unwrap_or_else(|| stored.text("level").unwrap_or("all").to_string());
            if if approval { level == "nothing" } else { level != "all" } {
                continue;
            }
            let translate = Translator::for_language("system", stored.text("locale").unwrap_or_default());
            let fallback = translate.t(if approval { "notification.workflowApproval" } else { "notification.workflowOutput" }, &[]);
            let shown_title = if stored.preview() { str_of(&notice, "workflowTitle").unwrap_or_default() } else { title.as_str() };
            let body = if stored.preview() {
                crate::reply_notifications::plain_preview(&redact_text(str_of(&notice, "text").unwrap_or_default()))
                    .filter(|text| !text.is_empty())
                    .unwrap_or_else(|| fallback.clone())
            } else {
                fallback.clone()
            };
            let content = json!({
                "serverId": stored.text("serverId").unwrap_or_default(),
                "agentId": workflow_id,
                "threadId": null,
                "kind": "workflow",
                "title": redact_text(shown_title).trim(),
                "body": body,
            });
            self.runtime.spawn(Arc::clone(&self).send(target, content, fallback));
        }
    }

    async fn answer(&self, host: &Arc<AgentHost>, event: &Value, member_id: &str, agents: &[Value], task_id: Option<String>) -> Option<String> {
        let agent_id = str_of(event, "agentId")?.to_string();
        let turn_id = str_of(event, "turnId")?.to_string();
        let messages = if let Some(task_id) = task_id {
            let agent = agent_id.clone();
            host.run(move |host| async move { crate::threads::service::read_task(&host, &agent, &task_id).ok() })
                .await
                .ok()
                .flatten()
                .and_then(|task| task.get("messages").and_then(Value::as_array).cloned())
        } else {
            let own_thread = agents.iter().find(|agent| str_of(agent, "id") == Some(agent_id.as_str())).and_then(|agent| str_of(agent, "threadId"));
            if own_thread.is_none() || own_thread != str_of(event, "threadId") {
                None
            } else {
                let (agent, member) = (agent_id.clone(), member_id.to_string());
                host.run(move |host| async move {
                    crate::reads::read_page_for(&host, &agent, &member, &json!({ "type": "latest" }), ANSWER_PAGE_SIZE, &json!({})).ok()
                })
                .await
                .ok()
                .flatten()
                .and_then(|page| page.get("messages").and_then(Value::as_array).cloned())
            }
        }?;
        let text = crate::reply_notifications::latest_turn_answer(&messages, &turn_id)?;
        (!codebot_runtime::quiet_runs::is_no_update_answer(&text)).then_some(text)
    }

    async fn send(self: Arc<Self>, target: Target, content: Value, short_body: String) {
        let mut sealed = seal(&content.to_string(), &target.keys, &nonce());
        if sealed.len() > SEALED_LIMIT {
            let mut short = content.clone();
            let title = str_of(&content, "title").unwrap_or_default();
            short["title"] = json!(js_slice(title, SHORT_TITLE));
            short["body"] = json!(short_body);
            sealed = seal(&short.to_string(), &target.keys, &nonce());
        }
        let unavailable_until = &self.unavailable_until_ms[usize::from(target.stored.android)];
        if now_ms() < unavailable_until.load(std::sync::atomic::Ordering::Relaxed) {
            return;
        }
        let Some(request) = relay_request(&target.stored, sealed, now_ms() / 1_000) else { return };
        let mut attempt = 0;
        loop {
            match self.ports.send(request.clone()).await {
                Ok("unavailable") => {
                    if unavailable_until.swap(now_ms() + UNAVAILABLE_PAUSE_MS, std::sync::atomic::Ordering::Relaxed) < now_ms() {
                        let platform = if target.stored.android { "Android" } else { "iPhone" };
                        tracing::warn!(platform, "The account service cannot send push notifications now; the app tries again in 6 hours.");
                    }
                    return;
                }
                Ok(outcome) => {
                    let current = self.state().find(&target.stored.session_id).map(|registration| registration.id);
                    if outcome == "gone" && current == Some(target.id) {
                        self.remove(&target.stored.session_id);
                    }
                    return;
                }
                Err(error) => {
                    let Some(delay) = RESEND_DELAYS.get(attempt) else {
                        tracing::warn!(error = %codebot_runtime::redaction::redact_text(&error), "Push notification was not sent:");
                        return;
                    };
                    attempt += 1;
                    tokio::time::sleep(*delay).await;
                    if self.state().by_id(target.id).is_none() {
                        return;
                    }
                }
            }
        }
    }

    fn schedule_flush(self: &Arc<Self>, id: u64) {
        {
            let mut state = self.state();
            let Some(registration) = state.registrations.iter_mut().find(|registration| registration.id == id) else { return };
            if registration.held.is_empty() || registration.flushing {
                return;
            }
            registration.flushing = true;
        }
        let me = Arc::clone(self);
        self.runtime.spawn(async move {
            tokio::time::sleep(HELD_FLUSH_DELAY).await;
            {
                let mut state = me.state();
                let Some(registration) = state.registrations.iter_mut().find(|registration| registration.id == id) else { return };
                if !registration.flushing {
                    return;
                }
                registration.flushing = false;
            }
            me.flush(id).await;
        });
    }

    async fn flush(self: Arc<Self>, id: u64) {
        let Some(host) = self.host.upgrade() else { return };
        let now = now_ms();
        let (held, member_id, capabilities, saw_screen) = {
            let mut state = self.state();
            let Some(registration) = state.registrations.iter_mut().find(|registration| registration.id == id) else { return };
            if !registration.stored.away() && registration.connected {
                return;
            }
            let held: Vec<Value> = registration
                .held
                .drain(..)
                .filter(|(_, at)| now.saturating_sub(*at) < HELD_EVENT_MS)
                .map(|(event, _)| event)
                .collect();
            (held, registration.stored.member_id.clone(), registration.capabilities.clone(), registration.connected)
        };
        if held.is_empty() {
            return;
        }
        let options = exclusions(&capabilities);
        let read = host
            .run(move |host| async move {
                let snapshot = crate::status::runtime_snapshot(&host).unwrap_or(Value::Null);
                let reads = crate::reads::list_reads(&host, &member_id, &options).unwrap_or(Value::Null);
                (snapshot, reads)
            })
            .await;
        let Ok((snapshot, reads)) = read else { return };
        let agents = host.services().agents().list_agents().await.unwrap_or_default();
        for event in held {
            let unseen = held_event_unseen(&event, &snapshot, &reads, &agents);
            if unseen == Some(false) || (unseen.is_none() && saw_screen) {
                continue;
            }
            Arc::clone(&self).deliver(event, Some(id)).await;
        }
    }

    fn snapshot(&self) -> Vec<Value> {
        let state = self.state();
        let start = state.registrations.len().saturating_sub(REGISTRATION_LIMIT);
        state.registrations[start..]
            .iter()
            .map(|registration| {
                let mut stored = registration.stored.clone();
                stored.value.insert("away".into(), Value::Bool(true));
                stored.to_json()
            })
            .collect()
    }

    fn save(self: &Arc<Self>) {
        let me = Arc::clone(self);
        self.runtime.spawn(async move { me.write().await });
    }

    fn save_now(&self) {
        let next = self.snapshot();
        let path = self.path.clone();
        let changed = {
            let mut current = self.saved.lock().unwrap_or_else(PoisonError::into_inner);
            if *current == next {
                false
            } else {
                *current = next.clone();
                true
            }
        };
        if changed {
            self.runtime.spawn(async move { write_file(path, next).await });
        }
    }

    async fn write(self: Arc<Self>) {
        let _turn = self.writes.lock().await;
        let next = self.snapshot();
        {
            let mut current = self.saved.lock().unwrap_or_else(PoisonError::into_inner);
            if *current == next {
                return;
            }
            *current = next.clone();
        }
        write_file(self.path.clone(), next).await;
    }
}

/// Writes the registrations of phones. They have push tokens and seal keys: only this user can read the file.
pub(crate) async fn write_file(path: PathBuf, registrations: Vec<Value>) {
    let text = format!("{}\n", json!({ "version": 1, "registrations": registrations }));
    let written = tokio::task::spawn_blocking(move || {
        let temporary = path.with_extension(format!("json.{}.tmp", uuid::Uuid::new_v4()));
        std::fs::write(&temporary, text.as_bytes())?;
        #[cfg(unix)]
        std::fs::set_permissions(&temporary, std::os::unix::fs::PermissionsExt::from_mode(0o600))?;
        std::fs::rename(&temporary, &path).inspect_err(|_| {
            let _ = std::fs::remove_file(&temporary);
        })
    })
    .await;
    if !matches!(written, Ok(Ok(()))) {
        tracing::warn!("The phones for notifications and Live Activities were not saved.");
    }
}

/// The host event with each direct message of this host, for the push service only (not for the windows).
pub const DIRECT_PUSH_EVENT: &str = "directMessagePush";
/// The kind of the sealed push of a direct message of a person.
pub const DIRECT_PUSH_KIND: &str = "direct-message";

/// A message of a person, ready for the pushes: `members` may get it, `chat_key` is the key of its level.
struct PeopleMessage {
    kind: &'static str,
    members: HashSet<String>,
    sender_id: String,
    chat_key: String,
    mentions: HashSet<String>,
    agent_id: String,
    title: String,
    sender_name: String,
    text: String,
}

/// What decides the push of a message of a person to one phone.
#[derive(Default)]
struct PeopleFacts<'a> {
    sender: bool,
    has_target: bool,
    away: bool,
    server_level: Option<&'a str>,
    chat_level: Option<&'a str>,
    mentioned: bool,
}

/// `None`: the phone gets the push; else the reason that it does not.
fn people_push_skip(facts: &PeopleFacts<'_>) -> Option<&'static str> {
    if facts.sender {
        return Some("sender");
    }
    if !facts.has_target {
        return Some("no-push-token");
    }
    if !facts.away {
        return Some("phone-app-open");
    }
    if facts.server_level == Some("nothing") {
        return Some("server-muted");
    }
    let levels: Levels = facts.chat_level.map(|level| [("chat".to_string(), level.to_string())].into()).unwrap_or_default();
    if !chat_message_pushes(&levels, "chat", facts.mentioned) {
        return Some("chat-muted");
    }
    None
}

/// The sealed content of the push of a message of a person: "name: preview" with previews on, else "name: Sent a
/// message".
fn people_push_content(server_id: &str, message: &PeopleMessage, preview: bool) -> Value {
    let sender = message.sender_name.trim();
    let preview = if preview { crate::reply_notifications::plain_preview(&message.text).filter(|text| !text.is_empty()) } else { None };
    // The title of a direct message is the sender already.
    let named = !sender.is_empty() && message.kind != DIRECT_PUSH_KIND;
    let body = match (preview, named) {
        (Some(preview), true) => format!("{sender}: {preview}"),
        (Some(preview), false) => preview,
        (None, true) => format!("{sender}: Sent a message"),
        (None, false) => "Sent a message".to_string(),
    };
    let title = if message.title.is_empty() { sender.to_string() } else { message.title.clone() };
    json!({
        "serverId": server_id,
        "agentId": message.agent_id,
        "threadId": null,
        "kind": message.kind,
        "title": title,
        "body": body,
    })
}

/// One line for each push of a message of a person: sent, or not sent and why. Never a token or a text.
fn log_push(kind: &str, skipped: Option<&str>) {
    match skipped {
        None => tracing::info!(kind, "Phone push of a message of a person: sent"),
        Some(reason) => tracing::info!(kind, reason, "Phone push of a message of a person: skipped"),
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RegisterFailure {
    Invalid,
    Secret,
}

/// A message of a chat of people sends a push to a member: when the chat has no level of the member, or `all`; for a
/// mention of the member in each case. "nothing" is the mute of the chat, "needs-me" is "mentions only". `levels` has
/// no mute that has ended (the level store drops it), so a timed mute that is over does not hold a push back.
fn chat_message_pushes(levels: &crate::reply_notifications::content::Levels, channel_id: &str, mentioned: bool) -> bool {
    match levels.get(channel_id).map(String::as_str) {
        Some("nothing" | "needs-me") => mentioned,
        _ => true,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_muted_chat_sends_a_push_for_a_mention_only() {
        let levels = |level: Option<&str>| {
            level.map(|level| [("chat".to_string(), level.to_string())].into()).unwrap_or_default()
        };
        assert!(chat_message_pushes(&levels(None), "chat", false), "no level: all messages");
        assert!(chat_message_pushes(&levels(Some("all")), "chat", false));
        assert!(!chat_message_pushes(&levels(Some("nothing")), "chat", false), "muted: a message");
        assert!(chat_message_pushes(&levels(Some("nothing")), "chat", true), "muted: a mention");
        assert!(!chat_message_pushes(&levels(Some("needs-me")), "chat", false));
        assert!(chat_message_pushes(&levels(Some("needs-me")), "chat", true));
        // The mute of another chat does not count.
        let other: crate::reply_notifications::content::Levels = [("other".to_string(), "nothing".to_string())].into();
        assert!(chat_message_pushes(&other, "chat", false));
    }

    fn people(kind: &'static str, title: &str) -> PeopleMessage {
        PeopleMessage {
            kind,
            members: HashSet::new(),
            sender_id: "pat".into(),
            chat_key: "c1".into(),
            mentions: HashSet::new(),
            agent_id: "c1".into(),
            title: title.into(),
            sender_name: "Pat".into(),
            text: "See you at **six**".into(),
        }
    }

    #[test]
    fn a_push_of_a_person_shows_the_name_and_a_preview_only_with_previews_on() {
        let direct = people(DIRECT_PUSH_KIND, "Pat");
        let shown = people_push_content("s1", &direct, true);
        assert_eq!(shown["title"], "Pat");
        assert_eq!(shown["kind"], DIRECT_PUSH_KIND);
        assert!(shown["body"].as_str().unwrap().starts_with("See you"), "{shown}");
        let hidden = people_push_content("s1", &direct, false);
        assert_eq!(hidden["body"], "Sent a message");
        let group = people(crate::channels::people::CHAT_PUSH_KIND, "Family");
        let shown = people_push_content("s1", &group, true);
        assert_eq!(shown["title"], "Family");
        assert!(shown["body"].as_str().unwrap().starts_with("Pat: See you"), "{shown}");
        assert_eq!(people_push_content("s1", &group, false)["body"], "Pat: Sent a message");
        assert_eq!(shown["serverId"], "s1");
        assert_eq!(shown["agentId"], "c1");
    }

    #[test]
    fn a_push_of_a_person_is_skipped_for_the_sender_an_open_phone_and_a_mute() {
        let away = PeopleFacts { has_target: true, away: true, ..PeopleFacts::default() };
        assert_eq!(people_push_skip(&away), None);
        assert_eq!(people_push_skip(&PeopleFacts { sender: true, ..away }), Some("sender"));
        let away = PeopleFacts { has_target: true, away: true, ..PeopleFacts::default() };
        assert_eq!(people_push_skip(&PeopleFacts { away: false, ..away }), Some("phone-app-open"));
        let away = PeopleFacts { has_target: true, away: true, ..PeopleFacts::default() };
        assert_eq!(people_push_skip(&PeopleFacts { server_level: Some("nothing"), ..away }), Some("server-muted"));
        let away = PeopleFacts { has_target: true, away: true, ..PeopleFacts::default() };
        assert_eq!(people_push_skip(&PeopleFacts { chat_level: Some("nothing"), ..away }), Some("chat-muted"));
        let away = PeopleFacts { has_target: true, away: true, ..PeopleFacts::default() };
        assert_eq!(people_push_skip(&PeopleFacts { chat_level: Some("needs-me"), mentioned: true, ..away }), None);
        assert_eq!(people_push_skip(&PeopleFacts { away: true, ..PeopleFacts::default() }), Some("no-push-token"));
    }

    #[test]
    fn a_seal_matches_the_phone_format() {
        let secret = [7u8; SECRET_BYTES];
        let sealed = seal("hello", &keys(&secret), &[1u8; NONCE_BYTES]);
        let bytes = decode_bytes(&sealed).unwrap();
        assert_eq!(bytes.len(), NONCE_BYTES + 5 + TAG_BYTES);
        assert_eq!(&bytes[..NONCE_BYTES], &[1u8; NONCE_BYTES]);
        let encoded = base64_url(&secret);
        assert_eq!(encoded.len(), 43);
        assert_eq!(decode_bytes(&encoded).unwrap(), secret);
    }
}
