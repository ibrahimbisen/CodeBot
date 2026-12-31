//! The messages of `team-webrtc-bridge.ts`: the commands the bridge posts to the page (`BridgeCommand`) and the
//! page's messages (`bridgeMessageSchema`, decoded as zod does: one field of the wrong type refuses the whole
//! message), and the bridge's events (`TeamWebRtcBridgeEvents`).
use serde_json::{Map, Value, json};

use crate::js::utf16_len;
use crate::page::{PageMessage, Payload};
use crate::web_path::WebPathOffer;

/// `TeamWebRtcChannel`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Channel {
    Rpc,
    Events,
    Files,
    Desktop,
    /// Input of the remote screen (mouse, keys) on its own lane, so a large video frame on `Desktop` does not delay it.
    /// The page sends it on `Desktop` when the other side has no input lane.
    Input,
}

impl Channel {
    pub fn as_str(self) -> &'static str {
        match self {
            Channel::Rpc => "rpc",
            Channel::Events => "events",
            Channel::Files => "files",
            Channel::Desktop => "desktop",
            Channel::Input => "input",
        }
    }

    pub fn parse(text: &str) -> Option<Self> {
        match text {
            "rpc" => Some(Channel::Rpc),
            "events" => Some(Channel::Events),
            "files" => Some(Channel::Files),
            "desktop" => Some(Channel::Desktop),
            "input" => Some(Channel::Input),
            _ => None,
        }
    }
}

/// `RemoteMemberRole`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Role {
    Owner,
    Admin,
    Member,
}

impl Role {
    pub fn as_str(self) -> &'static str {
        match self {
            Role::Owner => "owner",
            Role::Admin => "admin",
            Role::Member => "member",
        }
    }

    pub fn parse(text: &str) -> Option<Self> {
        match text {
            "owner" => Some(Role::Owner),
            "admin" => Some(Role::Admin),
            "member" => Some(Role::Member),
            _ => None,
        }
    }
}

/// The path of a connection (`"p2p" | "relay"`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PathKind {
    P2p,
    Relay,
}

impl PathKind {
    pub fn as_str(self) -> &'static str {
        match self {
            PathKind::P2p => "p2p",
            PathKind::Relay => "relay",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LinkPath {
    Direct,
    Tailscale,
    Relay,
}

impl LinkPath {
    pub fn of(path: PathKind, tailscale: bool) -> Self {
        match path {
            PathKind::Relay => LinkPath::Relay,
            PathKind::P2p if tailscale => LinkPath::Tailscale,
            PathKind::P2p => LinkPath::Direct,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            LinkPath::Direct => "direct",
            LinkPath::Tailscale => "tailscale",
            LinkPath::Relay => "relay",
        }
    }
}

/// Which side a page peer is (`"host" | "client"`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PeerSide {
    Host,
    Client,
}

impl PeerSide {
    pub fn as_str(self) -> &'static str {
        match self {
            PeerSide::Host => "host",
            PeerSide::Client => "client",
        }
    }
}

/// `iceTransportPolicy`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum IcePolicy {
    #[default]
    All,
    Relay,
}

impl IcePolicy {
    pub fn as_str(self) -> &'static str {
        match self {
            IcePolicy::All => "all",
            IcePolicy::Relay => "relay",
        }
    }
}

/// `urls` of an ICE server.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum IceUrls {
    One(String),
    Many(Vec<String>),
}

/// `IceServer` (`iceServerSchema`'s output: `urls`, then `username` and `credential` when present).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IceServer {
    pub urls: IceUrls,
    pub username: Option<String>,
    pub credential: Option<String>,
}

impl IceServer {
    pub fn to_value(&self) -> Value {
        let mut map = Map::new();
        map.insert(
            "urls".into(),
            match &self.urls {
                IceUrls::One(url) => json!(url),
                IceUrls::Many(urls) => json!(urls),
            },
        );
        if let Some(username) = &self.username {
            map.insert("username".into(), json!(username));
        }
        if let Some(credential) = &self.credential {
            map.insert("credential".into(), json!(credential));
        }
        Value::Object(map)
    }

