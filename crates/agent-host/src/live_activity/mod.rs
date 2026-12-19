//! The Live Activities of the phones (`src/main/live-activity-push.ts`, `LiveActivityPushService`): an iPhone that
//! started a Live Activity for this host registers its push token (`live-activity-push-v1`). While the phone app is
//! away, the host sends the activity's new state (`update`) or its end (`end`) through the account service
//! (`/v2/remote/hosts/<host id>/live-activity`) with the host's machine token. Each state is sealed with the phone's key.
//!
//! - The state is the Dynamic Island presentation of the host for the member ([`island`]) as Live Activity props
//!   ([`props`]): an agent's question, approval, browser step or failure, the working agents, or the unread replies.
//! - An agent event updates it after 1 second; the same mode at most each 5 seconds unless something urgent changed;
//!   an unchanged state is sent again after 10 minutes (the activity is stale after 15). A failed send is tried again
//!   after 15 seconds, then up to 5 minutes. The activity lives 8 hours, the registration 12.
//! - The registrations are kept in [`LIVE_ACTIVITY_FILE`], so a restart of the app (an update) does not stop the
//!   updates of a phone whose app is closed.
//! - A notification that the activity already shows is not sent ([`LiveActivityPush::shows`]); its sound goes with the
//!   activity's update as an alert.
mod island;
mod props;
mod summary;
mod text;

use crate::host::AgentHost;
use crate::push_notifications::{Keys, Later, Sent, Subject, decode_bytes, exclusions, hmac, nonce, now_ms, seal, write_file};
use island::Island;
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError, Weak};
use std::time::Duration;

pub const LIVE_ACTIVITY_FILE: &str = "codebot-live-activities-v1.json";
/// After a start of the app: the agents and the account connection need a moment.
const RESTORE_DELAY_MS: u64 = 15_000;
const EVENT_DELAY_MS: u64 = 1_000;
const SAME_MODE_INTERVAL_MS: u64 = 5_000;
const STALE_AFTER_MS: u64 = 15 * 60 * 1000;
const KEEPALIVE_MS: u64 = 10 * 60 * 1000;
const RETRY_MS: u64 = 15_000;
const RETRY_MAX_MS: u64 = 5 * 60 * 1000;
/// The account service has no push route or no push keys (404, 501, 503): try again after this long.
const UNAVAILABLE_RETRY_MS: u64 = 6 * 60 * 60 * 1000;
static UNAVAILABLE_LOGGED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
const ACTIVITY_LIFETIME_MS: u64 = 8 * 60 * 60 * 1000;
const REGISTRATION_LIFETIME_MS: u64 = ACTIVITY_LIFETIME_MS + 4 * 60 * 60 * 1000;
/// `LIVE_ACTIVITY_SEALED_LIMIT`.
const SEALED_LIMIT: usize = 3_600;
const SECRET_BYTES: usize = 32;
/// An agent that nobody saw for this long and that works again starts a new run.
const STARTED_CONTINUE_MS: u64 = 12 * 60 * 1000;
const STARTED_KEEP_MS: u64 = 60 * 60 * 1000;

/// What the app gives the service.
pub trait LiveActivityPorts: Send + Sync {
    fn member_active(&self, member_id: &str) -> bool;
    /// `viewer.hiddenAgentIds()` over `agents` (the `listAgents()` of the update).
    fn hidden_agents(&self, member_id: &str, protocol: i64, agents: &[Value]) -> HashSet<String>;
    /// The agents and chats that the member muted (the level `nothing`): the activity shows no unread message of them.
    /// A question or an approval of them still shows.
    fn muted_chats(&self, _member_id: &str) -> HashSet<String> {
        HashSet::new()
    }
    /// `send(push)`: `"sent"`, `"gone"` (the activity ended on the phone) or `"unavailable"` (the service cannot push).
    fn send(&self, push: Value) -> Sent<'_>;
}

/// `LiveActivityPushViewer`.
pub struct LiveViewer {
    pub member_id: String,
    pub protocol: i64,
    pub capabilities: HashSet<String>,
}

/// `LiveActivityPushRegistration`.
pub struct LiveRegistration {
    pub server_id: String,
    pub token: String,
    pub development: bool,
    pub secret: String,
    pub locale: String,
    pub away: bool,
    pub photos: Vec<(String, String)>,
    /// The modes "Everything working" and "One server": the host sends the summary of its working agents.
    pub summary: bool,
    pub server_name: String,
    /// How many computers the phone shows (0: unknown). Above 1, the summary says that it is not complete.
    pub computer_count: i64,
}

