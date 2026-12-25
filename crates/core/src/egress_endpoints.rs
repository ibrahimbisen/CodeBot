//! `team:egress.*`: the core owns the browser egress links (`codebot_team::egress_link`), one per egress data channel
//! (`codebot.browser-egress.v1`).
//!
//! The WebRTC data channel lives with the caller (the TypeScript main process today, the Tauri shell once WebRTC is in
//! Rust). The caller attaches each open channel, passes every frame of the channel in with its sequence number, and
//! writes the frames of the event `team:egress.frame` to the channel in their order. The sockets (the loopback bridge
//! of the Rust browser host on the browser side, the sites on the computer side) are opened and piped here: their
//! bytes never pass through the caller.
//!
//! Methods (main process only; `team:` is in `MAIN_ONLY_PREFIXES`):
//! - `team:egress.attach {channelId, role, memberId?}` -> `{attached: true}`. `role` `"client"` is the browser side
//!   (the peer is a member's computer, `BrowserEgressHost`); `"host"` is the computer side (`BrowserEgressClient`),
//!   which answers the peer's opens with [`public_connector`]. `memberId` names the member whose computer the peer is
//!   (client side), so an open can find the channel by member. An id that is attached is refused: frames of the old
//!   channel that are still on their way must never reach a new link, so each data channel gets a new id (for
//!   example `<peerId>:<n>`), and a peer whose channel opens again closes the old id first (`BrowserEgressHost#onOpen`).
//!   Frame numbers start at 0. Await the answer before sending frames of the channel.
//! - `team:egress.receive {channelId, seq, text | data}` -> `{closed}`. One frame of the channel: `text` for a control
//!   frame, `data` (base64) for a data frame. The server runs requests side by side, so a frame that arrives before an
//!   earlier one waits for it (at most [`MAX_EARLY_FRAMES`]). `closed: true`: the link failed (a protocol violation)
//!   or the channel is not attached; the caller closes the data channel.
//! - `team:egress.open {channelId?, requestId, memberId, host, port, bridge, token}` -> `{opened: true}` or
//!   `{refused}`: one `egress.open` event of the Rust browser host (crates/browser `computer.rs`, `BridgeLink`).
//!   Without `channelId` the newest open client channel of `memberId` takes it (`BrowserEgressHost.exit`); no channel
//!   is the refusal `closed` (member offline). `refused` is the reason for the host's `egressRefuse`. The open runs to
//!   its end even when the request is cancelled, so no stream is left half open.
//! - `team:egress.close {channelId}` -> `{closed}` (false: the id was not attached). The data channel closed: every
//!   stream and open of the link ends.
//! - `team:egress.status {}` -> `{channels: [{channelId, role, memberId, closed, streams}]}`.
//!
//! Events (to the client that attached the channel):
//! - `team:egress.frame {channelId, seq, text | data}`: a frame for the data channel; `seq` counts from 0 per attach.
//! - `team:egress.closed {channelId, reason: "failed"}`: the link failed; the caller closes the data channel.
use std::collections::{BTreeMap, HashMap};
use std::net::{IpAddr, SocketAddr};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64;
use codebot_bridge::protocol::{RpcError, code};
use codebot_bridge::server::{EventSink, Registry};
use codebot_team::egress::{Frame, Refusal, Role};
use codebot_team::egress_link::{BridgeRefusal, Connector, EgressLink, EgressOpen};
use serde_json::{Value, json};
use tokio::net::TcpStream;
use tokio::sync::mpsc;

pub const METHODS: &[&str] =
    &["team:egress.attach", "team:egress.receive", "team:egress.open", "team:egress.close", "team:egress.status"];

/// A frame for the data channel.
pub const FRAME_EVENT: &str = "team:egress.frame";
/// The link failed: the caller closes the data channel.
pub const CLOSED_EVENT: &str = "team:egress.closed";

/// Frames that may wait for an earlier frame of their channel. The server runs at most 1024 requests at a time
/// (`ServerConfig::max_inflight`), so a larger gap means a frame was lost: the link fails.
pub const MAX_EARLY_FRAMES: usize = 1024;