    /// `iceServerSchema.parse(value)`: an object with `urls` (a string or an array of strings) and optional string
    /// `username` and `credential`; other keys are dropped.
    pub fn decode(value: &Value) -> Option<Self> {
        let object = value.as_object()?;
        let urls = match object.get("urls")? {
            Value::String(url) => IceUrls::One(url.clone()),
            Value::Array(items) => {
                IceUrls::Many(items.iter().map(|item| item.as_str().map(str::to_string)).collect::<Option<_>>()?)
            }
            _ => return None,
        };
        let optional = |key: &str| -> Option<Option<String>> {
            match object.get(key) {
                None => Some(None),
                Some(Value::String(text)) => Some(Some(text.clone())),
                Some(_) => None,
            }
        };
        Some(Self { urls, username: optional("username")?, credential: optional("credential")? })
    }
}

/// The DTLS fingerprints of a connected peer (`binding`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Binding {
    pub local_fingerprint: String,
    pub remote_fingerprint: String,
}

/// The `incoming` event's connection.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IncomingConnection {
    pub host_id: String,
    pub connection_id: String,
    pub session_id: String,
    pub user_id: String,
    pub membership_id: String,
    pub role: Role,
    /// Seconds since the epoch.
    pub session_expires_at: i64,
}

/// The input of `connect`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConnectInput {
    pub peer_id: String,
    pub signal_url: String,
    pub token: String,
    pub peer: PeerSide,
    pub private_network: Option<bool>,
    pub wait_for_host: Option<bool>,
}

/// `BridgeCommand`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Command {
    Connect { input: ConnectInput, ice_transport_policy: IcePolicy, lan_address: Option<String> },
    PrepareSignal { peer_id: String, signal_url: String },
    SetPrivateNetwork { peer_id: String, private_network: bool },
    Disconnect { peer_id: String },
    DisconnectPeer { peer_id: String },
    ReleasePeer { peer_id: String, path_id: String },
    CloseConnection { peer_id: String, connection: String },
    RestartIce { peer_id: String },
    /// `peerId: "all"`.
    RenewSignals,
    /// `peerId: "all"`.
    Close,
    OpenEgress { peer_id: String },
    CloseEgress { peer_id: String },
    /// `peerId: "all"`.
    Ping,
    SendEgress { peer_id: String, data: Payload },
    Send { peer_id: String, connection: Option<String>, channel: Channel, data: Payload },
}