struct SentState {
    key: String,
    mode: Option<String>,
    item: Option<String>,
    workers: Option<Vec<String>>,
    at: u64,
}

struct Registration {
    id: u64,
    session_id: String,
    member_id: String,
    protocol: i64,
    capabilities: HashSet<String>,
    value: LiveRegistration,
    keys: Keys,
    action: [u8; 32],
    photos: HashMap<String, String>,
    island: Island,
    expires_at: u64,
    started_at: u64,
    /// The alert to send with the next update: its number (to tell it from a newer one) and its sound.
    alert: Option<(u64, String)>,
    connected: bool,
    timer: Option<(u64, u64)>,
    sent: Option<SentState>,
    timestamp: u64,
    sending: bool,
    failures: u32,
    retry_at: u64,
}

impl Registration {
    fn away(&self) -> bool {
        self.value.away || !self.connected
    }

    /// The entry of [`LIVE_ACTIVITY_FILE`]. The phone is away until it connects again.
    fn to_json(&self) -> Value {
        let mut capabilities: Vec<&String> = self.capabilities.iter().collect();
        capabilities.sort();
        let value = &self.value;
        json!({
            "sessionId": self.session_id,
            "memberId": self.member_id,
            "protocol": self.protocol,
            "capabilities": capabilities,
            "startedAt": self.started_at,
            "expiresAt": self.expires_at,
            "value": {
                "serverId": value.server_id,
                "token": value.token,
                "environment": if value.development { "development" } else { "production" },
                "secret": value.secret,
                "locale": value.locale,
                "away": true,
                "photos": value.photos.iter().map(|(agent, file)| json!({ "agentId": agent, "file": file })).collect::<Vec<_>>(),
                "summary": value.summary,
                "serverName": value.server_name,
                "computerCount": value.computer_count,
            },
        })
    }

    /// `None`: the entry is not valid, or the activity of the phone is over.
    fn from_json(entry: &Value, id: u64, now: u64) -> Option<Self> {
        let expires_at = entry["expiresAt"].as_u64().filter(|at| *at > now)?;
        let value = read_registration(&entry["value"]).ok()?;
        let secret = decode_bytes(&value.secret).filter(|secret| secret.len() == SECRET_BYTES)?;
        let (keys, action) = keys_of(&secret);
        Some(Self {
            id,
            session_id: entry["sessionId"].as_str()?.to_string(),
            member_id: entry["memberId"].as_str()?.to_string(),
            protocol: entry["protocol"].as_i64()?,
            capabilities: entry["capabilities"].as_array()?.iter().filter_map(|name| name.as_str().map(str::to_string)).collect(),
            photos: value.photos.iter().cloned().collect(),
            value,
            keys,
            action,
            island: Island::default(),
            expires_at: expires_at.min(now + REGISTRATION_LIFETIME_MS),
            started_at: entry["startedAt"].as_u64()?,
            alert: None,
            connected: false,
            timer: None,
            sent: None,
            timestamp: 0,
            sending: false,
            failures: 0,
            retry_at: 0,
        })
    }
}

#[derive(Default)]
struct State {
    next: u64,
    registrations: Vec<Registration>,
}

impl State {
    fn by_id(&mut self, id: u64) -> Option<&mut Registration> {
        self.registrations.iter_mut().find(|registration| registration.id == id)
    }

    fn by_session(&mut self, session_id: &str) -> Option<&mut Registration> {
        self.registrations.iter_mut().find(|registration| registration.session_id == session_id)
    }

    fn turn(&mut self) -> u64 {
        self.next += 1;
        self.next
    }
}

/// The data of one read (`#read`): the visible snapshot and the unread counts.
struct Read {
    snapshot: Value,
    counts: Vec<(String, i64)>,
    agents: Vec<Value>,
    /// The agents that the member does not see.
    hidden: HashSet<String>,
}

pub struct LiveActivityPush {
    host: Weak<AgentHost>,
    runtime: tokio::runtime::Handle,
    ports: Arc<dyn LiveActivityPorts>,
    state: Mutex<State>,
    /// When each working agent started to work: `(start, last seen)` in ms. The runtime has no start time of a turn.
    started: Mutex<HashMap<String, (u64, u64)>>,
    path: PathBuf,
    /// What this run wrote to the file. The lock also keeps the writes in order.
    saved: tokio::sync::Mutex<Option<Vec<Value>>>,
}

fn keys_of(secret: &[u8]) -> (Keys, [u8; 32]) {
    let derive = |label: &str| hmac(secret, &[format!("codebot live activity {label}").as_bytes()]);
    (Keys { seal: derive("seal"), tag: derive("tag") }, derive("action"))
}

