use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use codebot_team::framing::{CHANNEL_EVENTS, CHANNEL_FILES, CHANNEL_RPC};
use codebot_team_webrtc::messages::{IcePolicy, IceServer, IceUrls};
use codebot_team_webrtc::page::{PageInbox, PageMessage, Payload};
use codebot_team_webrtc::texts;
use codebot_team_webrtc::web_link;
use serde_json::{Map, Value, json};
use tokio::sync::mpsc;
use tokio::task::AbortHandle;
use webrtc::api::APIBuilder;
use webrtc::api::setting_engine::SettingEngine;
use webrtc::data_channel::RTCDataChannel;
use webrtc::data_channel::data_channel_init::RTCDataChannelInit;
use webrtc::data_channel::data_channel_message::DataChannelMessage;
use webrtc::ice_transport::ice_candidate::{RTCIceCandidate, RTCIceCandidateInit};
use webrtc::ice_transport::ice_gatherer_state::RTCIceGathererState;
use webrtc::ice_transport::ice_gathering_state::RTCIceGatheringState;
use webrtc::ice_transport::ice_server::RTCIceServer;
use webrtc::peer_connection::RTCPeerConnection;
use webrtc::peer_connection::configuration::RTCConfiguration;
use webrtc::peer_connection::offer_answer_options::RTCOfferOptions;
use webrtc::peer_connection::peer_connection_state::RTCPeerConnectionState;
use webrtc::peer_connection::policy::bundle_policy::RTCBundlePolicy;
use webrtc::peer_connection::policy::ice_transport_policy::RTCIceTransportPolicy;
use webrtc::peer_connection::sdp::session_description::RTCSessionDescription;
use webrtc::peer_connection::signaling_state::RTCSignalingState;
use webrtc::stats::StatsReportType;

use crate::channel::{Channel, Done, NOT_OPEN};
use crate::framing::{self, Decoder};
use crate::network;
use crate::repair::{self, Next, Repair, Restarts};
use crate::signal::{self, ServerMessage, Socket, SocketEvent};

const LOG: &str = "team-webrtc-host";
const TURN_REFRESH: Duration = Duration::from_secs(45 * 60);
const SIGNAL_OPEN_PATIENCE: Duration = Duration::from_secs(10);
const PART_REPORT_PAUSE: Duration = Duration::from_secs(1);
const HEARD_IN_A_BREAK_AFTER: Duration = Duration::from_secs(2);
const SIGNAL_READY_DEADLINE: Duration = Duration::from_secs(30);
const SIGNAL_PROBE_INTERVAL: Duration = Duration::from_secs(45);
const SIGNAL_PROBE_DEADLINE: Duration = Duration::from_secs(15);
const SIGNAL_FIRST_RETRY_LIMIT_MS: u64 = 10_000;
const SIGNAL_RETRY_LIMIT_MS: u64 = 30_000;
const SIGNAL_RENEW_PAUSE: Duration = Duration::from_secs(3);
const SIGNAL_RATE_HOLD: Duration = Duration::from_secs(60);
const PATH_CHECK_DELAYS: [Duration; 2] = [Duration::from_secs(3), Duration::from_secs(10)];
const RELAYED_FRAME_DEADLINE: Duration = Duration::from_secs(30);
const GATHERING_DEADLINE: Duration = Duration::from_secs(10);
const FAILED_LINK_PAUSE_LIMIT: Duration = Duration::from_secs(5 * 60);
const DATA_CHANNEL_QUEUE_BYTES: usize = 256 * 1024;
const EGRESS_QUEUE_BYTES: usize = 4 * 1024 * 1024;
const NO_READY_CLOSE_CODE: &str = "no-ready";
const DESKTOP_LABEL: &str = "codebot.remote-desktop.signal.v1";
const INPUT_LABEL: &str = "codebot.remote-desktop.input.v1";
const INPUT_READY_MARKER: &str = "codebot-input-ready";
const EGRESS_LABEL: &str = "codebot.browser-egress.v1";
const LOSSES: [&str; 6] =
    ["no-path", "ice-restarts", "channel-closed", "bad-data", "identity-changed", "frame-timeout"];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Kind {
    Rpc,
    Events,
    Files,
    Desktop,
    Input,
    Egress,
}

const REQUIRED: [Kind; 4] = [Kind::Rpc, Kind::Events, Kind::Files, Kind::Desktop];