impl Command {
    /// The command's `type`.
    pub fn kind(&self) -> &'static str {
        match self {
            Command::Connect { .. } => "connect",
            Command::PrepareSignal { .. } => "prepare-signal",
            Command::SetPrivateNetwork { .. } => "set-private-network",
            Command::Disconnect { .. } => "disconnect",
            Command::DisconnectPeer { .. } => "disconnect-peer",
            Command::ReleasePeer { .. } => "release-peer",
            Command::CloseConnection { .. } => "close-connection",
            Command::RestartIce { .. } => "restart-ice",
            Command::RenewSignals => "renew-signals",
            Command::Close => "close",
            Command::OpenEgress { .. } => "open-egress",
            Command::CloseEgress { .. } => "close-egress",
            Command::Ping => "ping",
            Command::SendEgress { .. } => "send-egress",
            Command::Send { .. } => "send",
        }
    }

    /// `{ ...command, commandId }` as the bridge posts it (key order of the TS object).
    pub fn to_message(&self, command_id: &str) -> PageMessage {
        let mut map = Map::new();
        map.insert("type".into(), json!(self.kind()));
        let mut data = None;
        match self {
            Command::Connect { input, ice_transport_policy, lan_address } => {
                map.insert("peerId".into(), json!(input.peer_id));
                map.insert("signalUrl".into(), json!(input.signal_url));
                map.insert("token".into(), json!(input.token));
                map.insert("peer".into(), json!(input.peer.as_str()));
                if let Some(private_network) = input.private_network {
                    map.insert("privateNetwork".into(), json!(private_network));
                }
                if let Some(wait_for_host) = input.wait_for_host {
                    map.insert("waitForHost".into(), json!(wait_for_host));
                }
                map.insert("iceTransportPolicy".into(), json!(ice_transport_policy.as_str()));
                if let Some(lan_address) = lan_address {
                    map.insert("lanAddress".into(), json!(lan_address));
                }
            }
            Command::PrepareSignal { peer_id, signal_url } => {
                map.insert("peerId".into(), json!(peer_id));
                map.insert("signalUrl".into(), json!(signal_url));
            }
            Command::SetPrivateNetwork { peer_id, private_network } => {
                map.insert("peerId".into(), json!(peer_id));
                map.insert("privateNetwork".into(), json!(private_network));
            }
            Command::ReleasePeer { peer_id, path_id } => {
                map.insert("peerId".into(), json!(peer_id));
                map.insert("pathId".into(), json!(path_id));
            }
            Command::CloseConnection { peer_id, connection } => {
                map.insert("peerId".into(), json!(peer_id));
                map.insert("connection".into(), json!(connection));
            }
            Command::Disconnect { peer_id }
            | Command::DisconnectPeer { peer_id }
            | Command::RestartIce { peer_id }
            | Command::OpenEgress { peer_id }
            | Command::CloseEgress { peer_id } => {
                map.insert("peerId".into(), json!(peer_id));
            }
            Command::RenewSignals | Command::Close | Command::Ping => {
                map.insert("peerId".into(), json!("all"));
            }
            Command::SendEgress { peer_id, data: payload } => {
                map.insert("peerId".into(), json!(peer_id));
                data = Some(payload.clone());
            }
            Command::Send { peer_id, connection, channel, data: payload } => {
                map.insert("peerId".into(), json!(peer_id));
                if let Some(connection) = connection {
                    map.insert("connection".into(), json!(connection));
                }
                map.insert("channel".into(), json!(channel.as_str()));
                data = Some(payload.clone());
            }
        }
        let message = match data {
            Some(payload) => {
                // `data` sits where the TS object has it (after `channel`), then `commandId`.
                let mut message = PageMessage::with_data(map, payload);
                message.fields.insert("commandId".into(), json!(command_id));
                message
            }
            None => {
                map.insert("commandId".into(), json!(command_id));
                PageMessage::new(map)
            }
        };
        message
    }
}

/// A page message as `bridgeMessageSchema` gives it (every field optional).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct BridgeMessage {
    pub kind: Option<String>,
    pub command_id: Option<String>,
    pub peer_id: Option<String>,
    pub host_id: Option<String>,
    pub channel: Option<Channel>,
    pub data: Option<Payload>,
    pub path: Option<PathKind>,
    pub route: Option<String>,
    pub side: Option<PeerSide>,
    pub url: Option<String>,
    pub error_code: Option<i64>,
    pub error_text: Option<String>,
    pub code: Option<String>,
    pub message: Option<String>,
    pub terminal: Option<bool>,
    pub connection_id: Option<String>,
    pub session_id: Option<String>,
    pub user_id: Option<String>,
    pub membership_id: Option<String>,
    pub role: Option<Role>,
    pub session_expires_at: Option<i64>,
    pub local_fingerprint: Option<String>,
    pub remote_fingerprint: Option<String>,
    pub ice_servers: Option<Vec<IceServer>>,
    pub retry_in_ms: Option<f64>,
    pub reason: Option<String>,
    pub interrupted_ms: Option<f64>,
    pub stalled_ms: Option<f64>,
    pub home: Option<bool>,
    pub tailscale: Option<bool>,
    pub path_id: Option<String>,
    pub token: Option<String>,
    pub expires_in_ms: Option<f64>,
}