impl LiveActivityPush {
    pub fn new(host: &Arc<AgentHost>, runtime: tokio::runtime::Handle, ports: Arc<dyn LiveActivityPorts>, user_data: &Path) -> Arc<Self> {
        Arc::new(Self {
            host: Arc::downgrade(host),
            runtime,
            ports,
            state: Mutex::new(State::default()),
            started: Mutex::default(),
            path: user_data.join(LIVE_ACTIVITY_FILE),
            saved: tokio::sync::Mutex::default(),
        })
    }

    /// The phones of the last run of the app.
    fn restore(self: &Arc<Self>) {
        let entries = std::fs::read_to_string(&self.path)
            .ok()
            .and_then(|text| serde_json::from_str::<Value>(&text).ok())
            .and_then(|file| file["registrations"].as_array().cloned())
            .unwrap_or_default();
        let now = now_ms();
        let ids: Vec<u64> = {
            let mut state = self.state();
            let mut ids = Vec::new();
            for entry in &entries {
                let id = state.turn();
                if let Some(registration) = Registration::from_json(entry, id, now) {
                    state.registrations.push(registration);
                    ids.push(id);
                }
            }
            ids
        };
        for id in ids {
            self.schedule(id, RESTORE_DELAY_MS);
        }
    }

    fn save(self: &Arc<Self>) {
        let me = Arc::clone(self);
        self.runtime.spawn(async move {
            let mut saved = me.saved.lock().await;
            let next: Vec<Value> = me.state().registrations.iter().map(Registration::to_json).collect();
            if saved.as_ref() != Some(&next) {
                write_file(me.path.clone(), next.clone()).await;
                *saved = Some(next);
            }
        });
    }