/// The computer side's limit to connect to a site (`CONNECT_TIMEOUT_MS` of `src/main/browser-egress-client.ts`).
pub const SITE_CONNECT_TIMEOUT: Duration = Duration::from_secs(20);

const MAX_CHANNEL_ID_BYTES: usize = 256;

/// `isPublicAddress` of `src/backend/network-address.ts` on a parsed address: loopback, private, shared (100.64/10),
/// link-local, multicast, reserved, unique-local, and the IPv6 forms that carry such an IPv4 address are not public.
pub fn is_public_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => {
            let [a, b, ..] = v4.octets();
            public_v4(a, b)
        }
        IpAddr::V6(v6) => public_v6(v6.segments()),
    }
}

/// `isPublicAddress` on a text: an IPv4 or IPv6 address (brackets and an IPv6 zone allowed); anything else is false.
pub fn is_public_address(address: &str) -> bool {
    let bare = address.strip_prefix('[').and_then(|rest| rest.strip_suffix(']')).unwrap_or(address);
    let text = match bare.split_once('%') {
        // Node accepts an IPv6 zone (`fe80::1%lo0`) of letters, digits, `-`, `.` and `:`.
        Some((address, zone))
            if address.contains(':')
                && !zone.is_empty()
                && zone.bytes().all(|b| b.is_ascii_alphanumeric() || b"-.:".contains(&b)) =>
        {
            address
        }
        Some(_) => return false,
        None => bare,
    };
    text.parse::<IpAddr>().is_ok_and(is_public_ip)
}

fn public_v4(a: u8, b: u8) -> bool {
    if a == 0 || a == 10 || a == 127 {
        return false;
    }
    if a == 100 && (64..=127).contains(&b) {
        return false;
    }
    if a == 169 && b == 254 {
        return false;
    }
    if a == 172 && (16..=31).contains(&b) {
        return false;
    }
    if a == 192 && b == 168 {
        return false;
    }
    a < 224
}

/// The first two octets of the IPv4 address whose high half is `group`.
fn public_v4_of(group: u16) -> bool {
    let [a, b] = group.to_be_bytes();
    public_v4(a, b)
}

fn public_v6(groups: [u16; 8]) -> bool {
    let zero = |range: std::ops::Range<usize>| groups[range].iter().all(|group| *group == 0);
    let first = groups[0];
    if zero(0..7) && groups[7] <= 1 {
        return false;
    }
    if zero(0..5) && groups[5] == 0xffff {
        return public_v4_of(groups[6]);
    }
    if zero(0..4) {
        return false;
    }
    if first == 0x64 && groups[1] == 0xff9b {
        if groups[2] == 1 || !zero(2..6) {
            return false;
        }
        return public_v4_of(groups[6]);
    }
    if first == 0x2002 {
        return public_v4_of(groups[1]);
    }
    if first & 0xfe00 == 0xfc00 || first & 0xffc0 == 0xfe80 {
        return false;
    }
    first & 0xff00 != 0xff00
}

/// The computer side's connector (`connectPublic` of `BrowserEgressClient`): an address as is, else a DNS lookup
/// (`lookup` on failure); the public addresses (`address` when there is none); a TCP connection within
/// [`SITE_CONNECT_TIMEOUT`] (`connect` otherwise). Sites on this computer or its private networks are never opened.
pub fn public_connector() -> Connector {
    Arc::new(|host: String, port: u16| Box::pin(connect_public(host, port)))
}

async fn connect_public(host: String, port: u16) -> Result<TcpStream, Refusal> {
    let bare = host.strip_prefix('[').and_then(|rest| rest.strip_suffix(']')).unwrap_or(&host);
    let addresses: Vec<SocketAddr> = match bare.parse::<IpAddr>() {
        Ok(ip) => vec![SocketAddr::new(ip, port)],
        Err(_) => tokio::net::lookup_host((bare, port)).await.map_err(|_| Refusal::Lookup)?.collect(),
    };
    let addresses: Vec<SocketAddr> = addresses.into_iter().filter(|address| is_public_ip(address.ip())).collect();
    if addresses.is_empty() {
        return Err(Refusal::Address);
    }
    match tokio::time::timeout(SITE_CONNECT_TIMEOUT, codebot_tls::tcp::connect_any(addresses)).await {
        Ok(Ok(socket)) => Ok(socket),
        _ => Err(Refusal::Connect),
    }
}