/// JavaScript's `Number.isSafeInteger`.
fn safe_integer(value: &Value) -> Option<i64> {
    let number = value.as_f64()?;
    if number.fract() != 0.0 || number.abs() > 9_007_199_254_740_991.0 {
        return None;
    }
    Some(number as i64)
}

/// `bridgeMessageSchema.parse(message)`; `Err(field)` names the first field that zod refuses.
pub fn decode_bridge_message(message: &PageMessage) -> Result<BridgeMessage, String> {
    let fields = &message.fields;
    let fail = |key: &str| Err::<BridgeMessage, String>(key.to_string());
    let text = |key: &str| -> Result<Option<String>, String> {
        match fields.get(key) {
            None => Ok(None),
            Some(Value::String(value)) => Ok(Some(value.clone())),
            Some(_) => Err(key.to_string()),
        }
    };
    let mut out = BridgeMessage {
        kind: text("type")?,
        command_id: text("commandId")?,
        peer_id: text("peerId")?,
        host_id: text("hostId")?,
        route: text("route")?,
        url: text("url")?,
        error_text: text("errorText")?,
        code: text("code")?,
        message: text("message")?,
        connection_id: text("connectionId")?,
        session_id: text("sessionId")?,
        user_id: text("userId")?,
        membership_id: text("membershipId")?,
        reason: text("reason")?,
        path_id: text("pathId")?,
        token: text("token")?,
        ..BridgeMessage::default()
    };
    out.channel = match fields.get("channel") {
        None => None,
        Some(value) => match value.as_str().and_then(Channel::parse) {
            Some(channel) => Some(channel),
            None => return fail("channel"),
        },
    };
    out.data = match (&message.binary, fields.get("data")) {
        (Some(bytes), _) => Some(Payload::Binary(bytes.clone())),
        (None, None) => None,
        (None, Some(Value::String(value))) => Some(Payload::Text(value.clone())),
        (None, Some(_)) => return fail("data"),
    };
    out.path = match fields.get("path") {
        None => None,
        Some(Value::String(value)) if value == "p2p" => Some(PathKind::P2p),
        Some(Value::String(value)) if value == "relay" => Some(PathKind::Relay),
        Some(_) => return fail("path"),
    };
    out.side = match fields.get("side") {
        None => None,
        Some(Value::String(value)) if value == "host" => Some(PeerSide::Host),
        Some(Value::String(value)) if value == "client" => Some(PeerSide::Client),
        Some(_) => return fail("side"),
    };
    out.error_code = match fields.get("errorCode") {
        None => None,
        Some(value) => match safe_integer(value) {
            Some(number) => Some(number),
            None => return fail("errorCode"),
        },
    };
    out.terminal = match fields.get("terminal") {
        None => None,
        Some(Value::Bool(value)) => Some(*value),
        Some(_) => return fail("terminal"),
    };
    out.home = match fields.get("home") {
        None => None,
        Some(Value::Bool(value)) => Some(*value),
        Some(_) => return fail("home"),
    };
    out.tailscale = match fields.get("tailscale") {
        None => None,
        Some(Value::Bool(value)) => Some(*value),
        Some(_) => return fail("tailscale"),
    };
    out.role = match fields.get("role") {
        None => None,
        Some(value) => match value.as_str().and_then(Role::parse) {
            Some(role) => Some(role),
            None => return fail("role"),
        },
    };
    out.session_expires_at = match fields.get("sessionExpiresAt") {
        None => None,
        Some(value) => match safe_integer(value).filter(|number| *number > 0) {
            Some(number) => Some(number),
            None => return fail("sessionExpiresAt"),
        },
    };
    for (key, slot) in [("localFingerprint", &mut out.local_fingerprint), ("remoteFingerprint", &mut out.remote_fingerprint)]
    {
        *slot = match fields.get(key) {
            None => None,
            Some(Value::String(value)) if (1..=256).contains(&utf16_len(value)) => Some(value.clone()),
            Some(_) => return fail(key),
        };
    }
    out.ice_servers = match fields.get("iceServers") {
        None => None,
        Some(Value::Array(items)) => match items.iter().map(IceServer::decode).collect::<Option<Vec<_>>>() {
            Some(servers) => Some(servers),
            None => return fail("iceServers"),
        },
        Some(_) => return fail("iceServers"),
    };
    let duration = |key: &str| -> Result<Option<f64>, String> {
        match fields.get(key) {
            None => Ok(None),
            Some(value) => value.as_f64().filter(|number| *number >= 0.0).map(Some).ok_or_else(|| key.to_string()),
        }
    };
    out.retry_in_ms = duration("retryInMs")?;
    out.interrupted_ms = duration("interruptedMs")?;
    out.stalled_ms = duration("stalledMs")?;
    out.expires_in_ms = duration("expiresInMs")?;
    Ok(out)
}