    fn state(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// `agents.on("event", ...)`: each agent event updates every activity after a second.
    pub fn start(self: &Arc<Self>) {
        self.restore();
        let Some(host) = self.host.upgrade() else { return };
        let me = Arc::downgrade(self);
        host.services()
            .agent_events()
            .subscribe(move |name, _| {
                if name != "event" {
                    return;
                }
                let Some(me) = me.upgrade() else { return };
                let ids: Vec<u64> = me.state().registrations.iter().map(|registration| registration.id).collect();
                for id in ids {
                    me.schedule(id, EVENT_DELAY_MS);
                }
            })
            .keep();
        // A dev server that starts, stops, fails or gets its port changes the list of the summary.
        let me = Arc::downgrade(self);
        crate::dev_servers::dev_servers().on_changed(Arc::new(move || {
            let Some(me) = me.upgrade() else { return };
            let ids: Vec<u64> = me.state().registrations.iter().filter(|registration| registration.value.summary).map(|registration| registration.id).collect();
            for id in ids {
                me.schedule(id, EVENT_DELAY_MS);
            }
        }));
    }

    /// `(start, ...)` of each working agent in ms: the time of its first sighting while it works without a break.
    /// An agent that the member sees and that does not work now loses its start; one that nobody saw for 12 minutes
    /// starts again.
    fn started_at(&self, working: &[String], visible: &[String], now: u64) -> Vec<u64> {
        let mut started = self.started.lock().unwrap_or_else(PoisonError::into_inner);
        started.retain(|id, (_, seen)| now.saturating_sub(*seen) < STARTED_KEEP_MS && (working.contains(id) || !visible.contains(id)));
        working
            .iter()
            .map(|id| {
                let entry = started.entry(id.clone()).or_insert((now, now));
                if now.saturating_sub(entry.1) > STARTED_CONTINUE_MS {
                    entry.0 = now;
                }
                entry.1 = now;
                entry.0
            })
            .collect()
    }

    /// The working agents of the summary, each with its avatar, task, start and link, and this host as a computer
    /// (`LiveActivityComputer`, or `Null` when no agent works and no dev server runs).
    fn summary_data(
        &self,
        server_id: &str,
        name: &str,
        read: &Read,
        island: &Island,
        avatar: &dyn Fn(&Value, &str) -> String,
        now: u64,
    ) -> (Vec<summary::SummaryAgent>, Value) {
        let mut agents = summary::agents_of(&read.snapshot);
        let roster = read.snapshot["agents"].as_array().cloned().unwrap_or_default();
        let visible: Vec<String> = roster.iter().filter_map(|agent| agent["id"].as_str().map(str::to_string)).collect();
        let working: Vec<String> = agents.iter().map(|agent| agent.id.clone()).collect();
        let text = props::island_text();
        for (agent, started) in agents.iter_mut().zip(self.started_at(&working, &visible, now)) {
            if let Some(entry) = roster.iter().find(|entry| entry["id"].as_str() == Some(agent.id.as_str())) {
                agent.avatar = avatar(entry, "working");
            }
            agent.task = props::plain(&island.current_task(&agent.id, &text), 240);
            agent.started_at = started / 1_000;
        }
        // The longest running agent first; the same start by name.
        agents.sort_by(|a, b| a.started_at.cmp(&b.started_at).then_with(|| a.name.cmp(&b.name)));
        let servers = summary::servers_of(&crate::dev_servers::dev_servers().list(None), &read.hidden, now);
        let computer = summary::computer_of(server_id, name, &agents, &servers);
        (agents, computer)
    }

    /// The computer of this host for the phone app while it is open (`/v1/live-activity/computer`): the same data as
    /// the summary push. `session_id` finds the avatar photos that the phone registered. `Null`: nothing to show.
    pub async fn computer(&self, session_id: Option<&str>, viewer: LiveViewer, server_id: &str, name: &str) -> Value {
        let Some(read) = self.gather(&viewer.member_id, viewer.protocol, &viewer.capabilities).await else { return Value::Null };
        let photos = session_id.and_then(|session_id| self.state().by_session(session_id).map(|registration| registration.photos.clone())).unwrap_or_default();
        let mut island = Island::default();
        island.apply_snapshot(&read.snapshot);
        let avatar = |agent: &Value, mood: &str| avatar_file(&photos, agent, mood);
        self.summary_data(server_id, name, &read, &island, &avatar, now_ms()).1
    }

    /// `register(sessionId, viewer, value)`.
    pub fn register(self: &Arc<Self>, session_id: &str, viewer: LiveViewer, value: LiveRegistration) -> Result<(), String> {
        let secret = decode_bytes(&value.secret)
            .filter(|secret| secret.len() == SECRET_BYTES)
            .ok_or_else(|| "The Live Activity secret is not valid.".to_string())?;
        let now = now_ms();
        let id = {
            let mut state = self.state();
            let previous_index = state.registrations.iter().position(|registration| registration.session_id == session_id);
            let previous = previous_index.map(|index| state.registrations.remove(index));
            let same = previous.as_ref().is_some_and(|previous| previous.value.token == value.token && previous.value.secret == value.secret);
            let previous = previous.filter(|_| same);
            let others: Vec<(u64, u64)> = state
                .registrations
                .iter()
                .filter(|other| other.value.token == value.token)
                .map(|other| (other.started_at, other.timestamp))
                .collect();
            let (keys, action) = keys_of(&secret);
            let started = others.iter().map(|(started, _)| *started).fold(previous.as_ref().map_or(now, |previous| previous.started_at), u64::min);
            let timestamp = others.iter().map(|(_, timestamp)| *timestamp).fold(previous.as_ref().map_or(0, |previous| previous.timestamp), u64::max);
            let id = state.turn();
            let registration = Registration {
                id,
                session_id: session_id.to_string(),
                member_id: viewer.member_id,
                protocol: viewer.protocol,
                capabilities: viewer.capabilities,
                photos: value.photos.iter().cloned().collect(),
                value,
                keys,
                action,
                island: previous.map(|previous| previous.island).unwrap_or_default(),
                expires_at: now + REGISTRATION_LIFETIME_MS,
                started_at: started,
                alert: None,
                connected: true,
                timer: None,
                sent: None,
                timestamp,
                sending: false,
                failures: 0,
                retry_at: 0,
            };
            let token = registration.value.token.clone();
            state.registrations.retain(|other| other.value.token != token);
            state.registrations.push(registration);
            id
        };
        self.schedule(id, 0);
        self.save();
        Ok(())
    }

    pub fn disconnected(self: &Arc<Self>, session_id: &str) {
        let id = {
            let mut state = self.state();
            let Some(registration) = state.by_session(session_id) else { return };
            registration.connected = false;
            registration.id
        };
        self.schedule(id, 0);
    }

    pub fn reconnected(&self, session_id: &str) {
        let mut state = self.state();
        let Some(registration) = state.by_session(session_id) else { return };
        registration.connected = true;
        if registration.away() {
            return;
        }
        registration.timer = None;
        registration.sent = None;
        registration.alert = None;
    }

    pub fn remove(self: &Arc<Self>, session_id: &str) {
        self.state().registrations.retain(|registration| registration.session_id != session_id);
        self.save();
    }

    fn stop(self: &Arc<Self>, id: u64) {
        self.state().registrations.retain(|registration| registration.id != id);
        self.save();
    }

    /// `#schedule(registration, delay)`: the earlier of the planned update and this one.
    fn schedule(self: &Arc<Self>, id: u64, delay: u64) {
        let now = now_ms();
        let (at, turn) = {
            let mut state = self.state();
            let turn = state.turn();
            let Some(registration) = state.by_id(id) else { return };
            if !registration.away() {
                return;
            }
            let at = (now + delay).max(registration.retry_at);
            if registration.timer.is_some_and(|(planned, _)| planned <= at) {
                return;
            }
            registration.timer = Some((at, turn));
            (at, turn)
        };
        let me = Arc::clone(self);
        self.runtime.spawn(async move {
            tokio::time::sleep(Duration::from_millis(at.saturating_sub(now))).await;
            {
                let mut state = me.state();
                let Some(registration) = state.by_id(id) else { return };
                if registration.timer.map(|(_, planned)| planned) != Some(turn) {
                    return;
                }
                registration.timer = None;
            }
            me.update(id).await;
        });
    }

    /// The host's data for one read: the runtime snapshot without the hidden agents, the member's unread counts.
    async fn gather(&self, member_id: &str, protocol: i64, capabilities: &HashSet<String>) -> Option<Read> {
        let host = self.host.upgrade()?;
        let agents = host.services().agents().list_agents().await.unwrap_or_default();
        let hidden = self.ports.hidden_agents(member_id, protocol, &agents);
        let muted = self.ports.muted_chats(member_id);
        let options = exclusions(capabilities);
        let member = member_id.to_string();
        let (snapshot, reads) = host
            .run(move |host| async move {
                let snapshot = crate::status::runtime_snapshot(&host).unwrap_or(Value::Null);
                let reads = crate::reads::list_reads(&host, &member, &options).unwrap_or(Value::Null);
                (snapshot, reads)
            })
            .await
            .ok()?;
        let snapshot = visible_snapshot(snapshot, &hidden);
        let counts = reads
            .as_object()
            .into_iter()
            .flatten()
            .filter_map(|(agent_id, read)| {
                let count = read.get("unreadCount").and_then(Value::as_f64).unwrap_or(0.0) as i64;
                (count > 0 && !hidden.contains(agent_id) && !muted.contains(agent_id)).then(|| (agent_id.clone(), count))
            })
            .collect();
        Some(Read { snapshot, counts, agents, hidden })
    }

    /// `#read(registration)`: the presentation of the member's island.
    fn present(registration: &mut Registration, read: &Read) -> Value {
        registration.island.apply_snapshot(&read.snapshot);
        registration.island.replace_unread(read.counts.clone());
        registration.island.presentation(&registration.value.server_id, &props::island_text())
    }

    /// `showsEvent(sessionId, subject, alert, startedAt)`: the activity shows the event, so the notification is not
    /// sent; its sound comes with the next update.
    async fn shows_event(self: &Arc<Self>, session_id: &str, subject: &Subject, alert: Option<String>, started_at: Option<u64>) -> bool {
        let viewer = {
            let mut state = self.state();
            let Some(registration) = state.by_session(session_id) else { return false };
            if !registration.away() || registration.failures > 0 || registration.value.summary {
                return false;
            }
            if now_ms() >= started_at.unwrap_or(registration.started_at) + ACTIVITY_LIFETIME_MS {
                return false;
            }
            (registration.id, registration.member_id.clone(), registration.protocol, registration.capabilities.clone())
        };
        let (id, member_id, protocol, capabilities) = viewer;
        let Some(read) = self.gather(&member_id, protocol, &capabilities).await else { return false };
        {
            let mut state = self.state();
            let turn = state.turn();
            let Some(registration) = state.by_id(id) else { return false };
            let presentation = Self::present(registration, &read);
            if !presentation_shows(&presentation, subject) {
                return false;
            }
            match alert {
                Some(sound) => registration.alert = Some((turn, sound)),
                None => return true,
            }
        }
        self.schedule(id, EVENT_DELAY_MS);
        true
    }

    /// `#update(registration)`.
    async fn update(self: Arc<Self>, id: u64) {
        let now = now_ms();
        let viewer = {
            let mut state = self.state();
            let Some(registration) = state.by_id(id) else { return };
            if !registration.away() {
                return;
            }
            if now >= registration.expires_at || !self.ports.member_active(&registration.member_id) {
                drop(state);
                return self.stop(id);
            }
            let wait = if now >= registration.started_at + ACTIVITY_LIFETIME_MS {
                Some(registration.expires_at - now)
            } else if registration.sending {
                Some(EVENT_DELAY_MS)
            } else if now < registration.retry_at {
                Some(0)
            } else {
                None
            };
            if let Some(wait) = wait {
                drop(state);
                return self.schedule(id, wait);
            }
            (registration.member_id.clone(), registration.protocol, registration.capabilities.clone())
        };
        let (member_id, protocol, capabilities) = viewer;
        let Some(read) = self.gather(&member_id, protocol, &capabilities).await else { return };
        let (presentation, request_thread, working) = {
            let mut state = self.state();
            let Some(registration) = state.by_id(id) else { return };
            let presentation = Self::present(registration, &read);
            let request_thread = registration.island.request_thread_id(&presentation);
            let working = registration.island.working_turn(&presentation);
            (presentation, request_thread, working)
        };
        let thread_id = match (request_thread, working) {
            (Some(thread), _) => Some(thread),
            (None, Some((agent_id, turn_id))) => self.side_thread_of_turn(agent_id, turn_id).await,
            _ => None,
        };
        let colors: HashMap<String, String> = read
            .agents
            .iter()
            .filter_map(|agent| Some((agent.get("id")?.as_str()?.to_string(), agent.get("avatarColor")?.as_str()?.to_string())))
            .collect();
        let now = now_ms();
        let (push, sent_before, alert_turn) = {
            let mut state = self.state();
            let Some(registration) = state.by_id(id) else { return };
            if !registration.away() {
                return;
            }
            let server_id = registration.value.server_id.clone();
            let unread_agents: Vec<Value> = read.snapshot["agents"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|agent| {
                    let agent_id = agent.get("id")?.as_str()?;
                    let count = read.counts.iter().find(|(id, _)| id == agent_id).map(|(_, count)| *count)?;
                    if agent.get("notifications") != Some(&Value::Bool(true)) {
                        return None;
                    }
                    let mut entry = agent.clone();
                    entry["serverId"] = json!(server_id);
                    entry["count"] = json!(count);
                    Some(entry)
                })
                .collect();
            let photos = registration.photos.clone();
            let agent_color = |agent: &Value| {
                let id = agent["id"].as_str().unwrap_or_default();
                props::head_color(agent["avatarSeed"].as_str().unwrap_or_default(), agent["avatarHue"].as_i64(), colors.get(id).map(String::as_str))
            };
            let avatar = |agent: &Value, mood: &str| avatar_file(&photos, agent, mood);
            let input = props::ViewInput {
                agent_color: &agent_color,
                avatar: &avatar,
                unread_agents,
                action_key: &registration.action,
                thread_id,
            };
            let summary = registration.value.summary.then(|| {
                let (agents, computer) =
                    self.summary_data(&server_id, &registration.value.server_name, &read, &registration.island, &avatar, now);
                let partial = registration.value.computer_count > 1;
                (
                    summary::props_of(&registration.value.server_name, &agents, Some(&computer), partial),
                    agents.into_iter().map(|agent| agent.id).collect::<Vec<_>>(),
                )
            });
            let props = match &summary {
                Some((props, _)) => Some(props.clone()),
                None => props::view(&presentation, &input),
            };
            let mode = props.as_ref().and_then(|props| props["mode"].as_str()).map(str::to_string);
            let item = if summary.is_some() { None } else { props.as_ref().and_then(|_| shown_item(&presentation)) };
            let workers = match &summary {
                Some((_, ids)) => Some(ids.clone()),
                None => props.as_ref().and_then(|_| {
                    (presentation["mode"] == "working").then(|| {
                        presentation["working"]
                            .as_array()
                            .into_iter()
                            .flatten()
                            .filter_map(|work| work["agent"]["id"].as_str().map(str::to_string))
                            .collect::<Vec<_>>()
                    })
                }),
            };
            let key = props.as_ref().map_or_else(|| "null".to_string(), Value::to_string);
            let alert = if props.is_some() { registration.alert.clone() } else { None };
            let sent = registration.sent.take();
            if alert.is_none()
                && let Some(previous) = &sent
                && previous.key == key
                && now.saturating_sub(previous.at) < KEEPALIVE_MS
            {
                let wait = previous.at + KEEPALIVE_MS - now;
                registration.sent = sent;
                drop(state);
                if props.is_some() {
                    self.schedule(id, wait);
                }
                return;
            }
            let shown_workers = sent.as_ref().and_then(|sent| sent.workers.clone());
            let finished = shown_workers.as_ref().is_some_and(|shown| match &workers {
                None => true,
                Some(workers) => shown.iter().any(|id| !workers.contains(id)),
            });
            let repeats = sent.is_none() && registration.value.away && registration.connected;
            let urgent = alert.is_some()
                || (item.is_some() && !repeats && item != sent.as_ref().and_then(|sent| sent.item.clone()))
                || finished
                || (props.is_none() && sent.is_none());
            if !urgent
                && let Some(previous) = &sent
                && previous.mode == mode
                && now.saturating_sub(previous.at) < SAME_MODE_INTERVAL_MS
            {
                let wait = previous.at + SAME_MODE_INTERVAL_MS - now;
                registration.sent = sent;
                drop(state);
                return self.schedule(id, wait);
            }
            let timestamp = (registration.timestamp + 1).max(now.div_ceil(1_000));
            registration.timestamp = timestamp;
            // Not in `key`: the time alone does not make a new state.
            let sealed = props.clone().map(|mut props| {
                props["updatedAt"] = json!(now / 1_000);
                seal_to_fit(&props, &registration.keys)
            });
            let push = json!({
                "token": registration.value.token,
                "environment": if registration.value.development { "development" } else { "production" },
                "event": if props.is_some() { "update" } else { "end" },
                "sealed": sealed,
                "timestamp": timestamp,
                "staleAt": props.as_ref().map(|_| (now + STALE_AFTER_MS) / 1_000),
                "priority": if urgent { 10 } else { 5 },
                "alert": alert.as_ref().map(|(_, sound)| json!({ "sound": sound })),
            });
            registration.sending = true;
            registration.sent = Some(SentState { key, mode, item, workers, at: now });
            (push, (sent, props.is_some()), alert.map(|(turn, _)| turn))
        };
        let (previous, has_props) = sent_before;
        let result = self.ports.send(push).await;
        let next = {
            let mut state = self.state();
            let Some(registration) = state.by_id(id) else { return };
            registration.sending = false;
            match result {
                Ok("unavailable") => {
                    registration.sent = previous;
                    registration.retry_at = now_ms() + UNAVAILABLE_RETRY_MS;
                    if !UNAVAILABLE_LOGGED.swap(true, std::sync::atomic::Ordering::Relaxed) {
                        tracing::warn!("The account service cannot send Live Activity pushes now; the app tries again in 6 hours.");
                    }
                    Some(UNAVAILABLE_RETRY_MS)
                }
                Ok(outcome) => {
                    UNAVAILABLE_LOGGED.store(false, std::sync::atomic::Ordering::Relaxed);
                    registration.failures = 0;
                    registration.retry_at = 0;
                    if registration.alert.as_ref().map(|(turn, _)| *turn) == alert_turn {
                        registration.alert = None;
                    }
                    if outcome == "gone" || !has_props { None } else { Some(KEEPALIVE_MS) }
                }
                Err(error) => {
                    registration.sent = previous;
                    registration.failures += 1;
                    let backoff = RETRY_MS.saturating_mul(1 << (registration.failures - 1).min(16)).min(RETRY_MAX_MS);
                    registration.retry_at = now_ms() + backoff;
                    tracing::warn!(error = %codebot_runtime::redaction::redact_text(&error), "Live Activity update was not sent:");
                    Some(0)
                }
            }
        };
        match next {
            Some(wait) => self.schedule(id, wait),
            None => self.stop(id),
        }
    }

    /// `sideThreadOfTurn(agentId, turnId)`: the task thread whose turn this is.
    async fn side_thread_of_turn(&self, agent_id: String, turn_id: String) -> Option<String> {
        let host = self.host.upgrade()?;
        host.run(move |host| async move {
            let tasks = crate::threads::service::list_tasks(&host, &agent_id).ok()?;
            tasks["tasks"]
                .as_array()?
                .iter()
                .find(|task| task["activeTurnId"].as_str() == Some(turn_id.as_str()))
                .and_then(|task| task["threadId"].as_str().map(str::to_string))
        })
        .await
        .ok()
        .flatten()
    }
}

impl crate::push_notifications::LiveActivityShows for LiveActivityShowsOf {
    fn shows<'a>(&'a self, session_id: &'a str, subject: &'a Subject, alert: Option<String>, started_at_ms: Option<u64>) -> Later<'a, bool> {
        Box::pin(async move {
            match self.0.upgrade() {
                Some(live) => live.shows_event(session_id, subject, alert, started_at_ms).await,
                None => false,
            }
        })
    }
}