impl Kind {
    fn name(self) -> &'static str {
        match self {
            Kind::Rpc => "rpc",
            Kind::Events => "events",
            Kind::Files => "files",
            Kind::Desktop => "desktop",
            Kind::Input => "input",
            Kind::Egress => "egress",
        }
    }

    fn parse(name: &str) -> Option<Self> {
        [Kind::Rpc, Kind::Events, Kind::Files, Kind::Desktop, Kind::Input].into_iter().find(|kind| kind.name() == name)
    }

    fn label(self) -> &'static str {
        match self {
            Kind::Rpc => CHANNEL_RPC,
            Kind::Events => CHANNEL_EVENTS,
            Kind::Files => CHANNEL_FILES,
            Kind::Desktop => DESKTOP_LABEL,
            Kind::Input => INPUT_LABEL,
            Kind::Egress => EGRESS_LABEL,
        }
    }

    fn of_label(label: &str) -> Option<Self> {
        [Kind::Rpc, Kind::Events, Kind::Files, Kind::Desktop, Kind::Input].into_iter().find(|kind| kind.label() == label)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Timer {
    Reconnect,
    TurnRefresh,
    Repair,
    SignalReady,
    SignalProbe,
    Disconnected,
    PathCheck(usize),
}

pub enum PcEvent {
    Candidate(RTCIceCandidate),
    GatheringComplete,
    State(RTCPeerConnectionState),
    DataChannel(Arc<RTCDataChannel>),
}

pub enum ChannelEvent {
    Open,
    Message { text: bool, data: Vec<u8> },
    Closed,
    Failed,
}

pub enum Event {
    Command(PageMessage),
    Shutdown,
    Socket { peer: String, generation: u64, event: SocketEvent },
    Connection { peer: String, generation: u64, event: PcEvent },
    Channel { peer: String, generation: u64, kind: Kind, channel: Arc<RTCDataChannel>, event: ChannelEvent },
    Timer { peer: String, id: u64, timer: Timer },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Role {
    Host,
    Client,
}

impl Role {
    fn name(self) -> &'static str {
        match self {
            Role::Host => "host",
            Role::Client => "client",
        }
    }
}

struct SignalSocket {
    generation: u64,
    socket: Socket,
    open: bool,
    refusal: Option<String>,
}

struct Connection {
    generation: u64,
    pc: Arc<RTCPeerConnection>,
    local_sdp: Option<String>,
    remote_sdp: Option<String>,
    state: RTCPeerConnectionState,
}

struct Peer {
    id: String,
    parent: Option<String>,
    path_id: Option<String>,
    connected_as: String,
    clients: HashMap<String, String>,
    role: Role,
    signal_url: String,
    token: String,
    resume_token: Option<String>,
    socket: Option<SignalSocket>,
    connection_id: Option<String>,
    connection: Option<Connection>,
    ice_servers: Vec<IceServer>,
    relay_only: bool,
    private_network: bool,
    wait_for_host: bool,
    reported_path: String,
    host_waiting: bool,
    signal_up: bool,
    channels: HashMap<Kind, Channel>,
    decoders: HashMap<Kind, Decoder>,
    open_channels: Vec<Kind>,
    input_ready: bool,
    reconnect_attempt: u32,
    turn_refresh_due: Instant,
    ice_restart_pending: bool,
    repair: Option<Repair>,
    restarts: Restarts,
    connected_at: Option<Instant>,
    signal_started_at: Option<Instant>,
    signal_heard_at: Option<Instant>,
    part_reported_at: Option<Instant>,
    restart_ice_on_ready: bool,
    path_lost: bool,
    client_lost_at: Option<Instant>,
    silent_break_at: Option<Instant>,
    interrupted_at: Option<Instant>,
    relay_found: bool,
    timers: HashMap<Timer, (u64, AbortHandle)>,
    link_failures: u32,
    link_paused_until: Option<Instant>,
}

impl Peer {
    fn new(id: String, role: Role, signal_url: String, token: String, relay_only: bool) -> Self {
        Self {
            id,
            parent: None,
            path_id: None,
            connected_as: String::new(),
            clients: HashMap::new(),
            role,
            signal_url,
            token,
            resume_token: None,
            socket: None,
            connection_id: None,
            connection: None,
            ice_servers: Vec::new(),
            relay_only,
            private_network: false,
            wait_for_host: false,
            reported_path: String::new(),
            host_waiting: false,
            signal_up: false,
            channels: HashMap::new(),
            decoders: HashMap::new(),
            open_channels: Vec::new(),
            input_ready: false,
            reconnect_attempt: 0,
            turn_refresh_due: Instant::now(),
            ice_restart_pending: false,
            repair: None,
            restarts: Restarts::default(),
            connected_at: None,
            signal_started_at: None,
            signal_heard_at: None,
            part_reported_at: None,
            restart_ice_on_ready: false,
            path_lost: false,
            client_lost_at: None,
            silent_break_at: None,
            interrupted_at: None,
            relay_found: false,
            timers: HashMap::new(),
            link_failures: 0,
            link_paused_until: None,
        }
    }

    fn keeps_link(&self) -> bool {
        self.role == Role::Client && self.connection.is_some()
    }

    fn watches_signal(&self) -> bool {
        self.role == Role::Host || self.host_waiting
    }

    fn clear(&mut self, timer: Timer) {
        if let Some((_, task)) = self.timers.remove(&timer) {
            task.abort();
        }
    }

    fn end_repair(&mut self) {
        self.repair = None;
        self.clear(Timer::Repair);
        self.clear(Timer::Disconnected);
    }

    fn count_restart(&mut self) -> bool {
        let connected = self.connection.as_ref().is_some_and(|connection| connection.state == RTCPeerConnectionState::Connected);
        self.restarts.count(Instant::now(), self.connected_at.filter(|_| connected))
    }

    fn usable_ice_servers(&self) -> Vec<IceServer> {
        if self.private_network { Vec::new() } else { self.ice_servers.clone() }
    }

    fn configuration(&self) -> RTCConfiguration {
        let ice_servers = self
            .usable_ice_servers()
            .into_iter()
            .map(|server| RTCIceServer {
                urls: match server.urls {
                    IceUrls::One(url) => vec![url],
                    IceUrls::Many(urls) => urls,
                },
                username: server.username.unwrap_or_default(),
                credential: server.credential.unwrap_or_default(),
            })
            .collect();
        RTCConfiguration {
            ice_servers,
            bundle_policy: RTCBundlePolicy::MaxBundle,
            ice_transport_policy: if self.relay_only { RTCIceTransportPolicy::Relay } else { RTCIceTransportPolicy::All },
            ..RTCConfiguration::default()
        }
    }
}

struct Actor {
    peers: HashMap<String, Peer>,
    inbox: PageInbox,
    events: mpsc::UnboundedSender<Event>,
    counter: u64,
    signal_retry_at: Option<Instant>,
    signals_renewed_at: Option<Instant>,
}

type Failure = String;

fn failure(key: &str) -> Failure {
    texts::text(key)
}

fn random_fraction() -> f64 {
    let id = uuid::Uuid::new_v4();
    let bytes = id.as_bytes();
    f64::from(u16::from_be_bytes([bytes[0], bytes[1]])) / 65_536.0
}

fn fields(value: Value) -> Map<String, Value> {
    match value {
        Value::Object(map) => map,
        _ => Map::new(),
    }
}

fn post(inbox: &PageInbox, value: Value) {
    inbox.message(PageMessage::new(fields(value)));
}

fn complete(inbox: &PageInbox, command_id: &str) {
    post(inbox, json!({ "type": "command-complete", "commandId": command_id }));
}

fn command_error(inbox: &PageInbox, command_id: &str, message: &str) {
    post(inbox, json!({ "type": "command-error", "commandId": command_id, "message": message }));
}

pub fn start(inbox: PageInbox) -> mpsc::UnboundedSender<Event> {
    let (events, mut receiver) = mpsc::unbounded_channel();
    let mut actor = Actor {
        peers: HashMap::new(),
        inbox,
        events: events.clone(),
        counter: 0,
        signal_retry_at: None,
        signals_renewed_at: None,
    };
    actor.post(json!({ "type": "bridge-ready" }));
    tokio::spawn(async move {
        while let Some(event) = receiver.recv().await {
            if matches!(event, Event::Shutdown) {
                break;
            }
            actor.handle(event).await;
        }
        actor.disconnect_all();
    });
    events
}

impl Actor {
    fn post(&self, value: Value) {
        post(&self.inbox, value);
    }

    fn next(&mut self) -> u64 {
        self.counter += 1;
        self.counter
    }

    fn dropped(&self, peer: &str, reason: &str) {
        self.post(json!({ "type": "peer-disconnected", "peerId": peer, "reason": reason }));
    }

    fn set_timer(&mut self, peer: &str, timer: Timer, delay: Duration) {
        let id = self.next();
        let events = self.events.clone();
        let Some(state) = self.peers.get_mut(peer) else { return };
        let owner = state.id.clone();
        let task = tokio::spawn(async move {
            tokio::time::sleep(delay).await;
            let _ = events.send(Event::Timer { peer: owner, id, timer });
        });
        state.clear(timer);
        state.timers.insert(timer, (id, task.abort_handle()));
    }

    async fn handle(&mut self, event: Event) {
        match event {
            Event::Command(message) => self.command(message).await,
            Event::Shutdown => {}
            Event::Socket { peer, generation, event } => self.socket_event(&peer, generation, event).await,
            Event::Connection { peer, generation, event } => self.connection_event(&peer, generation, event).await,
            Event::Channel { peer, generation, kind, channel, event } => {
                self.channel_event(&peer, generation, kind, channel, event).await;
            }
            Event::Timer { peer, id, timer } => {
                let Some(state) = self.peers.get_mut(&peer) else { return };
                if state.timers.get(&timer).is_none_or(|(current, _)| *current != id) {
                    return;
                }
                state.timers.remove(&timer);
                self.timer(&peer, timer).await;
            }
        }
    }

    async fn command(&mut self, message: PageMessage) {
        let text = |key: &str| message.fields.get(key).and_then(Value::as_str).map(str::to_string);
        let flag = |key: &str| message.fields.get(key).and_then(Value::as_bool) == Some(true);
        let command_id = text("commandId").unwrap_or_default();
        let kind = text("type").unwrap_or_default();
        let peer_id = text("peerId").unwrap_or_default();
        let data = match &message.binary {
            Some(bytes) => Some(Payload::Binary(bytes.clone())),
            None => text("data").map(Payload::Text),
        };
        let result: Result<bool, Failure> = match kind.as_str() {
            "connect" => {
                let role = match text("peer").as_deref() {
                    Some("host") => Some(Role::Host),
                    Some("client") => Some(Role::Client),
                    _ => None,
                };
                match (text("signalUrl"), text("token"), role) {
                    (Some(signal_url), Some(token), Some(role)) => {
                        self.disconnect(&peer_id, "this-side");
                        let relay_only = text("iceTransportPolicy").as_deref() == Some(IcePolicy::Relay.as_str());
                        let mut state = Peer::new(peer_id.clone(), role, signal_url, token, relay_only);
                        state.private_network = role == Role::Host && flag("privateNetwork");
                        state.wait_for_host = role == Role::Client && flag("waitForHost");
                        self.peers.insert(peer_id.clone(), state);
                        self.connect_signal(&peer_id);
                        Ok(true)
                    }
                    _ => Err("The WebRTC connection command is invalid.".to_string()),
                }
            }
            "disconnect" => {
                self.disconnect(&peer_id, "this-side");
                Ok(true)
            }
            "disconnect-peer" => match self.peers.get(&peer_id).map(|state| state.parent.is_some()) {
                Some(true) => {
                    self.disconnect(&peer_id, "this-side");
                    Ok(true)
                }
                Some(false) => {
                    self.disconnect_connection(&peer_id);
                    Ok(true)
                }
                None => Err("The WebRTC peer does not exist.".to_string()),
            },
            "release-peer" => {
                self.release(&peer_id, text("pathId"));
                Ok(true)
            }
            "close-connection" => {
                if text("connection").is_none_or(|connection| self.is_connected_as(&peer_id, &connection)) {
                    self.end_connection(&peer_id, "this-side");
                }
                Ok(true)
            }
            "send" if text("connection").is_some_and(|connection| !self.is_connected_as(&peer_id, &connection)) => {
                Err(failure(NOT_OPEN))
            }
            "send" => self.send(&peer_id, text("channel").as_deref(), data, &command_id),
            "open-egress" => self.open_egress(&peer_id).await.map(|()| true),
            "close-egress" => {
                if let Some(channel) = self.peers.get(&peer_id).and_then(|state| state.channels.get(&Kind::Egress)) {
                    channel.close();
                }
                Ok(true)
            }
            "send-egress" => self.send_egress(&peer_id, data, &command_id),
            "restart-ice" => {
                if self.peers.contains_key(&peer_id) {
                    self.restart_ice(&peer_id).await.map(|()| true)
                } else {
                    Err("The WebRTC peer does not exist.".to_string())
                }
            }
            "renew-signals" => {
                self.renew_signals();
                Ok(true)
            }
            "set-private-network" => {
                self.set_private_network(&peer_id, flag("privateNetwork"));
                Ok(true)
            }
            "close" => {
                self.disconnect_all();
                Ok(true)
            }
            _ => Ok(true),
        };
        match result {
            Ok(true) => complete(&self.inbox, &command_id),
            Ok(false) => {}
            Err(message) => command_error(&self.inbox, &command_id, &message),
        }
    }

    fn done(&self, command_id: &str) -> Done {
        let inbox = self.inbox.clone();
        let command_id = command_id.to_string();
        Box::new(move |result| match result {
            Ok(()) => complete(&inbox, &command_id),
            Err(key) => command_error(&inbox, &command_id, &texts::text(key)),
        })
    }

    fn send(&mut self, peer: &str, channel: Option<&str>, data: Option<Payload>, command_id: &str) -> Result<bool, Failure> {
        let done = self.done(command_id);
        let state = self.peers.get(peer).ok_or("The WebRTC peer does not exist.")?;
        let mut kind = channel.and_then(Kind::parse);
        if kind == Some(Kind::Input)
            && !(state.input_ready && state.channels.get(&Kind::Input).is_some_and(Channel::is_open))
        {
            kind = Some(Kind::Desktop);
        }
        let lane = kind.and_then(|kind| state.channels.get(&kind)).filter(|lane| lane.is_open());
        let (Some(lane), Some(data)) = (lane, data) else { return Err(failure(NOT_OPEN)) };
        let maximum = state
            .connection
            .as_ref()
            .and_then(|connection| connection.remote_sdp.as_deref())
            .map_or(0, network::max_message_size);
        let frames = framing::encode(data, maximum).map_err(|_| failure("error.remote.webRtcCommandFailed"))?;
        lane.send(frames, Some(done));
        Ok(false)
    }

    fn send_egress(&mut self, peer: &str, data: Option<Payload>, command_id: &str) -> Result<bool, Failure> {
        let done = self.done(command_id);
        let lane = self
            .peers
            .get(peer)
            .ok_or("The WebRTC peer does not exist.")?
            .channels
            .get(&Kind::Egress)
            .filter(|lane| lane.is_open());
        let (Some(lane), Some(data)) = (lane, data) else { return Err(failure(NOT_OPEN)) };
        let frame = match data {
            Payload::Text(text) => framing::Frame::Text(text),
            Payload::Binary(bytes) => framing::Frame::Binary(bytes),
        };
        lane.send(vec![frame], Some(done));
        Ok(false)
    }

    async fn open_egress(&mut self, peer: &str) -> Result<(), Failure> {
        let state = self.peers.get(peer).ok_or("The WebRTC peer does not exist.")?;
        let ready = state.role == Role::Client && state.channels.get(&Kind::Rpc).is_some_and(Channel::is_open);
        let Some(connection) = state.connection.as_ref().filter(|_| ready) else { return Err(failure(NOT_OPEN)) };
        if state.channels.get(&Kind::Egress).is_some_and(Channel::is_open) {
            return Ok(());
        }
        let generation = connection.generation;
        let options = RTCDataChannelInit { ordered: Some(true), ..RTCDataChannelInit::default() };
        let channel = connection
            .pc
            .create_data_channel(Kind::Egress.label(), Some(options))
            .await
            .map_err(|_| failure(NOT_OPEN))?;
        self.bind_channel(peer, generation, Kind::Egress, channel).await;
        Ok(())
    }

    fn renew_signals(&mut self) {
        if self.signals_renewed_at.is_some_and(|at| at.elapsed() < SIGNAL_RENEW_PAUSE) {
            return;
        }
        self.signals_renewed_at = Some(Instant::now());
        let roots: Vec<String> =
            self.peers.values().filter(|state| state.parent.is_none()).map(|state| state.id.clone()).collect();
        for peer in roots {
            self.restart_repair(&peer);
            self.replace_signal(&peer);
        }
    }

    fn restart_repair(&mut self, peer: &str) {
        let now = Instant::now();
        let Some(repair) = self.peers.get_mut(peer).and_then(|state| state.repair.as_mut()) else { return };
        repair.start_again(now);
        let delay = repair.delay(now, random_fraction());
        self.report_path_lost(peer);
        self.set_timer(peer, Timer::Repair, delay);
    }

    fn replace_signal(&mut self, peer: &str) {
        let Some(state) = self.peers.get_mut(peer) else { return };
        state.clear(Timer::Reconnect);
        state.clear(Timer::SignalReady);
        state.clear(Timer::SignalProbe);
        state.restart_ice_on_ready = true;
        state.reconnect_attempt = 0;
        state.signal_up = false;
        if let Some(socket) = state.socket.take() {
            socket.socket.close();
        }
        self.connect_signal(peer);
    }

    fn set_private_network(&mut self, peer: &str, private_network: bool) {
        let Some(host) = self.peers.get_mut(peer) else { return };
        if host.role != Role::Host || host.parent.is_some() || host.private_network == private_network {
            return;
        }
        host.private_network = private_network;
        let servers: Vec<Value> = host.usable_ice_servers().iter().map(IceServer::to_value).collect();
        for client in host.clients.values().cloned().collect::<Vec<_>>() {
            if let Some(state) = self.peers.get_mut(&client) {
                state.private_network = private_network;
            }
            if private_network {
                self.disconnect(&client, "private-network");
            }
        }
        self.post(json!({ "type": "ice-servers", "peerId": peer, "iceServers": servers }));
    }

    fn connect_signal(&mut self, peer: &str) {
        let generation = self.next();
        let held = self.signal_retry_at.is_some_and(|at| at > Instant::now());
        let events = self.events.clone();
        let Some(state) = self.peers.get_mut(peer) else { return };
        if state.socket.is_some() {
            return;
        }
        if held {
            return self.schedule_reconnect(peer);
        }
        let owner = state.id.clone();
        let socket = Socket::open(state.signal_url.clone(), move |event| {
            let _ = events.send(Event::Socket { peer: owner.clone(), generation, event });
        });
        state.signal_started_at = Some(Instant::now());
        state.socket = Some(SignalSocket { generation, socket, open: false, refusal: None });
    }

    fn schedule_reconnect(&mut self, peer: &str) {
        let Some(state) = self.peers.get(peer) else { return };
        if state.timers.contains_key(&Timer::Reconnect) {
            return;
        }
        let first_down = self
            .peers
            .values()
            .filter(|other| other.parent.is_none() && !other.signal_up && other.signal_url == state.signal_url)
            .map(|other| other.id.as_str())
            .min()
            == Some(peer);
        let attempt = state.reconnect_attempt;
        let hold = self.signal_retry_at.and_then(|at| at.checked_duration_since(Instant::now()));
        let backoff = if attempt == 0 {
            500 + (random_fraction() * 3_500.0) as u64
        } else {
            let limit = if first_down { SIGNAL_FIRST_RETRY_LIMIT_MS } else { SIGNAL_RETRY_LIMIT_MS };
            let base = limit.min(500_u64.saturating_mul(1 << attempt.min(16)));
            (base as f64 * (0.5 + random_fraction() / 2.0)) as u64
        };
        let held_for = hold.map(|hold| hold + Duration::from_millis((random_fraction() * 5_000.0) as u64));
        let delay = Duration::from_millis(backoff).max(held_for.unwrap_or_default());
        if let Some(state) = self.peers.get_mut(peer) {
            state.reconnect_attempt += 1;
        }
        if hold.is_some() {
            self.post(json!({ "type": "signal-held", "peerId": peer, "retryInMs": delay.as_millis() as u64 }));
        }
        self.set_timer(peer, Timer::Reconnect, delay);
    }

    fn send_hello(&mut self, peer: &str) {
        let Some(state) = self.peers.get_mut(peer) else { return };
        let mut hello = json!({
            "type": "hello",
            "version": signal::PROTOCOL_VERSION,
            "peer": state.role.name(),
            "token": state.resume_token.as_ref().unwrap_or(&state.token),
        });
        if state.role == Role::Host {
            hello["multiplex"] = json!(true);
            if !state.private_network {
                hello["capabilities"] = json!([web_link::CAPABILITY]);
            }
        }
        if state.wait_for_host || state.keeps_link() {
            hello["waitForHost"] = json!(true);
        }
        if let Some(socket) = &state.socket {
            socket.socket.send(hello.to_string());
        }
        self.await_ready(peer, SIGNAL_READY_DEADLINE);
    }

    fn await_ready(&mut self, peer: &str, deadline: Duration) {
        let Some(state) = self.peers.get_mut(peer) else { return };
        if !state.watches_signal() {
            return;
        }
        state.clear(Timer::SignalProbe);
        self.set_timer(peer, Timer::SignalReady, deadline);
    }

    fn probe_later(&mut self, peer: &str) {
        let Some(state) = self.peers.get_mut(peer) else { return };
        if !state.watches_signal() {
            return;
        }
        state.clear(Timer::SignalReady);
        self.set_timer(peer, Timer::SignalProbe, SIGNAL_PROBE_INTERVAL);
    }

    async fn timer(&mut self, peer: &str, timer: Timer) {
        match timer {
            Timer::Reconnect => self.connect_signal(peer),
            Timer::SignalReady => {
                let Some(state) = self.peers.get_mut(peer) else { return };
                let Some(socket) = state.socket.take() else { return };
                socket.socket.close();
                state.signal_up = false;
                state.host_waiting = false;
                self.post(json!({ "type": "signal-closed", "peerId": peer, "code": NO_READY_CLOSE_CODE, "terminal": false }));
                self.schedule_reconnect(peer);
            }
            Timer::SignalProbe => {
                let refresh = json!({ "type": "turn-refresh", "version": signal::PROTOCOL_VERSION, "connectionId": null });
                if self.send_signal(peer, &refresh).is_ok() {
                    self.await_ready(peer, SIGNAL_PROBE_DEADLINE);
                }
            }
            Timer::TurnRefresh => {
                let refresh = json!({ "type": "turn-refresh", "version": signal::PROTOCOL_VERSION, "connectionId": null });
                if self.send_signal(peer, &refresh).is_err() {
                    self.set_timer(peer, Timer::TurnRefresh, TURN_REFRESH);
                }
            }
            Timer::Repair => self.run_repair(peer).await,
            Timer::Disconnected => self.hold_or_end_client(peer),
            Timer::PathCheck(_) => self.report_path(peer, false).await,
        }
    }

    fn hold_or_end_client(&mut self, peer: &str) {
        if !self.lost(peer) {
            return;
        }
        let now = Instant::now();
        let left = self
            .peers
            .get(peer)
            .filter(|state| state.connected_at.is_some())
            .and_then(|state| state.client_lost_at)
            .and_then(|at| repair::time_to_hold(now.duration_since(at)));
        let Some(left) = left else {
            self.disconnect(peer, "no-path");
            return;
        };
        self.set_timer(peer, Timer::Disconnected, left);
        let lost = self
            .peers
            .values()
            .filter_map(|state| state.client_lost_at.map(|at| (state.id.clone(), now.duration_since(at))))
            .collect();
        if let Some(client) = repair::client_to_end(lost) {
            self.disconnect(&client, "no-path");
        }
    }

    fn lost(&self, peer: &str) -> bool {
        self.peers
            .get(peer)
            .and_then(|state| state.connection.as_ref())
            .is_some_and(|connection| connection.state != RTCPeerConnectionState::Connected)
    }

    fn send_signal(&self, peer: &str, message: &Value) -> Result<(), Failure> {
        let state = self.peers.get(peer).ok_or("The WebRTC peer does not exist.")?;
        let owner = match &state.parent {
            Some(parent) => self.peers.get(parent),
            None => Some(state),
        };
        match owner.and_then(|owner| owner.socket.as_ref()).filter(|socket| socket.open) {
            Some(socket) if socket.socket.send(message.to_string()) => Ok(()),
            _ => Err(failure("error.remote.signalNotConnected")),
        }
    }

    async fn socket_event(&mut self, peer: &str, generation: u64, event: SocketEvent) {
        let Some(state) = self.peers.get_mut(peer) else { return };
        let Some(socket) = state.socket.as_mut().filter(|socket| socket.generation == generation) else { return };
        match event {
            SocketEvent::Open => {
                socket.open = true;
                self.post(json!({ "type": "signal-open", "peerId": peer }));
                self.send_hello(peer);
            }
            SocketEvent::Text(text) => {
                state.signal_heard_at = Some(Instant::now());
                if let Some(code) = signal::error_code(&text) {
                    socket.refusal = Some(code);
                }
                match signal::decode(&text) {
                    Ok(message) => {
                        if let Err(error) = self.handle_signal(peer, message).await {
                            self.fail_peer(peer, &error);
                        }
                    }
                    Err(()) => return self.fail_protocol(peer),
                }
                if self.peers.get(peer).and_then(|state| state.socket.as_ref()).is_some_and(|socket| socket.generation == generation) {
                    self.probe_later(peer);
                }
            }
            SocketEvent::Closed(code) => {
                let refusal = socket.refusal.clone();
                state.socket = None;
                state.signal_up = false;
                state.clear(Timer::SignalReady);
                state.clear(Timer::SignalProbe);
                let lost_wait = state.host_waiting && !state.keeps_link();
                state.host_waiting = false;
                if state.role == Role::Host || lost_wait {
                    self.post(json!({ "type": "signal-closed", "peerId": peer, "code": code.to_string(), "terminal": code == 4000 }));
                }
                if code == 4000 {
                    self.disconnect(peer, "signal-replaced");
                    self.dropped(peer, "signal-replaced");
                    return;
                }
                if code == 1008 && refusal.is_none_or(|refusal| refusal == "rate_limited") {
                    self.signal_retry_at = Some(Instant::now() + SIGNAL_RATE_HOLD);
                }
                self.schedule_reconnect(peer);
            }
        }
    }

    fn fail_protocol(&mut self, peer: &str) {
        self.post(json!({
            "type": "peer-error",
            "peerId": peer,
            "code": "protocol_error",
            "message": failure("error.remote.signalFrameUnreadable"),
            "terminal": true,
        }));
        self.disconnect(peer, "signal-protocol");
        self.dropped(peer, "signal-protocol");
    }

    fn fail_peer(&mut self, peer: &str, error: &str) {
        tracing::warn!(target: LOG, "The WebRTC connection failed: {error}");
        self.post(json!({
            "type": "peer-error",
            "peerId": peer,
            "code": "webrtc_error",
            "message": failure("error.remote.webRtcFailed"),
        }));
    }

    fn mark_signal_up(&mut self, peer: &str) {
        let Some(state) = self.peers.get_mut(peer) else { return };
        state.reconnect_attempt = 0;
        if std::mem::replace(&mut state.signal_up, true) {
            return;
        }
        let url = state.signal_url.clone();
        let waiting: Vec<String> = self
            .peers
            .values()
            .filter(|other| {
                other.parent.is_none() && !other.signal_up && other.signal_url == url && other.timers.contains_key(&Timer::Reconnect)
            })
            .map(|other| other.id.clone())
            .collect();
        for other in waiting {
            if let Some(state) = self.peers.get_mut(&other) {
                state.reconnect_attempt = 0;
            }
            self.set_timer(&other, Timer::Reconnect, Duration::from_millis((random_fraction() * 1_000.0) as u64));
        }
    }

    async fn handle_signal(&mut self, peer: &str, message: ServerMessage) -> Result<(), Failure> {
        let Some(state) = self.peers.get_mut(peer) else { return Ok(()) };
        let role = state.role;
        let is_root_host = role == Role::Host && state.parent.is_none();
        match message {
            ServerMessage::Ignored => Ok(()),
            ServerMessage::HostWaiting { resume_token } => {
                state.host_waiting = true;
                state.resume_token = Some(resume_token);
                let keeps_link = state.keeps_link();
                self.mark_signal_up(peer);
                if !keeps_link {
                    self.post(json!({ "type": "host-waiting", "peerId": peer }));
                }
                Ok(())
            }
            ServerMessage::AccountProfileChanged => {
                self.post(json!({ "type": "account-profile-changed", "peerId": peer }));
                Ok(())
            }
            ServerMessage::AccountServersChanged => {
                self.post(json!({ "type": "account-servers-changed", "peerId": peer }));
                Ok(())
            }
            ServerMessage::Error { code, message } => {
                if code == "rate_limited" {
                    self.signal_retry_at = Some(Instant::now() + SIGNAL_RATE_HOLD);
                    if let Some(socket) = self.peers.get_mut(peer).and_then(|state| state.socket.take()) {
                        socket.socket.close();
                        self.schedule_reconnect(peer);
                    }
                }
                let stale_relay = code == "permission_denied" && role == Role::Host;
                let terminal = matches!(code.as_str(), "session_revoked" | "authentication_required" | "host_busy")
                    || (code == "permission_denied" && !stale_relay);
                self.post(json!({ "type": "peer-error", "peerId": peer, "code": code, "message": message, "terminal": terminal }));
                if terminal {
                    self.disconnect(peer, "signal-refused");
                    self.dropped(peer, "signal-refused");
                }
                Ok(())
            }
            ServerMessage::Ready { connection_id, resume_token, ice_servers } => {
                self.ready(peer, connection_id, resume_token, ice_servers).await
            }
            ServerMessage::PeerReady(ready) if role == Role::Host => self.peer_ready(peer, ready).await,
            ServerMessage::PeerReady(_) => Ok(()),
            message => {
                let connection_id = match &message {
                    ServerMessage::Description { connection_id, .. }
                    | ServerMessage::Candidate { connection_id, .. }
                    | ServerMessage::IceRestart { connection_id, .. }
                    | ServerMessage::Disconnect { connection_id } => connection_id.clone(),
                    ServerMessage::WebPathOffer(offer) => offer.connection_id.clone(),
                    _ => return Ok(()),
                };
                if !is_root_host {
                    return self.relayed(peer, message).await;
                }
                let child = self.peers.get(peer).and_then(|host| {
                    host.clients
                        .values()
                        .find(|child| {
                            self.peers.get(*child).is_some_and(|child| child.connection_id.as_deref() == Some(&connection_id))
                        })
                        .cloned()
                });
                let Some(child) = child else { return Ok(()) };
                match tokio::time::timeout(RELAYED_FRAME_DEADLINE, self.relayed(&child, message)).await {
                    Ok(Ok(())) => {}
                    Ok(Err(error)) => {
                        self.fail_peer(&child, &error);
                        self.disconnect(&child, "frame-timeout");
                    }
                    Err(_) => {
                        self.fail_peer(&child, "A relayed frame timed out.");
                        self.disconnect(&child, "frame-timeout");
                    }
                }
                Ok(())
            }
        }
    }

    async fn ready(
        &mut self,
        peer: &str,
        connection_id: Option<String>,
        resume_token: String,
        ice_servers: Vec<IceServer>,
    ) -> Result<(), Failure> {
        self.mark_signal_up(peer);
        let Some(state) = self.peers.get_mut(peer) else { return Ok(()) };
        if state.host_waiting && connection_id.is_none() {
            state.resume_token = Some(resume_token);
            return Ok(());
        }
        state.host_waiting = false;
        let turn_refresh = connection_id.is_none();
        let client = if state.role == Role::Client && state.connection_id.is_some() { state.connection.as_ref() } else { None };
        let mut restart = false;
        if let Some(connection) = client {
            restart = state.restart_ice_on_ready || connection.state != RTCPeerConnectionState::Connected;
            if !restart && turn_refresh {
                restart = selected_path(&connection.pc).await.is_none_or(|selected| selected.relay);
            }
        }
        state.restart_ice_on_ready = false;
        state.resume_token = Some(resume_token);
        if connection_id.is_some() {
            state.connection_id = connection_id;
        }
        state.ice_servers = ice_servers;
        let servers = state.ice_servers.clone();
        let children: Vec<String> = state.clients.values().cloned().collect();
        for child in children {
            let Some(state) = self.peers.get_mut(&child) else { continue };
            state.ice_servers = servers.clone();
            if let Some(connection) = &state.connection
                && let Err(error) = connection.pc.set_configuration(state.configuration()).await
            {
                tracing::debug!(target: LOG, "New relay servers were not taken: {error}");
            }
            let usable: Vec<Value> = state.usable_ice_servers().iter().map(IceServer::to_value).collect();
            self.post(json!({ "type": "ice-servers", "peerId": child, "iceServers": usable }));
        }
        let Some(state) = self.peers.get_mut(peer) else { return Ok(()) };
        if let Some(connection) = &state.connection
            && let Err(error) = connection.pc.set_configuration(state.configuration()).await
        {
            tracing::debug!(target: LOG, "New relay servers were not taken: {error}");
        }
        let delay = if state.role == Role::Client && state.connection.is_some() && !restart && !turn_refresh {
            state.turn_refresh_due.saturating_duration_since(Instant::now())
        } else {
            TURN_REFRESH
        };
        state.turn_refresh_due = Instant::now() + delay;
        let usable: Vec<Value> = state.usable_ice_servers().iter().map(IceServer::to_value).collect();
        self.set_timer(peer, Timer::TurnRefresh, delay);
        self.post(json!({ "type": "ice-servers", "peerId": peer, "iceServers": usable }));
        self.post(json!({ "type": "signal-ready", "peerId": peer }));
        let Some(state) = self.peers.get_mut(peer) else { return Ok(()) };
        if restart {
            state.ice_restart_pending = true;
        }
        if state.ice_restart_pending {
            self.retry_ice_restart(peer).await;
        }
        let Some(state) = self.peers.get(peer) else { return Ok(()) };
        let Some(connection_id) = state.connection_id.clone() else { return Ok(()) };
        if state.role != Role::Client || state.connection.is_some() {
            return Ok(());
        }
        let (pc, generation) = self.create_connection(peer).await?;
        for kind in [Kind::Rpc, Kind::Events, Kind::Files, Kind::Desktop, Kind::Input] {
            let options = RTCDataChannelInit { ordered: Some(true), ..RTCDataChannelInit::default() };
            let channel = pc.create_data_channel(kind.label(), Some(options)).await.map_err(|error| error.to_string())?;
            self.bind_channel(peer, generation, kind, channel).await;
        }
        let offer = pc.create_offer(None).await.map_err(|error| error.to_string())?;
        self.send_offer(peer, &connection_id, &pc, offer).await
    }

    async fn send_offer(
        &mut self,
        peer: &str,
        connection_id: &str,
        pc: &RTCPeerConnection,
        offer: RTCSessionDescription,
    ) -> Result<(), Failure> {
        let sdp = offer.sdp.clone();
        pc.set_local_description(offer).await.map_err(|error| error.to_string())?;
        if let Some(connection) = self.peers.get_mut(peer).and_then(|state| state.connection.as_mut()) {
            connection.local_sdp = Some(sdp.clone());
        }
        self.post_offer(peer, connection_id, &sdp)
    }

    fn post_offer(&self, peer: &str, connection_id: &str, sdp: &str) -> Result<(), Failure> {
        let message = json!({
            "type": "offer",
            "version": signal::PROTOCOL_VERSION,
            "connectionId": connection_id,
            "channel": "team",
            "sdp": sdp,
        });
        self.send_signal(peer, &message)
    }

    async fn peer_ready(&mut self, host: &str, ready: signal::PeerReady) -> Result<(), Failure> {
        let Some(state) = self.peers.get(host) else { return Ok(()) };
        let mut child = state.clients.get(&ready.session_id).cloned();
        if let Some(existing) = &child
            && !ready.resumed
        {
            self.disconnect(existing, "new-session");
            child = None;
        }
        let Some(state) = self.peers.get_mut(host) else { return Ok(()) };
        if child.is_none() && state.link_paused_until.is_some_and(|until| until > Instant::now()) {
            let refuse = json!({ "type": "disconnect", "version": signal::PROTOCOL_VERSION, "connectionId": ready.connection_id });
            return self.send_signal(host, &refuse);
        }
        let child = match child {
            Some(child) => child,
            None => {
                let id = uuid::Uuid::new_v4().to_string();
                let mut client = Peer::new(id.clone(), Role::Host, state.signal_url.clone(), state.token.clone(), state.relay_only);
                client.parent = Some(host.to_string());
                client.ice_servers = state.ice_servers.clone();
                client.private_network = state.private_network;
                state.clients.insert(ready.session_id.clone(), id.clone());
                self.peers.insert(id.clone(), client);
                id
            }
        };
        let Some(client) = self.peers.get_mut(&child) else { return Ok(()) };
        client.connection_id = Some(ready.connection_id.clone());
        let connected = client.connection.is_some();
        self.post(json!({
            "type": "incoming-peer",
            "peerId": child,
            "hostId": host,
            "connectionId": ready.connection_id,
            "sessionId": ready.session_id,
            "userId": ready.user_id,
            "membershipId": ready.membership_id,
            "role": ready.role,
            "sessionExpiresAt": ready.session_expires_at,
        }));
        if connected {
            return Ok(());
        }
        let created = self.create_connection(&child).await;
        let Some(state) = self.peers.get_mut(host) else { return Ok(()) };
        match created {
            Ok(_) => {
                state.link_failures = 0;
                state.link_paused_until = None;
                Ok(())
            }
            Err(error) => {
                state.link_failures += 1;
                let pause = Duration::from_secs(1 << state.link_failures.min(12)).min(FAILED_LINK_PAUSE_LIMIT);
                state.link_paused_until = Some(Instant::now() + pause);
                self.disconnect(&child, "this-side");
                Err(error)
            }
        }
    }

    async fn create_connection(&mut self, peer: &str) -> Result<(Arc<RTCPeerConnection>, u64), Failure> {
        let generation = self.next();
        let state = self.peers.get(peer).ok_or("The WebRTC peer does not exist.")?;
        let mut settings = SettingEngine::default();
        settings.set_ip_filter(Box::new(network::is_usable_local_address));
        let pc = APIBuilder::new()
            .with_setting_engine(settings)
            .build()
            .new_peer_connection(state.configuration())
            .await
            .map_err(|error| error.to_string())?;
        let pc = Arc::new(pc);
        let sender = {
            let events = self.events.clone();
            let peer = peer.to_string();
            move |event| {
                let _ = events.send(Event::Connection { peer: peer.clone(), generation, event });
            }
        };
        let send = sender.clone();
        pc.on_ice_candidate(Box::new(move |candidate| {
            if let Some(candidate) = candidate {
                send(PcEvent::Candidate(candidate));
            }
            Box::pin(async {})
        }));
        let send = sender.clone();
        pc.on_ice_gathering_state_change(Box::new(move |gathering| {
            if gathering == RTCIceGathererState::Complete {
                send(PcEvent::GatheringComplete);
            }
            Box::pin(async {})
        }));
        let send = sender.clone();
        pc.on_peer_connection_state_change(Box::new(move |connection_state| {
            send(PcEvent::State(connection_state));
            Box::pin(async {})
        }));
        let events = self.events.clone();
        let owner = peer.to_string();
        pc.on_data_channel(Box::new(move |channel| {
            match Kind::of_label(channel.label()) {
                Some(kind) => listen(&events, &owner, generation, kind, &channel),
                None if channel.label() == EGRESS_LABEL => listen(&events, &owner, generation, Kind::Egress, &channel),
                None => {}
            }
            let _ = events.send(Event::Connection {
                peer: owner.clone(),
                generation,
                event: PcEvent::DataChannel(channel),
            });
            Box::pin(async {})
        }));
        let state = self.peers.get_mut(peer).ok_or("The WebRTC peer does not exist.")?;
        state.connection = Some(Connection {
            generation,
            pc: Arc::clone(&pc),
            local_sdp: None,
            remote_sdp: None,
            state: RTCPeerConnectionState::New,
        });
        state.restarts = Restarts::default();
        state.connected_at = None;
        state.client_lost_at = None;
        state.silent_break_at = None;
        state.interrupted_at = None;
        state.relay_found = false;
        state.open_channels.clear();
        Ok((pc, generation))
    }

    async fn relayed(&mut self, peer: &str, message: ServerMessage) -> Result<(), Failure> {
        let Some(state) = self.peers.get_mut(peer) else { return Ok(()) };
        match message {
            ServerMessage::WebPathOffer(offer) => {
                if state.parent.is_some() && !state.private_network {
                    state.path_id = Some(offer.path_id.clone());
                    self.post(json!({
                        "type": "web-path-offer",
                        "peerId": peer,
                        "connectionId": offer.connection_id,
                        "pathId": offer.path_id,
                        "token": offer.token,
                        "expiresInMs": offer.expires_in.as_millis() as u64,
                    }));
                }
                Ok(())
            }
            ServerMessage::Disconnect { connection_id } if state.connection_id.as_deref() == Some(&connection_id) => {
                if state.parent.is_some() {
                    state.connection_id = None;
                    self.disconnect(peer, "other-side");
                    return Ok(());
                }
                self.close_connection(peer);
                self.dropped(peer, "other-side");
                Ok(())
            }
            ServerMessage::Description { offer: true, connection_id, channel, sdp }
                if channel == "team" && state.connection_id.as_deref() == Some(&connection_id) =>
            {
                let known = state
                    .connection
                    .as_ref()
                    .and_then(|connection| connection.remote_sdp.as_deref())
                    .and_then(network::fingerprint);
                let other_identity =
                    known.zip(network::fingerprint(&sdp)).is_some_and(|(known, offered)| known != offered);
                if state.parent.is_some() && other_identity {
                    self.end_connection(peer, "identity-changed");
                }
                let Some(state) = self.peers.get_mut(peer) else { return Ok(()) };
                let current = state.connection.as_ref().and_then(|connection| connection.remote_sdp.as_deref());
                let restarts = current.is_some_and(|current| network::ice_ufrag(current) != network::ice_ufrag(&sdp));
                if restarts && !state.count_restart() {
                    self.drop_connection(peer, "ice-restarts");
                    return Ok(());
                }
                let private = state.private_network;
                let offered = if private { network::private_sdp(&sdp) } else { sdp };
                let pc = match &state.connection {
                    Some(connection) => Arc::clone(&connection.pc),
                    None => self.create_connection(peer).await?.0,
                };
                if restarts {
                    finish_gathering(&pc).await;
                }
                let description = RTCSessionDescription::offer(offered.clone()).map_err(|error| error.to_string())?;
                pc.set_remote_description(description).await.map_err(|error| error.to_string())?;
                let answer = pc.create_answer(None).await.map_err(|error| error.to_string())?;
                let local = answer.sdp.clone();
                pc.set_local_description(answer).await.map_err(|error| error.to_string())?;
                if let Some(connection) = self.peers.get_mut(peer).and_then(|state| state.connection.as_mut()) {
                    connection.remote_sdp = Some(offered);
                    connection.local_sdp = Some(local.clone());
                }
                let sdp = if private { network::private_sdp(&local) } else { local };
                let message = json!({
                    "type": "answer",
                    "version": signal::PROTOCOL_VERSION,
                    "connectionId": connection_id,
                    "channel": "team",
                    "sdp": sdp,
                });
                self.send_signal(peer, &message)
            }
            ServerMessage::Description { offer: false, connection_id, channel, sdp }
                if channel == "team" && state.connection_id.as_deref() == Some(&connection_id) =>
            {
                let previous = state
                    .connection
                    .as_ref()
                    .and_then(|connection| connection.remote_sdp.as_deref())
                    .and_then(network::fingerprint);
                if previous.is_some_and(|previous| network::fingerprint(&sdp) != Some(previous)) {
                    self.drop_connection(peer, "identity-changed");
                    return Ok(());
                }
                let Some(connection) = state.connection.as_mut() else { return Ok(()) };
                if connection.pc.signaling_state() != RTCSignalingState::HaveLocalOffer {
                    return Ok(());
                }
                let description = RTCSessionDescription::answer(sdp.clone()).map_err(|error| error.to_string())?;
                connection.pc.set_remote_description(description).await.map_err(|error| error.to_string())?;
                connection.remote_sdp = Some(sdp);
                if let Some(repair) = state.repair.as_mut() {
                    repair.answered(Instant::now());
                }
                self.post(json!({ "type": "peer-answered", "peerId": peer }));
                Ok(())
            }
            ServerMessage::Candidate { connection_id, channel, candidate, sdp_mid, line }
                if channel == "team" && state.connection_id.as_deref() == Some(&connection_id) =>
            {
                if state.private_network && !network::is_private_candidate(&candidate) {
                    return Ok(());
                }
                let Some(connection) = &state.connection else { return Ok(()) };
                let init = RTCIceCandidateInit { candidate, sdp_mid, sdp_mline_index: line, username_fragment: None };
                if let Err(error) = connection.pc.add_ice_candidate(init).await {
                    tracing::debug!(target: LOG, "A network candidate of the other device was not used: {error}");
                }
                Ok(())
            }
            ServerMessage::IceRestart { connection_id, channel }
                if channel == "team" && state.connection_id.as_deref() == Some(&connection_id) =>
            {
                self.restart_ice(peer).await
            }
            _ => Ok(()),
        }
    }

    async fn restart_ice(&mut self, peer: &str) -> Result<(), Failure> {
        let Some(state) = self.peers.get_mut(peer) else { return Ok(()) };
        if state.role != Role::Client {
            return Ok(());
        }
        let (Some(connection_id), Some(connection)) = (state.connection_id.clone(), &state.connection) else {
            return Ok(());
        };
        let pc = Arc::clone(&connection.pc);
        if pc.ice_gathering_state() == RTCIceGatheringState::Gathering {
            state.ice_restart_pending = true;
            return Ok(());
        }
        let unanswered = pc.signaling_state() == RTCSignalingState::HaveLocalOffer;
        if !state.count_restart() {
            self.drop_connection(peer, "ice-restarts");
            return Ok(());
        }
        if unanswered && let Some(offer) = pc.local_description().await {
            return self.post_offer(peer, &connection_id, &offer.sdp);
        }
        let options = RTCOfferOptions { ice_restart: true, ..RTCOfferOptions::default() };
        let offer = pc.create_offer(Some(options)).await.map_err(|error| error.to_string())?;
        self.send_offer(peer, &connection_id, &pc, offer).await
    }

    async fn retry_ice_restart(&mut self, peer: &str) {
        let Some(state) = self.peers.get_mut(peer) else { return };
        let open = state.socket.as_ref().is_some_and(|socket| socket.open);
        if !state.ice_restart_pending
            || state.role != Role::Client
            || state.connection.is_none()
            || state.connection_id.is_none()
            || !open
        {
            return;
        }
        state.ice_restart_pending = false;
        if self.restart_ice(peer).await.is_err()
            && let Some(state) = self.peers.get_mut(peer)
        {
            state.ice_restart_pending = true;
        }
    }

    async fn connection_event(&mut self, peer: &str, generation: u64, event: PcEvent) {
        let Some(state) = self.peers.get_mut(peer) else { return };
        if state.connection.as_ref().is_none_or(|connection| connection.generation != generation) {
            return;
        }
        match event {
            PcEvent::Candidate(candidate) => {
                let Ok(init) = candidate.to_json() else { return };
                if candidate.typ.to_string() == "relay" {
                    state.relay_found = true;
                }
                let Some(connection_id) = state.connection_id.clone() else { return };
                if state.private_network && !network::is_private_candidate(&init.candidate) {
                    return;
                }
                let message = json!({
                    "type": "ice-candidate",
                    "version": signal::PROTOCOL_VERSION,
                    "connectionId": connection_id,
                    "channel": "team",
                    "candidate": init.candidate,
                    "sdpMid": init.sdp_mid.filter(|mid| !mid.is_empty()).unwrap_or_else(|| "0".to_string()),
                    "sdpMLineIndex": init.sdp_mline_index,
                });
                if let Err(error) = self.send_signal(peer, &message) {
                    tracing::debug!(target: LOG, "A network candidate was not sent: {error}");
                }
            }
            PcEvent::GatheringComplete => {
                let relay_expected = state.usable_ice_servers().iter().any(|server| {
                    let urls = match &server.urls {
                        IceUrls::One(url) => std::slice::from_ref(url),
                        IceUrls::Many(urls) => urls.as_slice(),
                    };
                    urls.iter().any(|url| url.starts_with("turn:") || url.starts_with("turns:"))
                });
                if state.role == Role::Client && !state.relay_found && relay_expected {
                    self.post(json!({ "type": "path-blocked", "peerId": peer }));
                }
                self.retry_ice_restart(peer).await;
            }
            PcEvent::State(connection_state) => self.state_changed(peer, connection_state).await,
            PcEvent::DataChannel(channel) => {
                if channel.label() == EGRESS_LABEL {
                    if state.role == Role::Host {
                        self.bind_channel(peer, generation, Kind::Egress, channel).await;
                    }
                } else if let Some(kind) = Kind::of_label(channel.label()) {
                    self.adopt_channel(peer, kind, channel).await;
                }
            }
        }
    }

    async fn state_changed(&mut self, peer: &str, connection_state: RTCPeerConnectionState) {
        let Some(state) = self.peers.get_mut(peer) else { return };
        let Some(connection) = state.connection.as_mut() else { return };
        let before = std::mem::replace(&mut connection.state, connection_state);
        let child = state.parent.is_some();
        match connection_state {
            RTCPeerConnectionState::Connected => {
                let restored = std::mem::replace(&mut state.path_lost, false);
                state.connected_at = Some(Instant::now());
                state.client_lost_at = None;
                state.silent_break_at = None;
                state.end_repair();
                self.report_path(peer, true).await;
                for (index, delay) in PATH_CHECK_DELAYS.into_iter().enumerate() {
                    self.set_timer(peer, Timer::PathCheck(index), delay);
                }
                if restored {
                    self.post(json!({ "type": "peer-path-restored", "peerId": peer }));
                }
            }
            RTCPeerConnectionState::Disconnected | RTCPeerConnectionState::Failed => {
                if before == RTCPeerConnectionState::Connected {
                    state.restarts.settle(Instant::now(), state.connected_at);
                    state.silent_break_at = Some(Instant::now());
                }
                state.interrupted_at.get_or_insert_with(Instant::now);
                let failed = connection_state == RTCPeerConnectionState::Failed;
                if !child {
                    self.repair_path(peer, failed).await;
                    return;
                }
                if !failed {
                    return;
                }
                state.client_lost_at.get_or_insert_with(Instant::now);
                if !state.path_lost {
                    self.report_path_lost(peer);
                }
                self.set_timer(peer, Timer::Disconnected, repair::LOST_CLIENT_LIMIT);
            }
            RTCPeerConnectionState::Closed => self.dropped(peer, "connection-closed"),
            _ => {}
        }
    }

    async fn repair_path(&mut self, peer: &str, failed: bool) {
        let now = Instant::now();
        let Some(state) = self.peers.get_mut(peer) else { return };
        if state.role != Role::Client {
            return;
        }
        if state.repair.is_none() {
            let repair = Repair::new(now, state.connected_at.is_some());
            let delay = repair.delay(now, random_fraction());
            state.repair = Some(repair);
            self.report_path_lost(peer);
            self.set_timer(peer, Timer::Repair, delay);
        } else if failed && state.restarts.last_at().is_none_or(|at| now.duration_since(at) >= repair::OFFER_GAP) {
            self.run_repair(peer).await;
        }
    }

    fn report_path_lost(&mut self, peer: &str) {
        let Some(state) = self.peers.get_mut(peer).filter(|state| state.connected_at.is_some()) else { return };
        state.path_lost = true;
        self.post(json!({ "type": "peer-path-lost", "peerId": peer }));
    }

    async fn run_repair(&mut self, peer: &str) {
        if !self.lost(peer) {
            return;
        }
        let now = Instant::now();
        let Some(state) = self.peers.get_mut(peer) else { return };
        let offered_at = state.restarts.last_at();
        let Some(repair) = state.repair.as_mut() else { return };
        match repair.next(now, offered_at) {
            Next::GiveUp => {
                self.disconnect(peer, "no-path");
                self.dropped(peer, "no-path");
            }
            Next::Wait(delay) => self.set_timer(peer, Timer::Repair, delay),
            Next::Try => {
                let delay = repair.delay(now, random_fraction());
                self.set_timer(peer, Timer::Repair, delay);
                self.try_repair(peer, now).await;
            }
        }
    }

    async fn try_repair(&mut self, peer: &str, now: Instant) {
        if self.signal_retry_at.is_some_and(|at| at > now) {
            return;
        }
        let Some(state) = self.peers.get_mut(peer) else { return };
        if state.host_waiting && state.signal_up {
            return;
        }
        let opening = state.socket.is_some() && !state.signal_up;
        if opening && state.signal_started_at.is_some_and(|at| now.duration_since(at) < SIGNAL_OPEN_PATIENCE) {
            return;
        }
        let first = state.repair.as_ref().is_some_and(Repair::is_first_try);
        let signal_answers = first || state.signal_heard_at > state.restarts.last_at();
        if state.socket.is_none() || !state.signal_up || !signal_answers {
            self.replace_signal(peer);
            return;
        }
        state.ice_restart_pending = true;
        self.retry_ice_restart(peer).await;
    }

    async fn report_path(&mut self, peer: &str, always: bool) {
        let Some(state) = self.peers.get_mut(peer) else { return };
        let Some(connection) = state.connection.as_ref().filter(|connection| connection.state == RTCPeerConnectionState::Connected)
        else {
            return;
        };
        let Some(selected) = selected_path(&connection.pc).await else { return };
        let key = format!("{} {} {} {}", selected.relay, selected.route, selected.home, selected.tailscale);
        if !always && key == state.reported_path {
            return;
        }
        state.reported_path = key;
        let mut message = json!({
            "type": "ice-path",
            "peerId": peer,
            "side": state.role.name(),
            "path": if selected.relay { "relay" } else { "p2p" },
            "route": selected.route,
            "home": selected.home,
            "tailscale": selected.tailscale,
        });
        if always && let Some(since) = state.interrupted_at.take() {
            message["interruptedMs"] = json!(since.elapsed().as_millis() as u64);
        }
        self.post(message);
    }

    async fn bind_channel(&mut self, peer: &str, generation: u64, kind: Kind, channel: Arc<RTCDataChannel>) {
        if !(kind == Kind::Egress && self.peers.get(peer).is_some_and(|state| state.role == Role::Host)) {
            listen(&self.events, peer, generation, kind, &channel);
        }
        self.adopt_channel(peer, kind, channel).await;
    }

    async fn adopt_channel(&mut self, peer: &str, kind: Kind, channel: Arc<RTCDataChannel>) {
        let queue = if kind == Kind::Egress { EGRESS_QUEUE_BYTES } else { DATA_CHANNEL_QUEUE_BYTES };
        let channel = Channel::new(channel, queue).await;
        let Some(state) = self.peers.get_mut(peer) else { return };
        if let Some(previous) = state.channels.insert(kind, channel)
            && kind == Kind::Egress
        {
            previous.close();
        }
        state.decoders.insert(kind, Decoder::default());
        if kind == Kind::Input {
            state.input_ready = false;
        }
    }

    async fn channel_event(
        &mut self,
        peer: &str,
        generation: u64,
        kind: Kind,
        channel: Arc<RTCDataChannel>,
        event: ChannelEvent,
    ) {
        let Some(state) = self.peers.get_mut(peer) else { return };
        let Some(connection) = state.connection.as_ref().filter(|connection| connection.generation == generation) else {
            return;
        };
        if !state.channels.contains_key(&kind) || !Arc::ptr_eq(&state.channels[&kind].data, &channel) {
            return;
        }
        match event {
            ChannelEvent::Open => {
                if kind == Kind::Egress {
                    self.post(json!({ "type": "egress-open", "peerId": peer }));
                    return;
                }
                if kind == Kind::Input && state.role == Role::Host {
                    state.channels[&kind].send(vec![framing::Frame::Text(INPUT_READY_MARKER.to_string())], None);
                    post(&self.inbox, json!({ "type": "peer-input-lane", "peerId": peer }));
                }
                if !state.open_channels.contains(&kind) {
                    state.open_channels.push(kind);
                }
                if !REQUIRED.contains(&kind) || !REQUIRED.iter().all(|kind| state.open_channels.contains(kind)) {
                    return;
                }
                let local = connection.local_sdp.as_deref().and_then(network::fingerprint);
                let remote = connection.remote_sdp.as_deref().and_then(network::fingerprint);
                match (local, remote) {
                    (Some(local), Some(remote)) => {
                        state.connected_as = remote.clone();
                        let connection_id = state.connection_id.clone();
                        self.post(json!({
                            "type": "peer-connected",
                            "peerId": peer,
                            "connectionId": connection_id,
                            "localFingerprint": local,
                            "remoteFingerprint": remote,
                        }));
                    }
                    _ => self.fail_peer(peer, "The WebRTC DTLS fingerprint is unavailable."),
                }
            }
            ChannelEvent::Message { text, data } => {
                if let Some(since) = state.silent_break_at.take_if(|since| since.elapsed() >= HEARD_IN_A_BREAK_AFTER) {
                    tracing::info!(
                        target: LOG,
                        peer = %peer,
                        "WebRTC {} connection: the path counts as lost, but data still arrives after {} s.",
                        state.role.name(),
                        since.elapsed().as_secs()
                    );
                }
                let payload = if text {
                    String::from_utf8(data).map(|text| Some(Payload::Text(text))).map_err(|_| "A text frame is not UTF-8.")
                } else if kind == Kind::Egress {
                    Ok(Some(Payload::Binary(data)))
                } else {
                    state.decoders.entry(kind).or_default().push(&data)
                };
                let payload = match payload {
                    Ok(Some(payload)) => payload,
                    Ok(None) => {
                        let now = Instant::now();
                        let quiet = state.part_reported_at.is_none_or(|at| now.duration_since(at) >= PART_REPORT_PAUSE);
                        if state.role == Role::Client && quiet {
                            state.part_reported_at = Some(now);
                            self.post(json!({ "type": "peer-heard", "peerId": peer }));
                        }
                        return;
                    }
                    Err(error) => {
                        let kept = state.path_id.is_some();
                        self.fail_peer(peer, error);
                        if kept {
                            return self.end_connection(peer, "bad-data");
                        }
                        self.disconnect_connection(peer);
                        self.dropped(peer, "bad-data");
                        return;
                    }
                };
                if kind == Kind::Input && state.role == Role::Client && payload.as_text() == Some(INPUT_READY_MARKER) {
                    state.input_ready = true;
                    return;
                }
                let (event, channel) = if kind == Kind::Egress { ("egress-data", None) } else { ("data", Some(kind.name())) };
                let mut message = fields(json!({ "type": event, "peerId": peer }));
                if let Some(channel) = channel {
                    message.insert("channel".into(), json!(channel));
                }
                self.inbox.message(PageMessage::with_data(message, payload));
            }
            ChannelEvent::Failed => {
                if kind == Kind::Input || kind == Kind::Egress {
                    return;
                }
                self.post(json!({
                    "type": "peer-error",
                    "peerId": peer,
                    "code": "data_channel_error",
                    "message": texts::text_with("error.remote.dataChannelFailed", &[("kind", kind.name())]),
                }));
            }
            ChannelEvent::Closed => {
                state.open_channels.retain(|open| *open != kind);
                match kind {
                    Kind::Input => state.input_ready = false,
                    Kind::Egress => {
                        state.channels.remove(&kind);
                        self.post(json!({ "type": "egress-closed", "peerId": peer }));
                    }
                    _ => self.drop_connection(peer, "channel-closed"),
                }
            }
        }
    }

    fn drop_connection(&mut self, peer: &str, reason: &str) {
        let Some(state) = self.peers.get(peer) else { return };
        if state.parent.is_some() {
            return self.disconnect(peer, reason);
        }
        self.disconnect_connection(peer);
        self.dropped(peer, reason);
    }

    fn disconnect_connection(&mut self, peer: &str) {
        let Some(state) = self.peers.get(peer) else { return };
        if let Some(connection_id) = &state.connection_id {
            let message = json!({ "type": "disconnect", "version": signal::PROTOCOL_VERSION, "connectionId": connection_id });
            let _ = self.send_signal(peer, &message);
        }
        if state.channels.contains_key(&Kind::Egress) {
            self.post(json!({ "type": "egress-closed", "peerId": peer }));
        }
        self.close_connection(peer);
    }

    fn close_connection(&mut self, peer: &str) {
        let Some(state) = self.peers.get_mut(peer) else { return };
        for index in 0..PATH_CHECK_DELAYS.len() {
            state.clear(Timer::PathCheck(index));
        }
        state.end_repair();
        if let Some(connection) = state.connection.take() {
            tokio::spawn(async move {
                let _ = connection.pc.close().await;
            });
        }
        state.connection_id = None;
        state.channels.clear();
        state.decoders.clear();
        state.open_channels.clear();
        state.input_ready = false;
        state.connected_as.clear();
    }

    fn is_connected_as(&self, peer: &str, connection: &str) -> bool {
        self.peers.get(peer).is_some_and(|state| state.connected_as == connection)
    }

    fn release(&mut self, peer: &str, path_id: Option<String>) {
        let Some(state) = self.peers.get_mut(peer).filter(|state| state.path_id.is_some() && state.path_id == path_id)
        else {
            return;
        };
        state.path_id = None;
        if state.connection.is_none() {
            self.disconnect(peer, "no-path");
        }
    }

    fn end_connection(&mut self, peer: &str, reason: &str) {
        let Some(state) = self.peers.get_mut(peer).filter(|state| state.connection.is_some()) else { return };
        let connection_id = state.connection_id.clone();
        state.path_lost = false;
        state.client_lost_at = None;
        let egress = state.channels.contains_key(&Kind::Egress);
        self.close_connection(peer);
        if let Some(state) = self.peers.get_mut(peer) {
            state.connection_id = connection_id;
        }
        if egress {
            self.post(json!({ "type": "egress-closed", "peerId": peer }));
        }
        self.post(json!({ "type": "peer-connection-closed", "peerId": peer, "reason": reason }));
    }

    fn disconnect(&mut self, peer: &str, reason: &str) {
        let Some(state) = self.peers.get(peer) else { return };
        if state.path_id.is_some() && LOSSES.contains(&reason) {
            return self.end_connection(peer, reason);
        }
        let parent = state.parent.clone();
        for child in state.clients.values().cloned().collect::<Vec<_>>() {
            self.disconnect(&child, reason);
        }
        if let Some(parent) = parent.as_deref().and_then(|parent| self.peers.get_mut(parent)) {
            parent.clients.retain(|_, child| child != peer);
        }
        self.disconnect_connection(peer);
        if let Some(mut state) = self.peers.remove(peer) {
            for (_, (_, task)) in state.timers.drain() {
                task.abort();
            }
            if let Some(socket) = state.socket.take() {
                socket.socket.close();
            }
        }
        if parent.is_some() {
            self.dropped(peer, reason);
        }
    }

    fn disconnect_all(&mut self) {
        let roots: Vec<String> =
            self.peers.values().filter(|state| state.parent.is_none()).map(|state| state.id.clone()).collect();
        for peer in roots {
            self.disconnect(&peer, "this-side");
        }
    }
}

async fn finish_gathering(pc: &RTCPeerConnection) {
    let deadline = Instant::now() + GATHERING_DEADLINE;
    while pc.ice_gathering_state() == RTCIceGatheringState::Gathering && Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

fn listen(
    events: &mpsc::UnboundedSender<Event>,
    peer: &str,
    generation: u64,
    kind: Kind,
    channel: &Arc<RTCDataChannel>,
) {
    let sender = {
        let events = events.clone();
        let peer = peer.to_string();
        let channel = Arc::downgrade(channel);
        move |event| {
            if let Some(channel) = channel.upgrade() {
                let _ = events.send(Event::Channel { peer: peer.clone(), generation, kind, channel, event });
            }
        }
    };
    let send = sender.clone();
    channel.on_open(Box::new(move || {
        send(ChannelEvent::Open);
        Box::pin(async {})
    }));
    let send = sender.clone();
    channel.on_message(Box::new(move |message: DataChannelMessage| {
        send(ChannelEvent::Message { text: message.is_string, data: message.data.to_vec() });
        Box::pin(async {})
    }));
    let send = sender.clone();
    channel.on_error(Box::new(move |_| {
        send(ChannelEvent::Failed);
        Box::pin(async {})
    }));
    channel.on_close(Box::new(move || {
        sender(ChannelEvent::Closed);
        Box::pin(async {})
    }));
}

struct Selected {
    relay: bool,
    route: String,
    home: bool,
    tailscale: bool,
}

async fn selected_path(pc: &RTCPeerConnection) -> Option<Selected> {
    let pair = pc.sctp().transport().ice_transport().get_selected_candidate_pair().await?;
    let round_trip = pc.get_stats().await.reports.values().find_map(|report| match report {
        StatsReportType::CandidatePair(stats) if stats.nominated => Some(stats.current_round_trip_time),
        _ => None,
    });
    let relay = pair.local.typ.to_string() == "relay" || pair.remote.typ.to_string() == "relay";
    Some(Selected {
        relay,
        route: network::route(Some(&pair.local), Some(&pair.remote)),
        home: network::is_home_path(&pair.local, &pair.remote, round_trip),
        tailscale: !relay && network::is_tailscale_path(&pair.local, &pair.remote),
    })
}