/// `TeamWebRtcBridgeEvents`.
#[derive(Debug, Clone, PartialEq)]
pub enum BridgeEvent {
    AccountProfileChanged { peer_id: String },
    AccountServersChanged { peer_id: String },
    SignalReady { peer_id: String },
    SignalOpen { peer_id: String },
    HostWaiting { peer_id: String },
    /// The host answered the offer of this client (not in TS): what fails after this is the path, not the host.
    Answered { peer_id: String },
    PathBlocked { peer_id: String },
    SignalHeld { peer_id: String, retry_in_ms: f64 },
    SignalClosed { peer_id: String, code: String, terminal: bool },
    Incoming { peer_id: String, connection: IncomingConnection },
    Connected { peer_id: String, binding: Option<Binding> },
    Disconnected { peer_id: String },
    ConnectionClosed { peer_id: String },
    WebPathOffer { peer_id: String, offer: WebPathOffer },
    Heard { peer_id: String },
    PathLost { peer_id: String },
    PathRestored { peer_id: String },
    Data { peer_id: String, channel: Channel, data: Payload },
    EgressOpen { peer_id: String },
    EgressClosed { peer_id: String },
    EgressData { peer_id: String, data: Payload },
    Path { peer_id: String, path: PathKind },
    Error { peer_id: String, code: String, message: String, terminal: bool },
    IceServers { peer_id: String, servers: Vec<IceServer> },
}