/// The Live Activities as the push notifications ask them (`liveActivityShows`).
pub struct LiveActivityShowsOf(pub Weak<LiveActivityPush>);

/// The avatar file of an agent: the photo that the phone registered, else the Bloub of its seed.
fn avatar_file(photos: &HashMap<String, String>, agent: &Value, mood: &str) -> String {
    let id = agent["id"].as_str().unwrap_or_default();
    photos.get(id).cloned().unwrap_or_else(|| props::bloub_file(agent["avatarSeed"].as_str().unwrap_or_default(), agent.get("avatarHue"), mood))
}

/// `#sealToFit(props, keys)`: the first shorter form that fits.
fn seal_to_fit(props: &Value, keys: &Keys) -> String {
    let mut sealed = String::new();
    for candidate in props::shorter(props) {
        sealed = seal(&candidate.to_string(), keys, &nonce());
        if sealed.len() <= SEALED_LIMIT {
            break;
        }
    }
    sealed
}

/// `presentationShows(presentation, subject)`.
fn presentation_shows(presentation: &Value, subject: &Subject) -> bool {
    if subject.side_thread {
        return false;
    }
    let agent = |path: &str| presentation[path]["agent"]["id"].as_str() == Some(subject.agent_id.as_str());
    match presentation["mode"].as_str() {
        Some("message") => subject.kind == "reply" && agent("message"),
        Some("question") => subject.kind == "input" && agent("item"),
        Some("approval") => subject.kind == "approval" && agent("item"),
        Some("takeover") => subject.kind == "browser" && agent("item"),
        Some("failed") => subject.kind == "failed" && agent("item"),
        _ => false,
    }
}

