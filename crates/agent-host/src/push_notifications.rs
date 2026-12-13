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
const CHANNEL_ATTENTION_CAPABILITY: &str = "channel-attention-v1";
const ANSWER_PAGE_SIZE: i64 = 20;
const HELD_EVENT_MS: u64 = 5 * 60 * 1000;
const HELD_EVENT_LIMIT: usize = 20;
const HELD_FLUSH_DELAY: Duration = Duration::from_secs(3);
const RESEND_DELAYS: [Duration; 2] = [Duration::from_secs(10), Duration::from_secs(60)];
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

pub trait PushPorts: Send + Sync {
    fn member_active(&self, member_id: &str) -> bool;
    fn agent_hidden(&self, member_id: &str, agent_id: &str) -> bool;
    fn member_levels(&self, member_id: &str) -> (Option<String>, Levels);
    fn at_host_computer(&self, member_id: &str, event: Option<&Value>) -> bool;
    fn send(&self, request: Value) -> Sent<'_>;
}

pub struct Viewer {
    pub member_id: String,
    pub protocol: i64,
    pub capabilities: Vec<String>,
}

#[derive(Clone, PartialEq)]
struct Stored {
    session_id: String,
    member_id: String,
    protocol: i64,
    capabilities: Vec<String>,
    thread_replies: Option<bool>,
    android: bool,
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
}

#[derive(Clone)]
struct Keys {
    seal: [u8; 32],
    tag: [u8; 32],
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
}

fn now_ms() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |elapsed| elapsed.as_millis() as u64)
}