impl BridgeEvent {
    /// The event's name in `TeamWebRtcBridgeEvents`.
    pub fn name(&self) -> &'static str {
        match self {
            BridgeEvent::AccountProfileChanged { .. } => "accountProfileChanged",
            BridgeEvent::AccountServersChanged { .. } => "accountServersChanged",
            BridgeEvent::SignalReady { .. } => "signalReady",
            BridgeEvent::SignalOpen { .. } => "signalOpen",
            BridgeEvent::HostWaiting { .. } => "hostWaiting",
            BridgeEvent::Answered { .. } => "answered",
            BridgeEvent::PathBlocked { .. } => "pathBlocked",
            BridgeEvent::SignalHeld { .. } => "signalHeld",
            BridgeEvent::SignalClosed { .. } => "signalClosed",
            BridgeEvent::Incoming { .. } => "incoming",
            BridgeEvent::Connected { .. } => "connected",
            BridgeEvent::Disconnected { .. } => "disconnected",
            BridgeEvent::ConnectionClosed { .. } => "connectionClosed",
            BridgeEvent::WebPathOffer { .. } => "webPathOffer",
            BridgeEvent::Heard { .. } => "heard",
            BridgeEvent::PathLost { .. } => "pathLost",
            BridgeEvent::PathRestored { .. } => "pathRestored",
            BridgeEvent::Data { .. } => "data",
            BridgeEvent::EgressOpen { .. } => "egressOpen",
            BridgeEvent::EgressClosed { .. } => "egressClosed",
            BridgeEvent::EgressData { .. } => "egressData",
            BridgeEvent::Path { .. } => "path",
            BridgeEvent::Error { .. } => "error",
            BridgeEvent::IceServers { .. } => "iceServers",
        }
    }

    /// The event's peer.
    pub fn peer_id(&self) -> &str {
        match self {
            BridgeEvent::AccountProfileChanged { peer_id }
            | BridgeEvent::AccountServersChanged { peer_id }
            | BridgeEvent::SignalReady { peer_id }
            | BridgeEvent::SignalOpen { peer_id }
            | BridgeEvent::HostWaiting { peer_id }
            | BridgeEvent::Answered { peer_id }
            | BridgeEvent::PathBlocked { peer_id }
            | BridgeEvent::SignalHeld { peer_id, .. }
            | BridgeEvent::SignalClosed { peer_id, .. }
            | BridgeEvent::Incoming { peer_id, .. }
            | BridgeEvent::Connected { peer_id, .. }
            | BridgeEvent::Disconnected { peer_id }
            | BridgeEvent::ConnectionClosed { peer_id }
            | BridgeEvent::WebPathOffer { peer_id, .. }
            | BridgeEvent::Heard { peer_id }
            | BridgeEvent::PathLost { peer_id }
            | BridgeEvent::PathRestored { peer_id }
            | BridgeEvent::Data { peer_id, .. }
            | BridgeEvent::EgressOpen { peer_id }
            | BridgeEvent::EgressClosed { peer_id }
            | BridgeEvent::EgressData { peer_id, .. }
            | BridgeEvent::Path { peer_id, .. }
            | BridgeEvent::Error { peer_id, .. }
            | BridgeEvent::IceServers { peer_id, .. } => peer_id,
        }
    }

    /// The event as the recorder writes it (`[name, ...args]`), for the parity tests.
    pub fn to_value(&self) -> Value {
        let data = |payload: &Payload| match payload {
            Payload::Text(text) => json!({ "text": text }),
            Payload::Binary(bytes) => json!({ "bytes": bytes }),
        };
        match self {
            BridgeEvent::SignalHeld { peer_id, retry_in_ms } => json!([self.name(), peer_id, retry_in_ms]),
            BridgeEvent::SignalClosed { peer_id, code, terminal } => json!([self.name(), peer_id, code, terminal]),
            BridgeEvent::Incoming { peer_id, connection } => json!([self.name(), peer_id, {
                "hostId": connection.host_id,
                "connectionId": connection.connection_id,
                "sessionId": connection.session_id,
                "userId": connection.user_id,
                "membershipId": connection.membership_id,
                "role": connection.role.as_str(),
                "sessionExpiresAt": connection.session_expires_at,
            }]),
            BridgeEvent::Connected { peer_id, binding } => match binding {
                Some(binding) => json!([self.name(), peer_id, {
                    "localFingerprint": binding.local_fingerprint,
                    "remoteFingerprint": binding.remote_fingerprint,
                }]),
                None => json!([self.name(), peer_id]),
            },
            BridgeEvent::Data { peer_id, channel, data: payload } => {
                json!([self.name(), peer_id, channel.as_str(), data(payload)])
            }
            BridgeEvent::EgressData { peer_id, data: payload } => json!([self.name(), peer_id, data(payload)]),
            BridgeEvent::Path { peer_id, path } => json!([self.name(), peer_id, path.as_str()]),
            BridgeEvent::Error { peer_id, code, message, terminal } => {
                json!([self.name(), peer_id, code, message, terminal])
            }
            BridgeEvent::IceServers { peer_id, servers } => {
                json!([self.name(), peer_id, servers.iter().map(IceServer::to_value).collect::<Vec<_>>()])
            }
            other => json!([other.name(), other.peer_id()]),
        }
    }
}