/// `shownItem(presentation)`.
fn shown_item(presentation: &Value) -> Option<String> {
    let mode = presentation["mode"].as_str()?;
    let item = &presentation["item"];
    let agent = item["agent"]["id"].clone();
    let value = match mode {
        "question" | "approval" | "takeover" => json!([mode, agent, item["requestId"]]),
        "failed" => json!(["failed", agent, item["turnId"]]),
        "message" => json!(["message", presentation["message"]["agent"]["id"], presentation["message"]["messageId"]]),
        _ => return None,
    };
    Some(value.to_string())
}

/// `visibleSnapshot(snapshot, hidden)`.
fn visible_snapshot(mut snapshot: Value, hidden: &HashSet<String>) -> Value {
    if hidden.is_empty() {
        return snapshot;
    }
    if let Some(agents) = snapshot.get_mut("agents").and_then(Value::as_array_mut) {
        agents.retain(|agent| !agent["id"].as_str().is_some_and(|id| hidden.contains(id)));
    }
    for key in ["activeTurns", "work", "latestMessages", "pendingPrompts", "pendingApprovals", "pendingBrowserTakeovers", "failedTurns"] {
        if let Some(items) = snapshot.get_mut(key).and_then(Value::as_array_mut) {
            items.retain(|item| !item["agentId"].as_str().is_some_and(|id| hidden.contains(id)));
        }
    }
    snapshot
}