/// Frames of one channel in their order: `next` is the number of the frame the link takes next.
#[derive(Default)]
struct Inbox {
    next: u64,
    early: BTreeMap<u64, Frame>,
}

struct Channel {
    id: String,
    generation: u64,
    role: Role,
    member_id: Option<String>,
    link: Arc<EgressLink>,
    inbox: Mutex<Inbox>,
    events: EventSink,
}

/// The attached egress channels of the core: one [`EgressLink`] each.
pub struct EgressChannels {
    channels: Mutex<HashMap<String, Arc<Channel>>>,
    generations: AtomicU64,
    connector: Connector,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn invalid(message: impl Into<String>) -> RpcError {
    RpcError::new(code::INVALID_PARAMS, message)
}

fn channel_id(params: &Value) -> Result<String, RpcError> {
    match params.get("channelId").and_then(Value::as_str) {
        Some(id) if !id.is_empty() && id.len() <= MAX_CHANNEL_ID_BYTES => Ok(id.to_owned()),
        _ => Err(invalid(format!("channelId must be a text of 1 to {MAX_CHANNEL_ID_BYTES} bytes."))),
    }
}

fn role_name(role: Role) -> &'static str {
    match role {
        Role::Client => "client",
        Role::Host => "host",
    }
}

/// `{text}` or `{data}` (base64) of a `team:egress.receive` request.
fn frame_of(params: &Value) -> Result<Frame, RpcError> {
    match (params.get("text"), params.get("data")) {
        (Some(Value::String(text)), None) => Ok(Frame::Control(text.clone())),
        (None, Some(Value::String(data))) => {
            BASE64.decode(data).map(Frame::Data).map_err(|_| invalid("data must be base64."))
        }
        _ => Err(invalid("A frame has either text (a control frame) or data (base64 bytes).")),
    }
}

impl EgressChannels {
    /// The app's channels: the computer side opens public sites only.
    pub fn new() -> Arc<Self> {
        Self::with_connector(public_connector())
    }

    /// Channels whose computer side opens sites with `connector` (tests open sites on this computer).
    pub fn with_connector(connector: Connector) -> Arc<Self> {
        Arc::new(Self { channels: Mutex::default(), generations: AtomicU64::new(0), connector })
    }

    /// Attach a data channel. False when `id` is attached already. Must be called inside a tokio runtime.
    pub fn attach(&self, id: &str, role: Role, member_id: Option<String>, events: EventSink) -> bool {
        let link = {
            let mut channels = lock(&self.channels);
            if channels.contains_key(id) {
                return false;
            }
            let (link, frames) = EgressLink::new(role);
            let generation = self.generations.fetch_add(1, Ordering::Relaxed) + 1;
            channels.insert(
                id.to_owned(),
                Arc::new(Channel {
                    id: id.to_owned(),
                    generation,
                    role,
                    member_id,
                    link: Arc::clone(&link),
                    inbox: Mutex::default(),
                    events: events.clone(),
                }),
            );
            tokio::spawn(forward(id.to_owned(), frames, events));
            link
        };
        if role == Role::Host {
            tokio::spawn(link.serve(Arc::clone(&self.connector)));
        }
        true
    }

    fn get(&self, id: &str) -> Option<Arc<Channel>> {
        lock(&self.channels).get(id).cloned()
    }