fn hmac(key: &[u8], parts: &[&[u8]]) -> [u8; 32] {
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

fn base64_url(bytes: &[u8]) -> String {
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

fn decode_bytes(value: &str) -> Option<Vec<u8>> {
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

fn seal(text: &str, keys: &Keys, nonce: &[u8; NONCE_BYTES]) -> String {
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

fn nonce() -> [u8; NONCE_BYTES] {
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
            let value = read_registration(entry.get("value")?, android)?;
            Some(Stored { session_id, member_id, protocol, capabilities, thread_replies, android, value })
        })
        .collect()
}

fn exclusions(capabilities: &HashSet<String>) -> Value {
    let lacks = |name: &str| !capabilities.contains(name);
    json!({
        "excludeRoutineEvents": lacks("routine-event-markers"),
        "excludeRoutineRunEvents": lacks("routine-run-event-markers"),
        "excludeHostedSiteEvents": lacks("hosted-site-event-markers"),
        "excludeRoutineQuietAnswers": lacks("routine-quiet-answers-v1"),
        "excludeSettingLinks": lacks("setting-link-markers-v1"),
    })
}

fn event_subject(event: &Value, side_thread: bool) -> Option<(String, &'static str, bool)> {
    if !content::can_notify(event) {
        return None;
    }
    let agent = |value: Option<&Value>| value.and_then(|value| str_of(value, "agentId")).map(str::to_string);
    match str_of(event, "type")? {
        "turn-completed" => {
            let kind = if str_of(event, "status") == Some("completed") { "reply" } else { "failed" };
            Some((agent(Some(event))?, kind, side_thread))
        }
        "prompt" => Some((agent(Some(event))?, "input", false)),
        "approval" => Some((agent(event.get("approval"))?, "approval", false)),
        "browser-takeover-requested" => Some((agent(event.get("request"))?, "browser", false)),
        "error" => Some((agent(Some(event))?, "failed", false)),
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
        })
    }

    fn state(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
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
                if name != "event" {
                    return;
                }
                let (Some(me), Some(event)) = (me.upgrade(), args.get(0)) else { return };
                me.release_answered(event);
                let event = event.clone();
                me.runtime.clone().spawn(me.deliver(event, None));
            })
            .keep();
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
                value,
            };
            let token = stored.token().map(str::to_string);
            let away = stored.away();
            if !Self::add(&mut state, stored, true) {
                return Err(RegisterFailure::Secret);
            }
            if let Some(token) = token {
                state.registrations.retain(|other| other.stored.session_id == session_id || other.stored.token() != Some(token.as_str()));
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
        {
            let mut state = self.state();
            if !state.running || state.find(session_id).is_none() {
                return;
            }
            state.registrations.retain(|registration| registration.stored.session_id != session_id);
        }
        self.save();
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

    fn reaches(
        &self,
        state: &mut State,
        index: usize,
        received: &Value,
        agent_id: Option<&str>,
        host_event: Option<&Value>,
        now: u64,
        only: bool,
        removed: &mut Vec<String>,
    ) -> bool {
        let registration = &mut state.registrations[index];
        let stored = &registration.stored;
        if !stored.away() && registration.connected {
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
        if !self.ports.member_active(&stored.member_id) {
            removed.push(stored.session_id.clone());
            return false;
        }
        if agent_id.is_some_and(|agent| self.ports.agent_hidden(&stored.member_id, agent)) {
            return false;
        }
        !self.ports.at_host_computer(&stored.member_id, host_event)
    }

    fn targets(
        &self,
        received: &Value,
        agent_id: Option<&str>,
        host_event: Option<&Value>,
        only: Option<u64>,
        keep: impl Fn(&Registration) -> bool,
    ) -> Vec<Target> {
        let now = now_ms();
        let mut removed = Vec::new();
        let mut targets = Vec::new();
        {
            let mut state = self.state();
            for index in 0..state.registrations.len() {
                let registration = &state.registrations[index];
                if only.is_some_and(|id| registration.id != id) || !keep(registration) {
                    continue;
                }
                if self.reaches(&mut state, index, received, agent_id, host_event, now, only.is_some(), &mut removed) {
                    let registration = &state.registrations[index];
                    targets.push(Target {
                        id: registration.id,
                        stored: registration.stored.clone(),
                        capabilities: registration.capabilities.clone(),
                        keys: registration.keys.clone(),
                    });
                }
            }
            if !removed.is_empty() && state.running {
                state.registrations.retain(|registration| !removed.contains(&registration.stored.session_id));
            }
        }
        if !removed.is_empty() {
            self.save_now();
        }
        targets
    }

    fn deliver(self: Arc<Self>, received: Value, only: Option<u64>) -> Pin<Box<dyn Future<Output = ()> + Send>> {
        Box::pin(async move {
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
            let Some((agent_id, kind, _side)) = event_subject(&event, thread.is_some()) else { return };
            let routine = thread.is_some_and(|thread| thread.get("routine") == Some(&Value::Bool(true)));
            let desktop_notifies = thread.is_none() || routine;
            let plain_thread = thread.is_some() && !routine;
            let host_event = if desktop_notifies { &event } else { &received };
            let targets = self.targets(&received, Some(&agent_id), Some(host_event), only, |registration| {
                !plain_thread
                    || (registration.capabilities.contains(THREADS_CAPABILITY) && registration.stored.thread_replies != Some(false))
            });
            if targets.is_empty() {
                return;
            }
            let agents = host.services().agents().list_agents().await.unwrap_or_default();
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
                if !stored.android && stored.token().is_none() {
                    continue;
                }
                if stored.preview() && kind == "reply" && str_of(&event, "type") == Some("turn-completed") && answer.is_none() {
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
                    "kind": kind,
                    "title": notice.title,
                    "body": notice.body,
                });
                self.runtime.spawn(Arc::clone(&self).send(target, content, fixed.body));
            }
        })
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
        let Some(request) = relay_request(&target.stored, sealed, now_ms() / 1_000) else { return };
        let mut attempt = 0;
        loop {
            match self.ports.send(request.clone()).await {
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

async fn write_file(path: PathBuf, registrations: Vec<Value>) {
    let text = format!("{}\n", json!({ "version": 1, "registrations": registrations }));
    let written = tokio::task::spawn_blocking(move || {
        let temporary = path.with_extension(format!("json.{}.tmp", uuid::Uuid::new_v4()));
        std::fs::write(&temporary, text.as_bytes())?;
        std::fs::rename(&temporary, &path).inspect_err(|_| {
            let _ = std::fs::remove_file(&temporary);
        })
    })
    .await;
    if !matches!(written, Ok(Ok(()))) {
        tracing::warn!("Push notification phones were not saved.");
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RegisterFailure {
    Invalid,
    Secret,
}

#[cfg(test)]
mod tests {
    use super::*;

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