/// The registration of the route (`registration(body)` of `route-live-activity-push.ts`).
pub fn read_registration(body: &Value) -> Result<LiveRegistration, String> {
    let text = |field: &str| body.get(field).and_then(Value::as_str).map(str::to_string).ok_or_else(|| format!("{field} is required."));
    let photos = body
        .get("photos")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|photo| Some((photo.get("agentId")?.as_str()?.to_string(), photo.get("file")?.as_str()?.to_string())))
        .collect();
    Ok(LiveRegistration {
        server_id: text("serverId")?,
        token: text("token")?,
        development: body.get("environment").and_then(Value::as_str) == Some("development"),
        secret: text("secret")?,
        locale: text("locale")?,
        away: body.get("away") == Some(&Value::Bool(true)),
        photos,
        summary: body.get("summary") == Some(&Value::Bool(true)),
        server_name: body.get("serverName").and_then(Value::as_str).unwrap_or_default().to_string(),
        computer_count: body.get("computerCount").and_then(Value::as_i64).unwrap_or(0),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_registration_comes_back_after_a_restart_until_its_activity_is_over() {
        let secret = crate::push_notifications::base64_url(&[7u8; SECRET_BYTES]);
        let entry = json!({
            "sessionId": "session", "memberId": "member", "protocol": 10, "capabilities": ["live-activity-push-v1"],
            "startedAt": 1_000, "expiresAt": 50_000,
            "value": {
                "serverId": "server", "token": "abab", "environment": "development", "secret": secret, "locale": "en",
                "away": true, "photos": [{ "agentId": "a", "file": "avatar-a.png" }], "summary": true,
                "serverName": "MacBook Pro", "computerCount": 2,
            },
        });
        let restored = Registration::from_json(&entry, 1, 2_000).expect("the entry is valid");
        assert!(restored.away() && !restored.connected && restored.value.summary && restored.value.development);
        assert_eq!(restored.to_json(), entry);
        assert!(Registration::from_json(&entry, 1, 50_000).is_none(), "the activity is over");
        let mut broken = entry;
        broken["value"]["secret"] = json!("short");
        assert!(Registration::from_json(&broken, 1, 2_000).is_none());
    }
}