    /// One frame of channel `id`, number `seq`. True when the channel is closed (failed or not attached).
    pub async fn receive(&self, id: &str, seq: u64, frame: Frame) -> bool {
        let Some(channel) = self.get(id) else { return true };
        let failed = {
            let mut inbox = lock(&channel.inbox);
            if seq < inbox.next {
                // Already taken (a repeated request): the frame is not applied twice.
                false
            } else if seq > inbox.next {
                if inbox.early.len() >= MAX_EARLY_FRAMES {
                    channel.link.close();
                    true
                } else {
                    inbox.early.insert(seq, frame);
                    false
                }
            } else {
                channel.link.receive(&frame);
                inbox.next += 1;
                loop {
                    let next = inbox.next;
                    let Some(frame) = inbox.early.remove(&next) else { break };
                    channel.link.receive(&frame);
                    inbox.next += 1;
                }
                channel.link.closed()
            }
        };
        if failed {
            self.retire(&channel).await;
        }
        failed
    }

    /// The link of `channel` failed: it leaves the table (unless a newer attach took its id) and its caller hears it.
    async fn retire(&self, channel: &Arc<Channel>) {
        let removed = {
            let mut channels = lock(&self.channels);
            if channels.get(&channel.id).is_some_and(|current| current.generation == channel.generation) {
                channels.remove(&channel.id);
                true
            } else {
                false
            }
        };
        if removed {
            channel.link.close();
            channel.events.emit(CLOSED_EVENT, json!({ "channelId": channel.id, "reason": "failed" })).await;
        }
    }

    /// Serve one `egress.open` event: on channel `id`, or the newest open client channel of the member.
    pub async fn open(&self, id: Option<&str>, open: EgressOpen) -> Result<(), BridgeRefusal> {
        let channel = match id {
            Some(id) => self.get(id).filter(|channel| channel.role == Role::Client),
            None => self.newest_for_member(&open.member_id),
        };
        let Some(channel) = channel else { return Err(BridgeRefusal::Closed) };
        let link = Arc::clone(&channel.link);
        // Its own task: a cancelled request must not drop the open halfway (the stream would stay in the mux).
        tokio::spawn(async move { link.open_to_bridge(&open).await }).await.unwrap_or(Err(BridgeRefusal::Closed))
    }

    fn newest_for_member(&self, member_id: &str) -> Option<Arc<Channel>> {
        lock(&self.channels)
            .values()
            .filter(|channel| {
                channel.role == Role::Client
                    && channel.member_id.as_deref() == Some(member_id)
                    && !channel.link.closed()
            })
            .max_by_key(|channel| channel.generation)
            .cloned()
    }

    /// The data channel `id` closed. False when it was not attached.
    pub fn close(&self, id: &str) -> bool {
        let Some(channel) = lock(&self.channels).remove(id) else { return false };
        channel.link.close();
        true
    }

    /// Every channel closes (app exit).
    pub fn close_all(&self) {
        let channels: Vec<Arc<Channel>> = lock(&self.channels).drain().map(|(_, channel)| channel).collect();
        for channel in channels {
            channel.link.close();
        }
    }

    pub fn status(&self) -> Value {
        let mut channels: Vec<Arc<Channel>> = lock(&self.channels).values().cloned().collect();
        channels.sort_by(|a, b| a.id.cmp(&b.id));
        let list: Vec<Value> = channels
            .iter()
            .map(|channel| {
                json!({
                    "channelId": channel.id,
                    "role": role_name(channel.role),
                    "memberId": channel.member_id,
                    "closed": channel.link.closed(),
                    "streams": channel.link.stream_count(),
                })
            })
            .collect();
        json!({ "channels": list })
    }
}

/// The frames of a link go to the client that attached it, in order, numbered from 0. Ends when the link is gone
/// (its last owner dropped it) or the client is gone (the link then fails on its next send).
async fn forward(id: String, mut frames: mpsc::UnboundedReceiver<Frame>, events: EventSink) {
    let mut seq: u64 = 0;
    while let Some(frame) = frames.recv().await {
        let payload = match frame {
            Frame::Control(text) => json!({ "channelId": id, "seq": seq, "text": text }),
            Frame::Data(bytes) => json!({ "channelId": id, "seq": seq, "data": BASE64.encode(bytes) }),
        };
        seq += 1;
        if !events.emit(FRAME_EVENT, payload).await {
            return;
        }
    }
}

/// Registers `team:egress.*` on `channels`. Call [`EgressChannels::close_all`] at exit.
pub fn register_egress(registry: &mut Registry, channels: Arc<EgressChannels>) {
    let attach = Arc::clone(&channels);
    registry.register("team:egress.attach", move |call| {
        let channels = Arc::clone(&attach);
        async move {
            let id = channel_id(&call.params)?;
            let role = match call.params.get("role").and_then(Value::as_str) {
                Some("client") => Role::Client,
                Some("host") => Role::Host,
                _ => return Err(invalid("role must be \"client\" or \"host\".")),
            };
            let member_id = match call.params.get("memberId") {
                None | Some(Value::Null) => None,
                Some(Value::String(member)) if !member.is_empty() => Some(member.clone()),
                Some(_) => return Err(invalid("memberId must be a text.")),
            };
            if !channels.attach(&id, role, member_id, call.events.clone()) {
                return Err(invalid(format!("The egress channel {id} is attached already. Close it or use a new id.")));
            }
            Ok(json!({ "attached": true }))
        }
    });
    let receive = Arc::clone(&channels);
    registry.register("team:egress.receive", move |call| {
        let channels = Arc::clone(&receive);
        async move {
            let id = channel_id(&call.params)?;
            let seq = call.params.get("seq").and_then(Value::as_u64).ok_or_else(|| invalid("seq must be a whole number."))?;
            let frame = frame_of(&call.params)?;
            let closed = channels.receive(&id, seq, frame).await;
            Ok(json!({ "closed": closed }))
        }
    });
    let open = Arc::clone(&channels);
    registry.register("team:egress.open", move |call| {
        let channels = Arc::clone(&open);
        async move {
            let id = match call.params.get("channelId") {
                None | Some(Value::Null) => None,
                Some(_) => Some(channel_id(&call.params)?),
            };
            let request = EgressOpen::from_event(&call.params).ok_or_else(|| {
                invalid("An open needs requestId, memberId, host, port (1 to 65535), bridge and token.")
            })?;
            Ok(match channels.open(id.as_deref(), request).await {
                Ok(()) => json!({ "opened": true }),
                Err(reason) => json!({ "refused": reason.as_str() }),
            })
        }
    });
    let close = Arc::clone(&channels);
    registry.register("team:egress.close", move |call| {
        let channels = Arc::clone(&close);
        async move {
            let id = channel_id(&call.params)?;
            Ok(json!({ "closed": channels.close(&id) }))
        }
    });
    registry.register("team:egress.status", move |_call| {
        let channels = Arc::clone(&channels);
        async move { Ok(channels.status()) }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Recorded from the TypeScript `isPublicAddress` (src/backend/network-address.ts) with Node 24.
    const TS_PUBLIC: &[(&str, bool)] = &[
        ("0.0.0.0", false),
        ("0.1.2.3", false),
        ("1.1.1.1", true),
        ("8.8.8.8", true),
        ("9.255.255.255", true),
        ("10.0.0.1", false),
        ("11.0.0.1", true),
        ("100.63.255.255", true),
        ("100.64.0.1", false),
        ("100.127.255.255", false),
        ("100.128.0.1", true),
        ("126.255.255.255", true),
        ("127.0.0.1", false),
        ("128.0.0.1", true),
        ("169.253.1.1", true),
        ("169.254.1.1", false),
        ("169.255.1.1", true),
        ("172.15.255.255", true),
        ("172.16.0.1", false),
        ("172.31.255.255", false),
        ("172.32.0.1", true),
        ("192.167.1.1", true),
        ("192.168.1.1", false),
        ("192.169.1.1", true),
        ("192.0.2.1", true),
        ("198.18.0.1", true),
        ("203.0.113.5", true),
        ("223.255.255.255", true),
        ("224.0.0.1", false),
        ("239.1.1.1", false),
        ("240.0.0.1", false),
        ("255.255.255.255", false),
        ("[1.1.1.1]", true),
        ("01.1.1.1", false),
        ("1.1.1", false),
        ("", false),
        ("localhost", false),
        ("example.com", false),
        ("[::1]", false),
        ("::", false),
        ("::1", false),
        ("::2", false),
        ("::ffff:1.1.1.1", true),
        ("::ffff:10.0.0.1", false),
        ("::ffff:127.0.0.1", false),
        ("::ffff:0101:0101", true),
        ("::ffff:7f00:1", false),
        ("::1.2.3.4", false),
        ("::ffff:0:1.1.1.1", false),
        ("64:ff9b::1.1.1.1", true),
        ("64:ff9b::a00:1", false),
        ("64:ff9b:1::1.1.1.1", false),
        ("64:ff9b:0:0:1::1.1.1.1", false),
        ("64:ff9b::ffff:1.1.1.1", false),
        ("2002:0101:0101::1", true),
        ("2002:0a00:0001::1", false),
        ("2002:7f00:1::", false),
        ("fc00::1", false),
        ("fd12:3456::1", false),
        ("fe80::1", false),
        ("fe80::1%lo0", false),
        ("febf::1", false),
        ("fec0::1", true),
        ("ff02::1", false),
        ("ff00::", false),
        ("feff::1", true),
        ("2001:4860:4860::8888", true),
        ("2606:4700:4700::1111", true),
        ("2001:db8::1", true),
        ("[2001:db8::1]", true),
        ("2001:db8::1%eth0", true),
        ("1::", true),
        ("0:0:0:1::", true),
        ("0:0:0:0:1::", false),
        ("::0:1:0:0:0:1", true),
        ("100::1", true),
        ("1:2:3:4:5:6:7:8", true),
        ("1:2:3:4:5:6:7:8:9", false),
        ("::ffff:255.255.255.255", false),
        ("::ffff:224.0.0.1", false),
        ("::ffff:172.16.0.1", false),
        ("::ffff:100.64.0.1", false),
        ("64:ff9b::7f00:1", false),
        ("2002:c0a8:0101::", false),
        ("2002:e000::1", false),
        ("[::ffff:8.8.8.8]", true),
        ("[fe80::1]", false),
    ];

    #[test]
    fn public_addresses_follow_the_typescript_rule() {
        for (address, public) in TS_PUBLIC {
            assert_eq!(is_public_address(address), *public, "{address}");
        }
        // A zone needs a name; a zone on an IPv4 address is not an address.
        assert!(!is_public_address("2001:db8::1%"));
        assert!(!is_public_address("1.1.1.1%eth0"));
    }

    #[tokio::test]
    async fn the_public_connector_refuses_this_computer_and_private_networks() {
        let connect = public_connector();
        for host in ["127.0.0.1", "[::1]", "10.1.2.3", "192.168.0.10", "169.254.169.254", "::ffff:127.0.0.1", "localhost"] {
            let refused = connect(host.to_owned(), 80).await.err();
            assert_eq!(refused, Some(Refusal::Address), "{host}");
        }
    }

    #[test]
    fn frames_and_ids_are_read_strictly() {
        assert_eq!(frame_of(&json!({ "text": "{}" })).unwrap(), Frame::Control("{}".into()));
        assert_eq!(frame_of(&json!({ "data": "AAAAAQ==" })).unwrap(), Frame::Data(vec![0, 0, 0, 1]));
        for bad in [json!({}), json!({ "text": "a", "data": "AA==" }), json!({ "data": "%%" }), json!({ "text": 1 })] {
            assert_eq!(frame_of(&bad).unwrap_err().code, code::INVALID_PARAMS, "{bad}");
        }
        assert_eq!(channel_id(&json!({ "channelId": "peer-1:1" })).unwrap(), "peer-1:1");
        let long = "x".repeat(MAX_CHANNEL_ID_BYTES + 1);
        for bad in [json!({}), json!({ "channelId": "" }), json!({ "channelId": 7 }), json!({ "channelId": long })] {
            assert!(channel_id(&bad).is_err(), "{bad}");
        }
    }
}
